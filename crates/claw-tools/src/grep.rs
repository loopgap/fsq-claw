//! Grep tool implementation
//!
//! Provides pattern search in files for the Claw kernel.
//! Includes path sandboxing to restrict searches to the workspace directory.

use async_trait::async_trait;
use claw_api::{Result, Tool};
use regex::Regex;
use serde_json::Value;
use std::io::Read;
use tracing::{error, info};

use crate::file::{OpenedSandboxDir, OpenedSandboxFile, PathSandbox};

/// Default maximum number of grep results to return.
const DEFAULT_MAX_RESULTS: usize = 1000;

/// Grep tool for searching file contents
pub struct GrepTool {
    sandbox: PathSandbox,
}

impl GrepTool {
    /// Create a new Grep tool with workspace sandbox from CWD
    #[must_use]
    pub fn new() -> Self {
        Self {
            sandbox: PathSandbox::from_cwd(),
        }
    }

    /// Create a new Grep tool with a specific path sandbox
    #[must_use]
    pub fn with_sandbox(sandbox: PathSandbox) -> Self {
        Self { sandbox }
    }
}

impl Default for GrepTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search for patterns in files"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "The search pattern (regex)"
                },
                "path": {
                    "type": "string",
                    "description": "The path to search in"
                }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let pattern = arguments["pattern"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing pattern".to_string()))?;

        let search_path = arguments["path"].as_str().unwrap_or(".");

        let re = Regex::new(pattern)
            .map_err(|e| claw_api::ClawError::Tool(format!("Invalid regex pattern: {e}")))?;

        let directory = self.sandbox.open_dir_nofollow(search_path);
        let file = if directory.is_err() {
            Some(self.sandbox.open_file_nofollow(search_path, |options| {
                options.read(true);
            })?)
        } else {
            None
        };
        let display_path = match &directory {
            Ok(opened) => &opened.path,
            Err(_) => &file.as_ref().expect("file handle is present").path,
        };
        info!(
            "Searching for pattern '{}' in {}",
            pattern,
            display_path.display()
        );

        let results = tokio::task::spawn_blocking(move || {
            let mut results = Vec::new();
            if let Ok(directory) = directory {
                search_dir(directory, &re, &mut results);
            } else if let Some(file) = file {
                search_file(file, &re, &mut results);
            }
            results
        })
        .await
        .map_err(|error| claw_api::ClawError::Tool(format!("Task join error: {error}")))?;

        info!("Found {} matches", results.len());
        if results.len() >= DEFAULT_MAX_RESULTS {
            info!("Reached maximum result limit of {}", DEFAULT_MAX_RESULTS);
        }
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

/// Search a single file for pattern matches.
/// Stops adding results once `DEFAULT_MAX_RESULTS` is reached.
fn search_file(mut opened: OpenedSandboxFile, re: &Regex, results: &mut Vec<serde_json::Value>) {
    if results.len() >= DEFAULT_MAX_RESULTS {
        return;
    }
    let mut content = String::new();
    if let Err(error) = opened.file.read_to_string(&mut content) {
        error!("Failed to read file {}: {}", opened.path.display(), error);
        return;
    }
    for (line_num, line) in content.lines().enumerate() {
        if results.len() >= DEFAULT_MAX_RESULTS {
            return;
        }
        if re.is_match(line) {
            results.push(serde_json::json!({
                "file": opened.path.display().to_string(),
                "line": line_num + 1,
                "content": line.to_string()
            }));
        }
    }
}

fn search_dir(dir: OpenedSandboxDir, re: &Regex, results: &mut Vec<serde_json::Value>) {
    if results.len() >= DEFAULT_MAX_RESULTS {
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
        if results.len() >= DEFAULT_MAX_RESULTS {
            return;
        }
        if entry.is_file {
            if let Ok(file) = dir.open_file_nofollow(&entry.name) {
                search_file(file, re, results);
            }
        } else if entry.is_dir
            && let Ok(child) = dir.open_dir_nofollow(&entry.name)
        {
            search_dir(child, re, results);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_grep_tool_name() {
        let tool = GrepTool::new();
        assert_eq!(tool.name(), "grep");
    }

    #[test]
    fn test_grep_tool_description() {
        let tool = GrepTool::new();
        assert_eq!(tool.description(), "Search for patterns in files");
    }

    #[test]
    fn test_grep_tool_parameters() {
        let tool = GrepTool::new();
        let params = tool.parameters();
        assert!(params.is_object());
        assert!(params["properties"]["pattern"].is_object());
        assert!(params["properties"]["path"].is_object());
        assert_eq!(params["required"], json!(["pattern"]));
    }

    #[test]
    fn test_grep_tool_category() {
        let tool = GrepTool::new();
        assert_eq!(tool.category(), "search");
    }

    #[tokio::test]
    async fn test_grep_missing_pattern() {
        let tool = GrepTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));
    }

    #[tokio::test]
    async fn test_grep_invalid_regex() {
        let tool = GrepTool::new();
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
                .contains("Invalid regex pattern")
        );
    }

    #[tokio::test]
    async fn test_grep_in_file() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("claw_grep_test.txt");
        let path_str = file_path.to_string_lossy().to_string();

        // Create test file
        tokio::fs::write(&file_path, "line1\nhello world\nline3\nhello again")
            .await
            .unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "pattern": "hello",
                "path": path_str
            }))
            .await;

        assert!(result.is_ok());
        let result_str = result.unwrap();
        assert!(result_str.contains("hello world"));
        assert!(result_str.contains("hello again"));
    }

    #[tokio::test]
    async fn test_grep_blocks_path_outside_workspace() {
        let tool = GrepTool::new(); // uses CWD as sandbox
        let result = tool
            .execute(json!({
                "pattern": "hello",
                "path": "/nonexistent/path/to/file.txt"
            }))
            .await;
        // Should be blocked by sandbox (path is outside workspace)
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("denied") || err_msg.contains("Access denied"));
    }

    #[tokio::test]
    async fn test_grep_non_string_pattern() {
        let tool = GrepTool::new();
        // number as pattern
        let result = tool.execute(json!({"pattern": 123})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));

        // null as pattern
        let result = tool.execute(json!({"pattern": null})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));

        // bool as pattern
        let result = tool.execute(json!({"pattern": true})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));

        // array as pattern
        let result = tool.execute(json!({"pattern": ["hello"]})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));
    }

    #[tokio::test]
    async fn test_grep_null_arguments() {
        let tool = GrepTool::new();
        let result = tool.execute(json!(null)).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing pattern"));
    }

    #[tokio::test]
    async fn test_grep_no_matches() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("claw_grep_no_match_test.txt");
        let path_str = file_path.to_string_lossy().to_string();

        // Create test file
        tokio::fs::write(&file_path, "line1\nline2\nline3")
            .await
            .unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "pattern": "nonexistent_pattern_xyz",
                "path": path_str
            }))
            .await;

        assert!(result.is_ok());
        let result_str = result.unwrap();
        assert_eq!(result_str, "[]");
    }

    #[tokio::test]
    async fn test_grep_in_directory() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let test_dir = tmp_dir.path().join("claw_grep_dir_test");
        let dir_str = test_dir.to_string_lossy().to_string();

        // Create test directory and file
        tokio::fs::create_dir_all(&test_dir).await.unwrap();
        let file_path = test_dir.join("test.txt");
        tokio::fs::write(&file_path, "hello world\nfoo bar\nbaz hello")
            .await
            .unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "pattern": "hello",
                "path": dir_str
            }))
            .await;

        assert!(result.is_ok());
        let result_str = result.unwrap();
        assert!(result_str.contains("hello world"));
        assert!(result_str.contains("baz hello"));
    }

    #[tokio::test]
    async fn test_grep_directory_does_not_follow_symlinked_files() {
        let workspace = tempfile::tempdir().unwrap();
        let real_file = workspace.path().join("real.txt");
        tokio::fs::write(&real_file, "linked secret").await.unwrap();
        let search_dir = workspace.path().join("search");
        tokio::fs::create_dir(&search_dir).await.unwrap();
        let link = search_dir.join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_file, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&real_file, &link).unwrap();

        let tool = GrepTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));
        let result = tool
            .execute(json!({
                "pattern": "linked secret",
                "path": search_dir.to_string_lossy()
            }))
            .await
            .unwrap();

        assert_eq!(result, "[]");
    }

    #[tokio::test]
    async fn test_grep_sandbox_blocks_path_traversal() {
        let tool = GrepTool::new();
        let result = tool
            .execute(json!({
                "pattern": "password",
                "path": "../../../etc/passwd"
            }))
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Path traversal"));
    }

    // ── Edge-case tests: empty file, binary file, malicious patterns ───

    #[tokio::test]
    async fn test_grep_empty_file_no_matches() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("empty.txt");
        tokio::fs::write(&file_path, "").await.unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "pattern": "anything",
                "path": file_path.to_string_lossy()
            }))
            .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "[]");
    }

    #[tokio::test]
    async fn test_grep_binary_file_no_panic() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("binary.bin");
        // Write binary content with null bytes
        tokio::fs::write(&file_path, b"hello\x00world\x00\x01\x02\x03")
            .await
            .unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        // Should not panic on binary content; may find matches or not
        let result = tool
            .execute(json!({
                "pattern": "hello",
                "path": file_path.to_string_lossy()
            }))
            .await;
        // We don't assert success/failure — just that it doesn't panic.
        // The file contains "hello" but also null bytes; read_to_string
        // will fail on invalid UTF-8, which is fine (logged as error, returns []).
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_grep_regex_like_pattern_no_redos() {
        // This is a "pathological" regex pattern that could cause ReDoS in
        // backtracking regex engines. The `regex` crate uses finite automata
        // and is immune, but we verify it completes in bounded time.
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("redos_test.txt");
        let long_string = "a".repeat(10_000);
        tokio::fs::write(&file_path, &long_string).await.unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        // Classic ReDoS pattern: (a+)+b against a string of only 'a's
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tool.execute(json!({
                "pattern": "(a+)+b",
                "path": file_path.to_string_lossy()
            })),
        )
        .await;
        assert!(
            result.is_ok(),
            "Regex matching took too long — possible ReDoS"
        );
        assert!(result.unwrap().is_ok());
    }

    #[tokio::test]
    async fn test_grep_complex_nested_regex_no_redos() {
        // Another common ReDoS pattern
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("redos2.txt");
        let payload = "a".repeat(5_000) + "!";
        tokio::fs::write(&file_path, &payload).await.unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tool.execute(json!({
                "pattern": "(a|a)+b",
                "path": file_path.to_string_lossy()
            })),
        )
        .await
        .expect("Regex matching took too long — possible ReDoS")
        .expect("Valid nested regex search should succeed");
        assert_eq!(result, "[]");
    }

    #[tokio::test]
    async fn test_grep_result_limit_enforced() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("many_matches.txt");
        // Create a file where every line matches
        let content = (0..2000)
            .map(|i| format!("match_line_{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        tokio::fs::write(&file_path, &content).await.unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "pattern": "match_line_",
                "path": file_path.to_string_lossy()
            }))
            .await;
        assert!(result.is_ok());
        let result_str = result.unwrap();
        let results: Vec<serde_json::Value> = serde_json::from_str(&result_str).unwrap();
        assert!(
            results.len() <= DEFAULT_MAX_RESULTS,
            "Results exceeded limit: got {}",
            results.len()
        );
    }

    #[tokio::test]
    async fn test_grep_multiline_content_matching() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("multiline.txt");
        let content = "first line\nsecond line\nthird line\nfourth line";
        tokio::fs::write(&file_path, content).await.unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        let result = tool
            .execute(json!({
                "pattern": "line",
                "path": file_path.to_string_lossy()
            }))
            .await;
        assert!(result.is_ok());
        let result_str = result.unwrap();
        let results: Vec<serde_json::Value> = serde_json::from_str(&result_str).unwrap();
        assert_eq!(results.len(), 4);
        // Verify line numbers are correct
        assert_eq!(results[0]["line"], 1);
        assert_eq!(results[1]["line"], 2);
        assert_eq!(results[2]["line"], 3);
        assert_eq!(results[3]["line"], 4);
    }

    #[tokio::test]
    async fn test_grep_special_characters_in_pattern() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file_path = tmp_dir.path().join("special.txt");
        let content = "price: $100.00\ncode: [ABC-123]\nregex: a+b=c";
        tokio::fs::write(&file_path, content).await.unwrap();

        let sandbox = PathSandbox::new(tmp_dir.path().to_path_buf());
        let tool = GrepTool::with_sandbox(sandbox);

        // Match literal $
        let result = tool
            .execute(json!({
                "pattern": "\\$100",
                "path": file_path.to_string_lossy()
            }))
            .await;
        assert!(result.is_ok());
        assert!(result.unwrap().contains("$100.00"));

        // Match literal []
        let result = tool
            .execute(json!({
                "pattern": "\\[ABC",
                "path": file_path.to_string_lossy()
            }))
            .await;
        assert!(result.is_ok());
        assert!(result.unwrap().contains("[ABC-123]"));
    }
}
