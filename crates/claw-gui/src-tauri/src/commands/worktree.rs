//! Worktree management commands
//!
//! File tree browsing, git status, diff viewing, branch management.

use crate::state::{AppState, FileEntry, FileStatus, GitStatus, WorktreeState};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use tauri::State;

type ScanDirectoryFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<FileEntry>, String>> + Send>>;

/// Scan and return the worktree file tree
#[tauri::command]
pub async fn scan_worktree(
    state: State<'_, AppState>,
    root: Option<String>,
    max_depth: Option<usize>,
) -> Result<WorktreeState, String> {
    state.ensure_open()?;
    let requested_root = root.unwrap_or_else(|| {
        state
            .facade
            .current_snapshot()
            .config
            .workspace
            .root
            .to_string_lossy()
            .to_string()
    });
    let root_path = validate_workspace_root(&state, &requested_root)?
        .to_string_lossy()
        .to_string();
    let max_depth = max_depth.unwrap_or(4);

    let files = scan_directory(&root_path, 0, max_depth).await?;
    let git_status = get_git_status(&root_path).await;

    let wt = WorktreeState {
        root_path: root_path.clone(),
        current_branch: git_status.branch.clone(),
        files,
        git_status,
        recent_branches: get_recent_branches(&root_path).await,
    };

    Ok(wt)
}

/// Get diff for a specific file
#[tauri::command]
pub async fn get_file_diff(
    state: State<'_, AppState>,
    path: String,
    staged: Option<bool>,
) -> Result<String, String> {
    state.ensure_open()?;
    let root = workspace_root(&state)?;
    let relative_path = validate_relative_path(&root, &path)?;
    let staged = staged.unwrap_or(false);
    let args = if staged {
        vec!["diff", "--cached", "--", &relative_path]
    } else {
        vec!["diff", "--", &relative_path]
    };

    tokio::process::Command::new("git")
        .args(&args)
        .current_dir(&root)
        .output()
        .await
        .map(|o| {
            if o.status.success() {
                String::from_utf8_lossy(&o.stdout).to_string()
            } else {
                format!("git diff failed: {}", String::from_utf8_lossy(&o.stderr))
            }
        })
        .map_err(|e| format!("Failed to get diff: {e}"))
}

/// Get current git branch
#[tauri::command]
pub async fn get_current_branch(state: State<'_, AppState>) -> Result<String, String> {
    state.ensure_open()?;
    let root = workspace_root(&state)?;
    tokio::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(root)
        .output()
        .await
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .map_err(|e| format!("Failed to get branch: {e}"))
}

/// List all branches
#[tauri::command]
pub async fn list_branches(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    state.ensure_open()?;
    let root = workspace_root(&state)?;
    let output = tokio::process::Command::new("git")
        .args(["branch", "-a", "--format=%(refname:short)"])
        .current_dir(root)
        .output()
        .await
        .map_err(|e| format!("Failed to list branches: {e}"))?;

    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

#[derive(Debug, Deserialize)]
pub struct WorktreeActionRequest {
    pub action: String,
    #[serde(default)]
    pub paths: Vec<String>,
    pub message: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
}

/// Controlled worktree mutation entrypoint. Until the runtime capability,
/// durable confirmation, audit reference, and preimage store are connected,
/// mutations fail closed after validating their requested scope.
#[tauri::command]
pub async fn request_worktree_action(
    state: State<'_, AppState>,
    request: WorktreeActionRequest,
) -> Result<serde_json::Value, String> {
    state.ensure_open()?;
    let root = workspace_root(&state)?;
    match request.action.trim() {
        "stage" => {
            if request.paths.is_empty() {
                return Err("At least one workspace-relative path is required".to_string());
            }
            for path in &request.paths {
                validate_relative_path(&root, path)?;
            }
        }
        "commit" => {
            if request
                .message
                .as_deref()
                .is_none_or(|message| message.trim().is_empty())
            {
                return Err("A non-empty commit message is required".to_string());
            }
        }
        other => return Err(format!("Unsupported worktree action '{other}'")),
    }
    let _ = request.confirmed;
    Err("Unavailable: worktree mutations require the RuntimeFacade capability, durable confirmation, audit, and preimage path".to_string())
}

// ── Internal helpers ─────────────────────────────────────────────────

fn scan_directory(root: &str, depth: usize, max_depth: usize) -> ScanDirectoryFuture {
    let root = root.to_string();
    Box::pin(async move {
        if depth > max_depth {
            return Ok(Vec::new());
        }

        let mut entries = Vec::new();
        let mut read_dir = tokio::fs::read_dir(&root)
            .await
            .map_err(|e| format!("Failed to read dir: {e}"))?;

        while let Some(entry) = read_dir
            .next_entry()
            .await
            .map_err(|e| format!("Failed to read entry: {e}"))?
        {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }

            let path = entry.path();
            let metadata = entry
                .metadata()
                .await
                .map_err(|e| format!("Failed to read metadata: {e}"))?;

            let is_dir = metadata.is_dir();
            let icon = if is_dir {
                "folder".to_string()
            } else {
                file_icon(&name)
            };

            entries.push(FileEntry {
                path: path.to_string_lossy().to_string(),
                name: name.clone(),
                is_dir,
                depth,
                status: FileStatus::Unmodified,
                size: if is_dir { 0 } else { metadata.len() },
                icon,
            });

            if is_dir {
                let children = scan_directory(&path.to_string_lossy(), depth + 1, max_depth)
                    .await
                    .unwrap_or_default();
                entries.extend(children);
            }
        }

        entries.sort_by(|a, b| match (a.is_dir, b.is_dir) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.name.cmp(&b.name),
        });
        Ok(entries)
    })
}

fn workspace_root(state: &State<'_, AppState>) -> Result<PathBuf, String> {
    let requested = state
        .facade
        .current_snapshot()
        .config
        .workspace
        .root
        .clone();
    requested
        .canonicalize()
        .map_err(|error| format!("Unable to resolve active workspace root: {error}"))
}

fn validate_workspace_root(
    state: &State<'_, AppState>,
    requested: &str,
) -> Result<PathBuf, String> {
    let candidate = Path::new(requested)
        .canonicalize()
        .map_err(|error| format!("Worktree root is not accessible: {error}"))?;
    let config = state.facade.current_snapshot().config.clone();
    let managed = config
        .workspace
        .managed_roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .collect::<Vec<_>>();
    if !managed.iter().any(|root| root == &candidate) {
        return Err("Worktree root must be one of the managed workspaces".to_string());
    }
    Ok(candidate)
}

fn validate_relative_path(root: &Path, requested: &str) -> Result<String, String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("Workspace root is not accessible: {error}"))?;
    let relative = Path::new(requested);
    if relative.as_os_str().is_empty() || relative.is_absolute() {
        return Err("A workspace-relative path is required".to_string());
    }
    if relative
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err("Parent traversal is not allowed".to_string());
    }
    let candidate = root.join(relative);
    let parent = candidate
        .parent()
        .ok_or_else(|| "Invalid workspace path".to_string())?
        .canonicalize()
        .map_err(|error| format!("Workspace path is not accessible: {error}"))?;
    if !parent.starts_with(&root) {
        return Err("Workspace path escapes the application workspace".to_string());
    }
    Ok(relative.to_string_lossy().replace('\\', "/"))
}

fn file_icon(name: &str) -> String {
    match name.rsplit('.').next().unwrap_or("") {
        "rs" => "rust".to_string(),
        "py" => "python".to_string(),
        "js" | "jsx" => "javascript".to_string(),
        "ts" | "tsx" => "typescript".to_string(),
        "toml" | "yaml" | "yml" | "json" => "config".to_string(),
        "md" | "txt" | "rst" => "text".to_string(),
        "sh" | "bash" | "zsh" => "shell".to_string(),
        "lock" => "lock".to_string(),
        _ => "file".to_string(),
    }
}

async fn get_git_status(root: &str) -> GitStatus {
    let output = tokio::process::Command::new("git")
        .args(["status", "--porcelain=v2", "--branch"])
        .current_dir(root)
        .output()
        .await;

    match output {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let mut status = GitStatus {
                is_clean: true,
                ..GitStatus::default()
            };

            for line in text.lines() {
                if line.starts_with("# branch.head") {
                    status.branch = line.split_whitespace().last().unwrap_or("main").to_string();
                } else if line.starts_with("1 ") || line.starts_with("2 ") {
                    status.modified += 1;
                    status.is_clean = false;
                } else if line.starts_with("? ") {
                    status.untracked += 1;
                    status.is_clean = false;
                }
            }
            status
        }
        _ => GitStatus {
            branch: "unknown".to_string(),
            ..Default::default()
        },
    }
}

async fn get_recent_branches(root: &str) -> Vec<String> {
    tokio::process::Command::new("git")
        .args([
            "branch",
            "--sort=-committerdate",
            "--format=%(refname:short)",
        ])
        .current_dir(root)
        .output()
        .await
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .take(10)
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_absolute_and_parent_traversal_paths() {
        let root = std::env::temp_dir();
        assert!(validate_relative_path(&root, "C:/outside.txt").is_err());
        assert!(validate_relative_path(&root, "../outside.txt").is_err());
    }

    #[test]
    fn accepts_existing_workspace_relative_path() {
        let root = std::env::temp_dir();
        let file = root.join(format!("claw-worktree-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&file, "test").expect("create test file");
        let relative = file
            .strip_prefix(&root)
            .expect("relative path")
            .to_string_lossy()
            .to_string();
        assert!(validate_relative_path(&root, &relative).is_ok());
        std::fs::remove_file(file).expect("remove test file");
    }
}
