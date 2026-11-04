//! Bash tool implementation
//!
//! Provides shell command execution for the Claw kernel.
//! Reuses `ShellTool`'s comprehensive AST-level security analysis
//! for dangerous command detection, preventing bypass attacks.

use async_trait::async_trait;
use claw_api::{Result, Tool};
use serde_json::Value;
#[cfg(not(feature = "sandbox"))]
use tokio::process::Command;
#[cfg(not(feature = "sandbox"))]
use tracing::error;
use tracing::{info, warn};

/// Bash tool for executing shell commands.
///
/// Delegates command safety analysis to `ShellTool::is_dangerous()` to get
/// comprehensive AST-level protection against bypass attacks (quoting,
/// operator chaining, path prefixes, env variable prefixes, eval wrapping,
/// subshell injection, fork bombs, etc.).
pub struct BashTool {
    shell_tool: crate::ShellTool,
}

impl BashTool {
    /// Create a new Bash tool
    #[must_use]
    pub fn new() -> Self {
        Self {
            shell_tool: crate::ShellTool::new(),
        }
    }
}

impl Default for BashTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Execute a bash command"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command to execute"
                }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        let command = arguments["command"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing command".to_string()))?;

        info!("Executing bash command (len={})", command.len());

        // Delegate to ShellTool's comprehensive AST-level security analysis.
        // This covers: operator splitting, quoting, path prefixes, env variable
        // prefixes, eval wrapping, sh -c wrapping, fork bombs, safe command
        // whitelisting, and platform-specific dangerous commands.
        if let Some(reason) = self.shell_tool.is_dangerous(command) {
            warn!(
                "Blocked dangerous command (len={}, reason: {})",
                command.len(),
                reason
            );
            return Err(claw_api::ClawError::Tool(format!(
                "Blocked dangerous command: {reason}"
            )));
        }

        #[cfg(feature = "sandbox")]
        {
            use claw_sandbox::{ResourceLimits, Sandbox, SandboxConfig};
            use std::time::Duration;

            let sandbox = Sandbox::with_resource_limits(
                SandboxConfig {
                    time_limit: Duration::from_secs(30),
                    ..SandboxConfig::default()
                },
                ResourceLimits {
                    memory_mb: 512,
                    cpu_secs: 30,
                    output_bytes: 1024 * 1024,
                },
            );
            return sandbox
                .execute_command("sh", &["-c".to_string(), command.to_string()])
                .await
                .map_err(|error| claw_api::ClawError::Tool(error.to_string()));
        }

        #[cfg(not(feature = "sandbox"))]
        // Execute the command
        let output = Command::new("sh")
            .arg("-c")
            .arg(command)
            .output()
            .await
            .map_err(|e| claw_api::ClawError::Tool(format!("Failed to execute command: {e}")))?;

        #[cfg(not(feature = "sandbox"))]
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        #[cfg(not(feature = "sandbox"))]
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        #[cfg(not(feature = "sandbox"))]
        if output.status.success() {
            info!("Command executed successfully");
            Ok(stdout)
        } else {
            error!("Command failed with status: {}", output.status);
            Err(claw_api::ClawError::Tool(format!(
                "Command failed: {}\n{}",
                output.status, stderr
            )))
        }
    }

    fn requires_confirmation(&self) -> bool {
        true
    }

    fn category(&self) -> &str {
        "system"
    }

    fn policy_hint(&self) -> claw_api::ToolPolicyHint {
        claw_api::ToolPolicyHint::Command
    }

    fn action_kind(&self) -> claw_api::ActionKind {
        claw_api::ActionKind::Shell
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["shell"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ── Security bypass tests: old implementation would miss these ──

    #[tokio::test]
    async fn test_bash_block_operator_chaining() {
        let tool = BashTool::new();
        // Old BashTool would let these through (only checked exact substrings)
        let result = tool
            .execute(json!({"command": "echo test && rm -rf /"}))
            .await;
        assert!(result.is_err(), "&& chaining should be blocked");
    }

    #[tokio::test]
    async fn test_bash_block_path_prefix() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": "/bin/rm -rf /"})).await;
        assert!(result.is_err(), "path prefix should be blocked");
    }

    #[tokio::test]
    async fn test_bash_block_eval_wrapping() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": "eval \"rm -rf /\""})).await;
        assert!(result.is_err(), "eval wrapping should be blocked");
    }

    #[tokio::test]
    async fn test_bash_block_newline_injection() {
        let tool = BashTool::new();
        let result = tool
            .execute(json!({"command": "echo hello\nrm -rf /"}))
            .await;
        assert!(result.is_err(), "newline injection should be blocked");
    }

    #[test]
    fn test_bash_tool_name() {
        let tool = BashTool::new();
        assert_eq!(tool.name(), "bash");
    }

    #[test]
    fn test_bash_tool_description() {
        let tool = BashTool::new();
        assert_eq!(tool.description(), "Execute a bash command");
    }

    #[test]
    fn test_bash_tool_parameters() {
        let tool = BashTool::new();
        let params = tool.parameters();
        assert!(params.is_object());
        assert!(params["properties"]["command"].is_object());
        assert_eq!(params["required"], json!(["command"]));
    }

    #[test]
    fn test_bash_tool_category() {
        let tool = BashTool::new();
        assert_eq!(tool.category(), "system");
    }

    #[test]
    fn test_bash_tool_requires_confirmation() {
        let tool = BashTool::new();
        assert!(tool.requires_confirmation());
    }

    #[tokio::test]
    async fn test_bash_execute_simple_command() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": "echo hello"})).await;
        // On Unix, sh -c "echo hello" should succeed
        // On Windows, sh may not be available, so we verify graceful handling
        match result {
            Ok(output) => assert_eq!(output.trim(), "hello"),
            Err(err) => {
                // Windows: sh is intentionally not a guaranteed host tool.
                let err = err.to_string();
                assert!(
                    cfg!(windows)
                        && (err.contains("Failed to execute command")
                            || err.contains("failed to start process")
                            || err.contains("program not found")),
                    "Unexpected error: {}",
                    err
                );
            }
        }
    }

    #[tokio::test]
    async fn test_bash_execute_missing_command() {
        let tool = BashTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Missing command"));
    }

    #[tokio::test]
    async fn test_bash_block_rm_rf() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": "rm -rf /"})).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Blocked dangerous command"));
    }

    #[tokio::test]
    async fn test_bash_block_rm_rf_star() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": "rm -rf /*"})).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Blocked dangerous command"));
    }

    #[tokio::test]
    async fn test_bash_block_mkfs() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": "mkfs.ext4 /dev/sda"})).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Blocked dangerous command"));
    }

    #[tokio::test]
    async fn test_bash_block_dd() {
        let tool = BashTool::new();
        let result = tool
            .execute(json!({"command": "dd if=/dev/zero of=/dev/sda"}))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Blocked dangerous command"));
    }

    #[tokio::test]
    async fn test_bash_block_fork_bomb() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": ":(){ :|:& };:"})).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Blocked dangerous command"));
    }

    #[tokio::test]
    async fn test_bash_empty_command() {
        let tool = BashTool::new();
        let result = tool.execute(json!({"command": ""})).await;
        // Empty string is still a valid string, so it will be parsed but may fail execution
        // depending on the shell. It should not panic.
        assert!(result.is_ok() || result.is_err());
    }

    #[tokio::test]
    async fn test_bash_command_non_string() {
        let tool = BashTool::new();
        // number as command
        let result = tool.execute(json!({"command": 123})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing command"));

        // bool as command
        let result = tool.execute(json!({"command": true})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing command"));

        // array as command
        let result = tool.execute(json!({"command": ["echo", "hello"]})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing command"));

        // null as command
        let result = tool.execute(json!({"command": null})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing command"));
    }

    #[tokio::test]
    async fn test_bash_command_with_null_arguments() {
        let tool = BashTool::new();
        let result = tool.execute(json!(null)).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing command"));
    }
}
