//! File tool implementation
//!
//! Provides file system operations for the Claw kernel.

use async_trait::async_trait;
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions};
use claw_api::{Result, Tool, ToolRisk, ToolSemantics};
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU64, Ordering},
};

use tokio::fs;
use tracing::{error, info, warn};

/// Maximum file size for reads (10 MB).
/// Files larger than this are rejected to prevent OOM.
const MAX_READ_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Maximum payload accepted for one write/edit transaction (10 MB).
const MAX_WRITE_FILE_BYTES: usize = 10 * 1024 * 1024;
static NEXT_FILE_TRANSACTION: AtomicU64 = AtomicU64::new(1);

/// Number of bytes to probe for binary detection.
const BINARY_PROBE_BYTES: usize = 8192;

/// Path sandbox that restricts file operations to a workspace directory.
///
/// Security checks performed:
/// - Rejects paths containing `..` components (path traversal)
/// - Opens each directory component relative to a capability handle
/// - Refuses symbolic links and reparse points without reopening by path
#[derive(Clone)]
pub struct PathSandbox {
    workspace_root: Arc<RwLock<PathBuf>>,
}

pub(crate) struct OpenedSandboxFile {
    pub(crate) file: std::fs::File,
    pub(crate) path: PathBuf,
}

struct AtomicWriteOutcome {
    path: PathBuf,
    backup: Option<PathBuf>,
}

pub(crate) struct OpenedSandboxDir {
    pub(crate) dir: Dir,
    pub(crate) path: PathBuf,
}

pub(crate) struct SandboxEntry {
    pub(crate) name: OsString,
    pub(crate) is_file: bool,
    pub(crate) is_dir: bool,
}

impl OpenedSandboxDir {
    pub(crate) fn entries(&self) -> Result<Vec<SandboxEntry>> {
        let entries = self.dir.entries().map_err(|error| {
            claw_api::ClawError::Tool(format!(
                "Failed to read directory '{}': {error}",
                self.path.display()
            ))
        })?;
        let mut result = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                claw_api::ClawError::Tool(format!(
                    "Failed to read directory entry in '{}': {error}",
                    self.path.display()
                ))
            })?;
            let file_type = entry.file_type().map_err(|error| {
                claw_api::ClawError::Tool(format!(
                    "Failed to inspect directory entry in '{}': {error}",
                    self.path.display()
                ))
            })?;
            result.push(SandboxEntry {
                name: entry.file_name(),
                is_file: file_type.is_file(),
                is_dir: file_type.is_dir(),
            });
        }
        Ok(result)
    }

    pub(crate) fn open_file_nofollow(&self, name: &std::ffi::OsStr) -> Result<OpenedSandboxFile> {
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let file = self.dir.open_with(name, &options).map_err(|error| {
            claw_api::ClawError::Tool(format!(
                "Access denied while opening '{}': {error}",
                self.path.join(name).display()
            ))
        })?;
        Ok(OpenedSandboxFile {
            file: file.into_std(),
            path: self.path.join(name),
        })
    }

    pub(crate) fn open_dir_nofollow(&self, name: &std::ffi::OsStr) -> Result<Self> {
        let dir = self.dir.open_dir_nofollow(name).map_err(|error| {
            claw_api::ClawError::Tool(format!(
                "Access denied while opening '{}': {error}",
                self.path.join(name).display()
            ))
        })?;
        Ok(Self {
            dir,
            path: self.path.join(name),
        })
    }
}

impl PathSandbox {
    /// Create a new path sandbox rooted at the given directory.
    #[must_use]
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root: Arc::new(RwLock::new(workspace_root)),
        }
    }

    /// Create a sandbox using the current working directory as workspace root.
    #[must_use]
    pub fn from_cwd() -> Self {
        Self::new(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// Build another sandbox view over an existing runtime-owned root.
    #[must_use]
    pub fn from_shared_root(workspace_root: Arc<RwLock<PathBuf>>) -> Self {
        Self { workspace_root }
    }

    /// Share this sandbox's root with the runtime so a workspace switch can
    /// be published atomically to all future tool calls.
    #[must_use]
    pub fn shared_root(&self) -> Arc<RwLock<PathBuf>> {
        Arc::clone(&self.workspace_root)
    }

    fn root(&self) -> Result<PathBuf> {
        self.workspace_root
            .read()
            .map(|root| root.clone())
            .map_err(|_| claw_api::ClawError::Tool("workspace root lock poisoned".to_string()))
    }

    /// Update the sandbox root after a durable configuration activation.
    pub fn set_root(&self, root: PathBuf) -> Result<()> {
        *self
            .workspace_root
            .write()
            .map_err(|_| claw_api::ClawError::Tool("workspace root lock poisoned".to_string()))? =
            root;
        Ok(())
    }

    fn relative_path(&self, path: &str) -> Result<PathBuf> {
        let workspace_root = self.root()?;
        let target = Path::new(path);
        if target.as_os_str().is_empty() {
            return Err(claw_api::ClawError::Tool(
                "Path must not be empty".to_string(),
            ));
        }
        if target.is_absolute() {
            let lexical_root = if workspace_root.is_absolute() {
                workspace_root.clone()
            } else {
                std::env::current_dir()
                    .map_err(|error| {
                        claw_api::ClawError::Tool(format!(
                            "Cannot resolve current directory: {error}"
                        ))
                    })?
                    .join(&workspace_root)
            };
            if let Ok(relative) = target.strip_prefix(&lexical_root) {
                return Ok(relative.to_path_buf());
            }
            let root = workspace_root.canonicalize().map_err(|error| {
                claw_api::ClawError::Tool(format!("Cannot resolve workspace root: {error}"))
            })?;
            return target
                .strip_prefix(&root)
                .map(Path::to_path_buf)
                .map_err(|_| {
                    claw_api::ClawError::Tool(format!(
                        "Access denied: path '{}' escapes workspace root '{}'",
                        target.display(),
                        root.display()
                    ))
                });
        }

        if target.components().any(|component| {
            matches!(
                component,
                std::path::Component::Prefix(_) | std::path::Component::RootDir
            )
        }) {
            return Err(claw_api::ClawError::Tool(format!(
                "Access denied: path '{}' is outside the workspace",
                target.display()
            )));
        }
        if target
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(claw_api::ClawError::Tool(
                "Path traversal denied: path must not contain '..'".to_string(),
            ));
        }
        Ok(target.to_path_buf())
    }

    fn open_root(&self) -> Result<Dir> {
        let workspace_root = self.root()?;
        Dir::open_ambient_dir(&workspace_root, ambient_authority()).map_err(|error| {
            claw_api::ClawError::Tool(format!("Cannot open workspace root: {error}"))
        })
    }

    fn open_parent_nofollow(&self, relative: &Path) -> Result<(Dir, OsString)> {
        let file_name = relative
            .file_name()
            .ok_or_else(|| claw_api::ClawError::Tool("File path must name a file".to_string()))?;
        let mut dir = self.open_root()?;
        if let Some(parent) = relative.parent() {
            for component in parent.components() {
                match component {
                    std::path::Component::CurDir => {}
                    std::path::Component::Normal(name) => {
                        dir = dir.open_dir_nofollow(name).map_err(|error| {
                            claw_api::ClawError::Tool(format!(
                                "Access denied while opening '{}': {error}",
                                relative.display()
                            ))
                        })?;
                    }
                    _ => {
                        return Err(claw_api::ClawError::Tool(
                            "Path traversal denied: invalid path component".to_string(),
                        ));
                    }
                }
            }
        }
        Ok((dir, file_name.to_os_string()))
    }

    pub(crate) fn open_file_nofollow(
        &self,
        path: &str,
        configure: impl FnOnce(&mut OpenOptions),
    ) -> Result<OpenedSandboxFile> {
        let workspace_root = self.root()?;
        let relative = self.relative_path(path)?;
        let (parent, file_name) = self.open_parent_nofollow(&relative)?;
        let mut options = OpenOptions::new();
        configure(&mut options);
        options.follow(FollowSymlinks::No);
        let file = parent.open_with(&file_name, &options).map_err(|error| {
            claw_api::ClawError::Tool(format!(
                "Access denied while opening '{}': {error}",
                relative.display()
            ))
        })?;
        Ok(OpenedSandboxFile {
            file: file.into_std(),
            path: workspace_root.join(relative),
        })
    }

    async fn replace_file_nofollow(
        &self,
        path: &str,
        content: &[u8],
    ) -> Result<AtomicWriteOutcome> {
        let workspace_root = self.root()?;
        if content.len() > MAX_WRITE_FILE_BYTES {
            return Err(claw_api::ClawError::ResourceLimit(format!(
                "write payload exceeds {MAX_WRITE_FILE_BYTES} byte limit"
            )));
        }
        let relative = self.relative_path(path)?;
        let (parent, file_name) = self.open_parent_nofollow(&relative)?;
        let transaction = NEXT_FILE_TRANSACTION.fetch_add(1, Ordering::Relaxed);
        let label = file_name.to_string_lossy();
        let suffix = format!("{}-{transaction}", std::process::id());
        let temporary = OsString::from(format!(".{label}.claw-tmp-{suffix}"));
        let backup_name = OsString::from(format!(".{label}.claw-backup-{suffix}"));

        let mut existing_options = OpenOptions::new();
        existing_options.read(true).follow(FollowSymlinks::No);
        let existed = match parent.open_with(&file_name, &existing_options) {
            Ok(file) => {
                drop(file);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(claw_api::ClawError::Tool(format!(
                    "Access denied while opening '{}': {error}",
                    relative.display()
                )));
            }
        };

        let mut temporary_options = OpenOptions::new();
        temporary_options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        let temporary_file = parent
            .open_with(&temporary, &temporary_options)
            .map_err(|error| {
                claw_api::ClawError::Tool(format!("Cannot create atomic write file: {error}"))
            })?;
        let mut temporary_file = fs::File::from_std(temporary_file.into_std());
        use tokio::io::AsyncWriteExt;
        if let Err(error) = temporary_file.write_all(content).await {
            drop(temporary_file);
            let _ = parent.remove_file(&temporary);
            return Err(claw_api::ClawError::Tool(format!(
                "Failed to write atomic file: {error}"
            )));
        }
        if let Err(error) = temporary_file.sync_all().await {
            drop(temporary_file);
            let _ = parent.remove_file(&temporary);
            return Err(claw_api::ClawError::Tool(format!(
                "Failed to sync atomic file: {error}"
            )));
        }
        drop(temporary_file);

        let backup = if existed {
            if let Err(error) = parent.rename(&file_name, &parent, &backup_name) {
                let _ = parent.remove_file(&temporary);
                return Err(claw_api::ClawError::Tool(format!(
                    "Failed to preserve file preimage: {error}"
                )));
            }
            Some(
                self.root()?
                    .join(relative.parent().unwrap_or_else(|| Path::new("")))
                    .join(&backup_name),
            )
        } else {
            None
        };

        if let Err(error) = parent.rename(&temporary, &parent, &file_name) {
            let rollback = if existed {
                parent.rename(&backup_name, &parent, &file_name)
            } else {
                Ok(())
            };
            let _ = parent.remove_file(&temporary);
            return Err(claw_api::ClawError::Tool(match rollback {
                Ok(()) => format!("Atomic replace failed and was rolled back: {error}"),
                Err(rollback_error) => format!(
                    "Atomic replace failed ({error}); rollback also failed ({rollback_error}); preimage is '{}'",
                    backup
                        .as_ref()
                        .map_or_else(|| "<none>".to_string(), |path| path.display().to_string())
                ),
            }));
        }

        Ok(AtomicWriteOutcome {
            path: workspace_root.join(relative),
            backup,
        })
    }

    pub(crate) fn open_dir_nofollow(&self, path: &str) -> Result<OpenedSandboxDir> {
        let workspace_root = self.root()?;
        let relative = self.relative_path(path)?;
        let mut dir = self.open_root()?;
        for component in relative.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(name) => {
                    dir = dir.open_dir_nofollow(name).map_err(|error| {
                        claw_api::ClawError::Tool(format!(
                            "Access denied while opening '{}': {error}",
                            relative.display()
                        ))
                    })?;
                }
                _ => {
                    return Err(claw_api::ClawError::Tool(
                        "Path traversal denied: invalid path component".to_string(),
                    ));
                }
            }
        }
        Ok(OpenedSandboxDir {
            dir,
            path: workspace_root.join(relative),
        })
    }
}

/// File tool for reading and writing files
pub struct FileTool {
    sandbox: PathSandbox,
}

impl FileTool {
    /// Create a new File tool with the given path sandbox.
    #[must_use]
    pub fn with_sandbox(sandbox: PathSandbox) -> Self {
        Self { sandbox }
    }

    /// Create a new File tool using the current working directory as sandbox root.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sandbox: PathSandbox::from_cwd(),
        }
    }
}

impl Default for FileTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for FileTool {
    fn name(&self) -> &str {
        "file"
    }

    fn description(&self) -> &str {
        "Read, write, or edit files"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["read", "write", "edit"],
                    "description": "The action to perform"
                },
                "path": {
                    "type": "string",
                    "description": "The file path"
                },
                "content": {
                    "type": "string",
                    "description": "The content to write (for write action)"
                },
                "old_string": {
                    "type": "string",
                    "description": "The exact string to find and replace (for edit action)"
                },
                "new_string": {
                    "type": "string",
                    "description": "The replacement string (for edit action)"
                }
            },
            "required": ["action", "path"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let action = arguments["action"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing action".to_string()))?;
        let path = arguments["path"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing path".to_string()))?;

        match action {
            "read" => {
                let opened = self.sandbox.open_file_nofollow(path, |options| {
                    options.read(true);
                })?;
                let canonical = opened.path;
                let mut file = fs::File::from_std(opened.file);

                info!("Reading file: {}", canonical.display());

                // Size guard: reject files that exceed the limit
                let metadata = file.metadata().await.map_err(|e| {
                    error!("Failed to stat file {}: {}", canonical.display(), e);
                    claw_api::ClawError::Tool(format!("Failed to stat file: {e}"))
                })?;
                if metadata.len() > MAX_READ_FILE_BYTES {
                    warn!(
                        "File {} exceeds read size limit ({} bytes > {} byte limit)",
                        canonical.display(),
                        metadata.len(),
                        MAX_READ_FILE_BYTES
                    );
                    return Err(claw_api::ClawError::Tool(format!(
                        "File too large to read ({} bytes exceeds {} byte limit)",
                        metadata.len(),
                        MAX_READ_FILE_BYTES
                    )));
                }

                // Binary detection: probe the first N bytes for null bytes
                {
                    let probe_len = (metadata.len() as usize).min(BINARY_PROBE_BYTES);
                    if probe_len > 0 {
                        let mut probe_buf = vec![0u8; probe_len];
                        use tokio::io::AsyncReadExt;
                        file.read_exact(&mut probe_buf).await.map_err(|e| {
                            claw_api::ClawError::Tool(format!("Failed to read probe: {e}"))
                        })?;
                        if probe_buf.contains(&0) {
                            return Err(claw_api::ClawError::Tool(format!(
                                "Binary file detected: '{}'. Refusing to read binary content.",
                                canonical.display()
                            )));
                        }
                        use tokio::io::{AsyncSeekExt, SeekFrom};
                        file.seek(SeekFrom::Start(0)).await.map_err(|e| {
                            claw_api::ClawError::Tool(format!("Failed to rewind file: {e}"))
                        })?;
                    }
                }

                use tokio::io::AsyncReadExt;
                let mut content = String::new();
                file.read_to_string(&mut content).await.map_err(|e| {
                    error!("Failed to read file {}: {}", canonical.display(), e);
                    claw_api::ClawError::Tool(format!("Failed to read file: {e}"))
                })?;
                Ok(content)
            }
            "write" => {
                let content = arguments["content"].as_str().ok_or_else(|| {
                    claw_api::ClawError::Tool("Missing content for write".to_string())
                })?;
                let outcome = self
                    .sandbox
                    .replace_file_nofollow(path, content.as_bytes())
                    .await?;
                info!("Atomically wrote file: {}", outcome.path.display());
                Ok(outcome.backup.map_or_else(
                    || format!("File written successfully: {}", outcome.path.display()),
                    |backup| {
                        format!(
                            "File written successfully: {}; preimage backup: {}",
                            outcome.path.display(),
                            backup.display()
                        )
                    },
                ))
            }
            "edit" => {
                let old_string = arguments["old_string"].as_str().ok_or_else(|| {
                    claw_api::ClawError::Tool("Missing old_string for edit".to_string())
                })?;
                let new_string = arguments["new_string"].as_str().ok_or_else(|| {
                    claw_api::ClawError::Tool("Missing new_string for edit".to_string())
                })?;
                let opened = self.sandbox.open_file_nofollow(path, |options| {
                    options.read(true);
                })?;
                let canonical = opened.path;
                let mut file = fs::File::from_std(opened.file);

                info!("Editing file: {}", canonical.display());

                let metadata = file.metadata().await.map_err(|error| {
                    claw_api::ClawError::Tool(format!("Failed to stat file for edit: {error}"))
                })?;
                if metadata.len() > MAX_READ_FILE_BYTES {
                    return Err(claw_api::ClawError::ResourceLimit(format!(
                        "file exceeds {MAX_READ_FILE_BYTES} byte edit limit"
                    )));
                }

                // Read current content
                use tokio::io::AsyncReadExt;
                let mut current = String::new();
                file.read_to_string(&mut current).await.map_err(|e| {
                    error!("Failed to read file {}: {}", canonical.display(), e);
                    claw_api::ClawError::Tool(format!("Failed to read file for edit: {e}"))
                })?;

                // Perform exact string replacement
                let count = current.matches(old_string).count();
                if count == 0 {
                    return Err(claw_api::ClawError::Tool(format!(
                        "old_string not found in file '{}'",
                        canonical.display()
                    )));
                }
                if count > 1 {
                    return Err(claw_api::ClawError::Tool(format!(
                        "old_string matches {count} times in '{}', must be unique",
                        canonical.display()
                    )));
                }

                let new_content = current.replacen(old_string, new_string, 1);

                drop(file);
                let outcome = self
                    .sandbox
                    .replace_file_nofollow(path, new_content.as_bytes())
                    .await?;
                Ok(outcome.backup.map_or_else(
                    || format!("File edited successfully: {}", outcome.path.display()),
                    |backup| {
                        format!(
                            "File edited successfully: {}; preimage backup: {}",
                            outcome.path.display(),
                            backup.display()
                        )
                    },
                ))
            }
            _ => Err(claw_api::ClawError::Tool(format!(
                "Unknown action: {action}"
            ))),
        }
    }

    fn requires_confirmation(&self) -> bool {
        true
    }

    fn classify(&self, arguments: &Value) -> ToolRisk {
        match arguments.get("action").and_then(Value::as_str) {
            Some("read") => ToolRisk::Low,
            // Writes are workspace-bounded and retain an adjacent preimage,
            // making them reversible but still state-changing.
            Some("write" | "edit") => ToolRisk::Medium,
            _ => ToolRisk::Critical,
        }
    }

    fn category(&self) -> &str {
        "filesystem"
    }

    fn policy_hint(&self) -> claw_api::ToolPolicyHint {
        claw_api::ToolPolicyHint::File
    }

    fn action_kind(&self) -> claw_api::ActionKind {
        claw_api::ActionKind::File
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["file-read"]
    }

    fn required_capabilities_for(&self, arguments: &Value) -> Vec<&'static str> {
        match arguments.get("action").and_then(Value::as_str) {
            Some("read") => vec!["file-read"],
            _ => vec!["file-write"],
        }
    }

    fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
        match arguments.get("action").and_then(Value::as_str) {
            Some("read") => ToolSemantics {
                read_only: true,
                idempotent: true,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            },
            _ => ToolSemantics::default(),
        }
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..claw_api::ToolRecoveryCapabilities::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registered_file_and_search_tools_report_only_verified_local_lifetimes() {
        let registry = crate::default_registry(crate::ToolProfile::EmbeddedAgent);
        for (name, arguments) in [
            ("file", json!({"action":"read"})),
            ("file", json!({"action":"write"})),
            ("grep", json!({})),
            ("glob", json!({})),
        ] {
            let tool = registry.get(name).expect("registered builtin");
            let capabilities = tool.recovery_capabilities_for(&arguments);
            assert_eq!(
                capabilities.local_work,
                claw_api::ToolLocalWorkLifetime::FutureOwnsWork
            );
            assert_eq!(
                capabilities.completion,
                claw_api::ToolCompletionEvidence::ExecutionFinished
            );
            assert!(!capabilities.cancel_running);
            assert!(capabilities.query.is_none());
            assert!(capabilities.deduplication.is_none());
            assert!(!tool.health_probe_supported());
        }
    }

    #[test]
    fn test_file_tool_name() {
        let tool = FileTool::new();
        assert_eq!(tool.name(), "file");
    }

    #[test]
    fn test_file_tool_description() {
        let tool = FileTool::new();
        assert_eq!(tool.description(), "Read, write, or edit files");
    }

    #[test]
    fn test_file_tool_parameters() {
        let tool = FileTool::new();
        let params = tool.parameters();
        assert!(params.is_object());
        assert!(params["properties"]["action"].is_object());
        assert!(params["properties"]["path"].is_object());
        assert!(params["properties"]["content"].is_object());
        assert!(params["properties"]["old_string"].is_object());
        assert!(params["properties"]["new_string"].is_object());
        assert_eq!(params["required"], json!(["action", "path"]));
    }

    #[test]
    fn test_file_tool_category() {
        let tool = FileTool::new();
        assert_eq!(tool.category(), "filesystem");
    }

    #[test]
    fn test_requires_confirmation() {
        let tool = FileTool::new();
        assert!(tool.requires_confirmation());
    }

    // ── PathSandbox unit tests ─────────────────────────────────────────

    #[test]
    fn test_path_sandbox_rejects_traversal_simple() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());

        let result = sandbox.relative_path("../../../etc/passwd");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    #[test]
    fn test_path_sandbox_rejects_traversal_in_subdir() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());

        let result = sandbox.relative_path("subdir/../../etc/passwd");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    #[test]
    fn test_path_sandbox_rejects_leading_dotdot() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());

        let result = sandbox.relative_path("../secret.txt");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    #[test]
    fn test_path_sandbox_allows_valid_path() {
        let workspace = tempfile::tempdir().unwrap();
        // Create a file inside workspace
        let file_path = workspace.path().join("safe.txt");
        std::fs::write(&file_path, "hello").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let result = sandbox.relative_path(file_path.to_str().unwrap());
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn shared_sandbox_root_switches_atomically_for_future_reads() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(first.path().join("value.txt"), "first").unwrap();
        std::fs::write(second.path().join("value.txt"), "second").unwrap();

        let sandbox = PathSandbox::new(first.path().to_path_buf());
        let shared_root = sandbox.shared_root();
        let tool = FileTool::with_sandbox(sandbox);
        let first_value = tool
            .execute(json!({"action": "read", "path": "value.txt"}))
            .await
            .unwrap();
        assert!(first_value.contains("first"));

        *shared_root.write().unwrap() = second.path().to_path_buf();
        let second_value = tool
            .execute(json!({"action": "read", "path": "value.txt"}))
            .await
            .unwrap();
        assert!(second_value.contains("second"));
    }

    #[tokio::test]
    async fn test_file_read_does_not_follow_symlinks() {
        let workspace = tempfile::tempdir().unwrap();
        let real_file = workspace.path().join("real.txt");
        std::fs::write(&real_file, "sensitive").unwrap();

        let link = workspace.path().join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_file, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&real_file, &link).unwrap();

        let tool = FileTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));
        let result = tool
            .execute(json!({
                "action": "read",
                "path": link.to_string_lossy()
            }))
            .await;

        assert!(result.is_err(), "file reads must not follow symbolic links");
    }

    // ── Integration: sandbox blocks write/edit attacks ─────────────────

    #[tokio::test]
    async fn test_write_blocks_path_traversal() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "write",
                "path": "../../../tmp/evil.txt",
                "content": "pwned"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    #[tokio::test]
    async fn test_edit_blocks_path_traversal() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": "../../../tmp/evil.txt",
                "old_string": "x",
                "new_string": "y"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    #[tokio::test]
    async fn test_write_blocks_symlink_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");

        let link = workspace.path().join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&secret, &link).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "write",
                "path": link.to_str().unwrap(),
                "content": "pwned"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Access denied"));
    }

    #[tokio::test]
    async fn test_edit_blocks_symlink_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "original").unwrap();

        let link = workspace.path().join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&secret, &link).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": link.to_str().unwrap(),
                "old_string": "original",
                "new_string": "pwned"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Access denied"));
    }

    // ── Happy-path integration tests ───────────────────────────────────

    #[tokio::test]
    async fn test_write_and_read_in_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("test.txt");

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        // Write
        let write_result = tool
            .execute(json!({
                "action": "write",
                "path": file_path.to_str().unwrap(),
                "content": "hello world"
            }))
            .await;
        assert!(write_result.is_ok());

        // Read (bypasses sandbox)
        let read_result = tool
            .execute(json!({
                "action": "read",
                "path": file_path.to_str().unwrap()
            }))
            .await;
        assert!(read_result.is_ok());
        assert_eq!(read_result.unwrap(), "hello world");
    }

    #[tokio::test]
    async fn overwrite_retains_exact_preimage_backup() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("recoverable.txt");
        std::fs::write(&file_path, "before").unwrap();
        let tool = FileTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));

        let result = tool
            .execute(json!({
                "action": "write",
                "path": file_path.to_str().unwrap(),
                "content": "after"
            }))
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "after");
        let backups = std::fs::read_dir(workspace.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(".recoverable.txt.claw-backup-"))
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), "before");
        assert!(result.contains(&backups[0].display().to_string()));
    }

    #[tokio::test]
    async fn test_edit_replaces_string() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("edit_test.txt");

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        // Write initial content
        std::fs::write(&file_path, "hello world").unwrap();

        // Edit: replace "world" with "rust"
        let edit_result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "old_string": "world",
                "new_string": "rust"
            }))
            .await;
        assert!(edit_result.is_ok());
        assert!(edit_result.unwrap().contains("edited successfully"));

        // Verify
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "hello rust");
    }

    #[tokio::test]
    async fn test_edit_fails_when_old_string_not_found() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("edit_missing.txt");
        std::fs::write(&file_path, "hello world").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "old_string": "nonexistent",
                "new_string": "replacement"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("old_string not found")
        );
    }

    #[tokio::test]
    async fn test_edit_fails_when_old_string_not_unique() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("edit_dup.txt");
        std::fs::write(&file_path, "aaa bbb aaa").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "old_string": "aaa",
                "new_string": "ccc"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("must be unique"));
    }

    #[tokio::test]
    async fn test_edit_preserves_other_lines() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("multiline.txt");

        let initial = "line 1\nline 2\nline 3\nline 4\nline 5";
        std::fs::write(&file_path, initial).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        // Edit only line 3
        let edit_result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "old_string": "line 3",
                "new_string": "line THREE"
            }))
            .await;
        assert!(edit_result.is_ok());

        // Verify: only line 3 changed, all others preserved
        let content = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "line 1\nline 2\nline THREE\nline 4\nline 5");
    }

    // ── Preserved original tests ───────────────────────────────────────

    #[tokio::test]
    async fn test_file_missing_action() {
        let tool = FileTool::new();
        let result = tool.execute(json!({"path": "/tmp/test"})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing action"));
    }

    #[tokio::test]
    async fn test_file_missing_path() {
        let tool = FileTool::new();
        let result = tool.execute(json!({"action": "read"})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing path"));
    }

    #[tokio::test]
    async fn test_file_unknown_action() {
        let tool = FileTool::new();
        let result = tool
            .execute(json!({"action": "delete", "path": "/tmp/test"}))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Unknown action"));
    }

    #[tokio::test]
    async fn test_file_read_nonexistent() {
        let tool = FileTool::new();
        let result = tool
            .execute(json!({
                "action": "read",
                "path": "/nonexistent/path/to/file.txt"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Access denied"));
    }

    #[tokio::test]
    async fn test_file_non_string_action() {
        let tool = FileTool::new();
        let result = tool
            .execute(json!({"action": 123, "path": "/tmp/test"}))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing action"));

        let result = tool
            .execute(json!({"action": null, "path": "/tmp/test"}))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing action"));
    }

    #[tokio::test]
    async fn test_file_non_string_path() {
        let tool = FileTool::new();
        let result = tool.execute(json!({"action": "read", "path": 123})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing path"));

        let result = tool.execute(json!({"action": "read", "path": null})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing path"));
    }

    #[tokio::test]
    async fn test_file_null_arguments() {
        let tool = FileTool::new();
        let result = tool.execute(json!(null)).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing action"));
    }

    #[tokio::test]
    async fn test_write_missing_content() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("test.txt");

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "write",
                "path": file_path.to_str().unwrap()
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Missing content for write")
        );
    }

    #[tokio::test]
    async fn test_edit_missing_old_string() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("test.txt");
        std::fs::write(&file_path, "content").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "new_string": "replacement"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Missing old_string for edit")
        );
    }

    #[tokio::test]
    async fn test_edit_missing_new_string() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("test.txt");
        std::fs::write(&file_path, "content").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "old_string": "content"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Missing new_string for edit")
        );
    }

    // ── Additional path traversal security tests ─────────────────────

    #[tokio::test]
    async fn test_read_blocks_path_traversal() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "read",
                "path": "../../../etc/passwd"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    #[tokio::test]
    async fn test_read_blocks_symlink_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "classified").unwrap();

        let link = workspace.path().join("escape_link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&secret, &link).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "read",
                "path": link.to_str().unwrap()
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Access denied"));
    }

    #[test]
    fn test_path_sandbox_rejects_empty_path() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());

        // Empty string canonicalizes to CWD, which may or may not match workspace.
        // But if workspace is set up properly, empty path should resolve within it.
        // The key test is that it doesn't bypass the sandbox.
        let result = sandbox.relative_path("");
        // Either succeeds (empty resolves to workspace root) or fails validation.
        // What matters is it goes through the sandbox check.
        if let Ok(canonical) = result {
            let canonical_workspace = workspace.path().canonicalize().unwrap();
            assert!(canonical.starts_with(canonical_workspace));
        }
    }

    #[test]
    fn test_path_sandbox_rejects_absolute_path_outside_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("outside.txt");
        std::fs::write(&outside_file, "data").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let result = sandbox.relative_path(outside_file.to_str().unwrap());
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Access denied"));
    }

    #[test]
    fn test_path_sandbox_rejects_double_dot_slash_variants() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());

        // Various traversal patterns
        let attacks = vec![
            "../secret.txt",
            "foo/../../../etc/passwd",
            "./../../etc/shadow",
            "a/b/../../../escape",
        ];

        for attack in attacks {
            let result = sandbox.relative_path(attack);
            assert!(result.is_err(), "Expected rejection for path: {attack}");
        }
    }

    #[test]
    fn test_path_sandbox_allows_hidden_file_in_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let hidden = workspace.path().join(".hidden_config");
        std::fs::write(&hidden, "secret config").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let result = sandbox.relative_path(hidden.to_str().unwrap());
        assert!(result.is_ok());
    }

    #[test]
    fn test_path_sandbox_allows_nested_path_in_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let nested = workspace.path().join("a").join("b").join("c.txt");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "deep").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let result = sandbox.relative_path(nested.to_str().unwrap());
        assert!(result.is_ok());
    }

    #[test]
    fn test_path_sandbox_rejects_dot_dot_only() {
        let workspace = tempfile::tempdir().unwrap();
        let sandbox = PathSandbox::new(workspace.path().to_path_buf());

        let result = sandbox.relative_path("..");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Path traversal denied")
        );
    }

    // ── Edge-case tests: empty, binary, large files ────────────────────

    #[tokio::test]
    async fn test_read_empty_file() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("empty.txt");
        std::fs::write(&file_path, "").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({"action": "read", "path": file_path.to_str().unwrap()}))
            .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "");
    }

    #[tokio::test]
    async fn test_read_binary_file_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("binary.bin");
        // Write a binary file with null bytes
        std::fs::write(&file_path, b"hello\x00world\x00\x01\x02").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({"action": "read", "path": file_path.to_str().unwrap()}))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Binary file detected")
        );
    }

    #[tokio::test]
    async fn test_read_binary_png_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("image.png");
        // Simulate a PNG file header (starts with \x89PNG)
        let data = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        std::fs::write(&file_path, data).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({"action": "read", "path": file_path.to_str().unwrap()}))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Binary file detected")
        );
    }

    #[tokio::test]
    async fn test_read_large_file_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("huge.txt");
        // Create a file that exceeds the 10MB read limit.
        // We write just the size metadata, not actual content, to save test time.
        let target_size = MAX_READ_FILE_BYTES + 1;
        let f = std::fs::File::create(&file_path).unwrap();
        f.set_len(target_size).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({"action": "read", "path": file_path.to_str().unwrap()}))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("File too large"));
    }

    #[tokio::test]
    async fn test_read_file_at_size_limit_succeeds() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("just_right.txt");
        // A file just under the limit with all-ASCII content (no binary detection)
        let size = (MAX_READ_FILE_BYTES - 1) as usize;
        let content = "a".repeat(size);
        std::fs::write(&file_path, &content).unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({"action": "read", "path": file_path.to_str().unwrap()}))
            .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), size);
    }

    #[tokio::test]
    async fn test_write_empty_content() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("empty_write.txt");

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "write",
                "path": file_path.to_str().unwrap(),
                "content": ""
            }))
            .await;
        assert!(result.is_ok());
        assert_eq!(std::fs::read_to_string(&file_path).unwrap(), "");
    }

    #[tokio::test]
    async fn test_edit_on_empty_file_not_found() {
        let workspace = tempfile::tempdir().unwrap();
        let file_path = workspace.path().join("empty_edit.txt");
        std::fs::write(&file_path, "").unwrap();

        let sandbox = PathSandbox::new(workspace.path().to_path_buf());
        let tool = FileTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "action": "edit",
                "path": file_path.to_str().unwrap(),
                "old_string": "anything",
                "new_string": "replacement"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("old_string not found")
        );
    }
}
