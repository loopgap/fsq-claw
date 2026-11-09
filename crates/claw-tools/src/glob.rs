//! Glob tool implementation
//!
//! Provides file pattern matching for the Claw kernel.
//! Includes path sandboxing to restrict searches to the workspace directory.

use async_trait::async_trait;
use claw_api::{Result, Tool};
use glob::Pattern;
use serde_json::Value;
use std::path::PathBuf;

use tracing::{error, info};

use crate::file::{OpenedSandboxDir, PathSandbox};

/// Default maximum number of glob results to return
const DEFAULT_MAX_RESULTS: usize = 1000;
/// Glob tool for file pattern matching
pub struct GlobTool {
    sandbox: PathSandbox,
}

impl GlobTool {
    /// Create a new Glob tool with workspace sandbox from CWD
    #[must_use]
    pub fn new() -> Self {
        Self {
            sandbox: PathSandbox::from_cwd(),
        }
    }

    /// Create a new Glob tool with a specific path sandbox
    #[must_use]
    pub fn with_sandbox(sandbox: PathSandbox) -> Self {
        Self { sandbox }
    }
}

impl Default for GlobTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Find files matching a pattern"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "The glob pattern"
                },
                "path": {
                    "type": "string",
                    "description": "The root path to search from"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let pattern = arguments["pattern"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing pattern".to_string()))?
            .to_string();

        let root_path = arguments["path"].as_str().unwrap_or(".");

        let pattern = Pattern::new(&pattern).map_err(|error| {
            error!("Invalid glob pattern: {}", error);
            claw_api::ClawError::Tool(format!("Invalid glob pattern: {error}"))
        })?;
        let root = self.sandbox.open_dir_nofollow(root_path)?;

        info!(
            "Searching for files matching pattern: {} in {}",
            pattern,
            root.path.display()
        );

        let results = tokio::task::spawn_blocking(move || {
            let mut matches = Vec::new();
            collect_matches(root, PathBuf::new(), &pattern, &mut matches);
            matches
        })
        .await
        .map_err(|e| claw_api::ClawError::Tool(format!("Task join error: {e}")))?;

        info!("Found {} matching files", results.len());
        Ok(serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".to_string()))
    }

    fn category(&self) -> &str {
        "search"
    }

    fn policy_hint(&self) -> claw_api::ToolPolicyHint {
        claw_api::ToolPolicyHint::SearchPath
    }

    fn action_kind(&self) -> claw_api::ActionKind {
        claw_api::ActionKind::Search
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["file-read"]
    }

    fn semantics(&self) -> claw_api::ToolSemantics {
        claw_api::ToolSemantics {
            read_only: true,
            idempotent: true,
            destructive: false,
            external_side_effect: false,
            safety_action: false,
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

fn collect_matches(
    dir: OpenedSandboxDir,
    relative_dir: PathBuf,
    pattern: &Pattern,
    matches: &mut Vec<String>,
) {
    if matches.len() >= DEFAULT_MAX_RESULTS {
        return;
    }
    let entries = match dir.entries() {
        Ok(entries) => entries,
        Err(error) => {
            error!("Failed to read directory {}: {}", dir.path.display(), error);
            return;
        }
    };
    for entry in entries {
        if matches.len() >= DEFAULT_MAX_RESULTS {
            info!("Reached maximum result limit of {}", DEFAULT_MAX_RESULTS);
            return;
        }
        let relative = relative_dir.join(&entry.name);
        if entry.is_file {
            if pattern.matches_path(&relative) && dir.open_file_nofollow(&entry.name).is_ok() {
                matches.push(dir.path.join(&entry.name).display().to_string());
            }
        } else if entry.is_dir
            && let Ok(child) = dir.open_dir_nofollow(&entry.name)
        {
            collect_matches(child, relative, pattern, matches);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_glob_tool_name() {
        let tool = GlobTool::new();
        assert_eq!(tool.name(), "glob");
    }

    #[test]
    fn test_glob_tool_description() {
        let tool = GlobTool::new();
        assert_eq!(tool.description(), "Find files matching a pattern");
    }

    #[test]
    fn test_glob_tool_parameters() {
        let tool = GlobTool::new();
        let params = tool.parameters();
        assert!(params.is_object());
        assert!(params["properties"]["pattern"].is_object());
        assert!(params["properties"]["path"].is_object());
        assert_eq!(params["required"], json!(["pattern"]));
    }

    #[test]
    fn test_glob_tool_category() {
        let tool = GlobTool::new();
        assert_eq!(tool.category(), "search");
    }

    #[tokio::test]
    async fn test_glob_missing_pattern() {
        let tool = GlobTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));
    }

    #[tokio::test]
    async fn test_glob_with_current_dir() {
        let tool = GlobTool::new();
        let result = tool
            .execute(json!({
                "pattern": "*.toml",
                "path": "."
            }))
            .await;
        // Should succeed (may find Cargo.toml or return empty)
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_glob_invalid_pattern() {
        let tool = GlobTool::new();
        // Glob patterns with unmatched brackets are invalid
        let result = tool
            .execute(json!({
                "pattern": "[invalid",
                "path": "."
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Invalid glob pattern")
        );
    }

    #[tokio::test]
    async fn test_glob_nonexistent_path() {
        let tool = GlobTool::new();
        let result = tool
            .execute(json!({
                "pattern": "*.rs",
                "path": "/nonexistent/directory"
            }))
            .await;
        // Should fail: path is outside workspace sandbox
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_glob_non_string_pattern() {
        let tool = GlobTool::new();
        // number as pattern
        let result = tool.execute(json!({"pattern": 123})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));

        // null as pattern
        let result = tool.execute(json!({"pattern": null})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));

        // array as pattern
        let result = tool.execute(json!({"pattern": ["*.rs"]})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));
    }

    #[tokio::test]
    async fn test_glob_null_arguments() {
        let tool = GlobTool::new();
        let result = tool.execute(json!(null)).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));
    }

    #[tokio::test]
    async fn test_glob_no_matches() {
        let tool = GlobTool::new();
        let result = tool
            .execute(json!({
                "pattern": "*.nonexistent_extension_xyz",
                "path": "."
            }))
            .await;
        assert!(result.is_ok());
        let result_str = result.unwrap();
        assert_eq!(result_str, "[]");
    }

    #[tokio::test]
    async fn test_glob_does_not_return_symlinked_files() {
        let workspace = tempfile::tempdir().unwrap();
        let real_file = workspace.path().join("real.txt");
        tokio::fs::write(&real_file, "data").await.unwrap();
        let search_dir = workspace.path().join("search");
        tokio::fs::create_dir(&search_dir).await.unwrap();
        let link = search_dir.join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_file, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&real_file, &link).unwrap();

        let tool = GlobTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));
        let result = tool
            .execute(json!({
                "pattern": "*.txt",
                "path": search_dir.to_string_lossy()
            }))
            .await
            .unwrap();

        assert_eq!(result, "[]");
    }

    #[tokio::test]
    async fn test_glob_rs_files() {
        let tool = GlobTool::new();
        // Search for *.rs files in the current crate's src directory
        let result = tool
            .execute(json!({
                "pattern": "*.rs",
                "path": "src"
            }))
            .await;
        assert!(result.is_ok());
        let result_str = result.unwrap();
        // Should find at least the source files in src/
        let files: Vec<String> = serde_json::from_str(&result_str).unwrap();
        assert!(!files.is_empty(), "Expected at least one .rs file in src/");
        // All results should end with .rs
        for f in &files {
            assert!(f.ends_with(".rs"), "Expected .rs file, got: {}", f);
        }
    }

    #[test]
    fn test_default_max_results_constant() {
        // Verify the constant is set to the expected value
        assert_eq!(DEFAULT_MAX_RESULTS, 1000);
    }
}
