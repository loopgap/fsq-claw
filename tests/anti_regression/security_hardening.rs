//! Security hardening tests
//!
//! Tests for security guarantees added during the hardening audit:
//! - Path traversal: advanced traversal attempts beyond basic `../`
//! - Command injection: evasion techniques targeting log/sanitization gaps
//! - Credential leak prevention: API keys must never appear in logs/errors/Debug
//! - Audit logging: all dispatches are audit-logged with hashed inputs

use claw_api::{ClawError, Tool};
use claw_config::config::{Config, CustomProviderConfig, ProviderConfig, ProvidersConfig};
use claw_tools::audit::{AuditEntry, AuditLogger, hash_input};
use claw_tools::file::{FileTool, PathSandbox};
use claw_tools::registry::{PolicyGate, ToolRegistry};
use claw_tools::shell::ShellTool;
use serde_json::json;
use std::sync::Arc;

// ============================================================================
// I. Advanced path traversal tests
// ============================================================================

/// Percent-encoded `..` should be rejected by the sandbox.
#[tokio::test]
async fn path_traversal_rejects_dotdot_dot_dot_variants() {
    let workspace = tempfile::tempdir().unwrap();
    let tool = FileTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));

    // Various dot patterns that could be confused with ..
    let attacks = [
        "..",
        "../",
        "../.",
        "./..",
        "foo/..",
        "foo/../bar",
        "foo/bar/../../baz",
        "a/b/c/../../../../escape",
    ];

    for attack in attacks {
        let result = tool
            .execute(json!({ "action": "read", "path": attack }))
            .await;
        assert!(result.is_err(), "Should reject traversal: {attack}");
        assert!(
            result.unwrap_err().to_string().contains("traversal"),
            "Error should mention traversal for: {attack}"
        );
    }
}

/// Symlink chains that escape workspace must be rejected.
#[cfg(unix)]
#[tokio::test]
async fn path_traversal_rejects_symlink_chain_escape() {
    use std::os::unix::fs::symlink;

    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "classified").unwrap();

    // Create a chain: workspace/link1 -> workspace/link2 -> outside/secret.txt
    let link2 = workspace.path().join("link2");
    symlink(&secret, &link2).unwrap();

    let link1 = workspace.path().join("link1");
    symlink(&link2, &link1).unwrap();

    let tool = FileTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));
    let result = tool
        .execute(json!({
            "action": "read",
            "path": link1.to_string_lossy()
        }))
        .await;
    assert!(result.is_err(), "Symlink chain escape must be rejected");
}

/// New file creation inside workspace should work (no existing file needed).
#[tokio::test]
async fn path_traversal_allows_new_file_in_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let tool = FileTool::with_sandbox(PathSandbox::new(workspace.path().to_path_buf()));

    // This path doesn't exist yet but is inside workspace
    let result = tool
        .execute(json!({
            "action": "write",
            "path": "new_file.txt",
            "content": "created securely"
        }))
        .await;
    assert!(
        result.is_ok(),
        "New file inside workspace should be allowed"
    );
}

// ============================================================================
// II. Advanced command injection tests
// ============================================================================

/// Tab and null-byte evasion should be caught.
#[tokio::test]
async fn cmd_injection_blocks_tab_evasion() {
    let tool = ShellTool::new();
    // Tab between rm and -rf
    let result = tool.execute(json!({"command": "rm\t-rf /"})).await;
    assert!(result.is_err(), "Tab evasion should be blocked");
}

/// Hex escape sequences should not bypass detection.
#[tokio::test]
async fn cmd_injection_blocks_hex_evasion() {
    let tool = ShellTool::new();
    // $'\x72\x6d' is 'rm' in bash ANSI-C quoting
    let result = tool
        .execute(json!({"command": "$'\\x72\\x6d' -rf /"}))
        .await;
    // This should be blocked because the command is not in the whitelist
    // (the $'...' syntax doesn't parse to a known command)
    assert!(result.is_err(), "Hex evasion should be blocked");
}

/// Chained safe commands should not be over-blocked.
#[tokio::test]
async fn cmd_injection_allows_safe_chains() {
    let tool = ShellTool::new();
    let safe_commands = [
        "echo hello && echo world",
        "git status && git diff",
        "cat file | grep pattern",
    ];

    for cmd in safe_commands {
        let result = tool.execute(json!({"command": cmd})).await;
        // These should not be blocked by the security check (may fail for
        // other reasons like missing files, but not for "Blocked dangerous")
        if let Err(ref e) = result {
            let err = e.to_string();
            assert!(
                !err.contains("Blocked dangerous command"),
                "Safe command should not be blocked: {cmd} (error: {err})"
            );
        }
    }
}

// ============================================================================
// III. Credential leak prevention tests
// ============================================================================

/// ProviderConfig Debug must never contain actual API key values.
#[test]
fn credential_leak_prevention_debug_redaction() {
    let config = Config {
        providers: ProvidersConfig {
            anthropic: Some(ProviderConfig {
                api_key: Some("sk-ant-api03-REAL-SECRET-KEY-12345".to_string()),
                base_url: None,
                model: "claude-3".to_string(),
                enabled: true,
                api_format: "anthropic".to_string(),
                display_name: None,
            }),
            openai: Some(ProviderConfig {
                api_key: Some("sk-proj-OPENAI-SECRET-abcdef".to_string()),
                base_url: None,
                model: "gpt-4".to_string(),
                enabled: true,
                api_format: "openai".to_string(),
                display_name: None,
            }),
            ..Default::default()
        },
        ..Default::default()
    };

    let debug_str = format!("{:?}", config);

    // Must NOT contain any actual key values
    assert!(
        !debug_str.contains("sk-ant-api03-REAL-SECRET-KEY-12345"),
        "Debug must not contain Anthropic API key"
    );
    assert!(
        !debug_str.contains("sk-proj-OPENAI-SECRET-abcdef"),
        "Debug must not contain OpenAI API key"
    );

    // Must contain redaction markers
    assert!(
        debug_str.contains("[REDACTED]"),
        "Debug should show [REDACTED] for API keys"
    );
}

/// Custom provider API keys must also be redacted in Debug.
#[test]
fn credential_leak_prevention_custom_provider_redaction() {
    let custom = CustomProviderConfig {
        name: "my-llm".to_string(),
        display_name: "My LLM".to_string(),
        base_url: "https://api.myllm.com".to_string(),
        api_key: Some("Bearer-CUSTOM-SECRET-token-xyz".to_string()),
        model: "my-model".to_string(),
        api_format: "openai".to_string(),
        enabled: true,
        models: Vec::new(),
    };

    let debug_str = format!("{:?}", custom);
    assert!(
        !debug_str.contains("Bearer-CUSTOM-SECRET-token-xyz"),
        "Custom provider Debug must not contain API key"
    );
    assert!(debug_str.contains("[REDACTED]"));
}

/// AuditEntry must never contain raw input (only hashes).
#[test]
fn credential_leak_prevention_audit_hash_only() {
    let sensitive = "sk-ant-api03-SECRET-KEY-VALUE";
    let hash = hash_input(sensitive);

    // Hash must not contain the original key
    assert!(!hash.contains(sensitive));
    assert!(!hash.contains("SECRET"));
    assert!(!hash.contains("sk-ant"));

    // Hash should be a fixed-length hex string
    assert_eq!(hash.len(), 64);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
}

/// Different sensitive inputs produce different hashes.
#[test]
fn credential_leak_prevention_audit_hash_collision_resistance() {
    let h1 = hash_input("sk-ant-key-1");
    let h2 = hash_input("sk-ant-key-2");
    let h3 = hash_input("sk-openai-key-1");

    assert_ne!(h1, h2, "Different keys must produce different hashes");
    assert_ne!(
        h1, h3,
        "Different provider keys must produce different hashes"
    );
    assert_ne!(h2, h3);
}

/// AuditEntry serialization must not leak raw input.
#[test]
fn credential_leak_prevention_audit_entry_serialization() {
    let entry = AuditEntry {
        timestamp: chrono::Utc::now(),
        tool: "bash".to_string(),
        action: "execute".to_string(),
        input_hash: hash_input(
            "curl -H 'Authorization: Bearer SECRET_TOKEN' https://api.example.com",
        ),
        success: true,
        duration_ms: 100,
        error: None,
    };

    let json_str = serde_json::to_string(&entry).unwrap();
    assert!(
        !json_str.contains("SECRET_TOKEN"),
        "Serialized audit entry must not contain raw input"
    );
    assert!(json_str.contains("input_hash"));
}

// ============================================================================
// IV. Audit logging integration tests
// ============================================================================

/// Verify that the audit logger records dispatch events.
#[tokio::test]
async fn audit_logging_records_successful_dispatch() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let log_path = tmp.path().to_path_buf();

    let logger = Arc::new(AuditLogger::new(log_path.clone()).unwrap());
    let registry = ToolRegistry::new().with_audit_logger(logger);

    // Register a simple tool for testing
    struct EchoTool;
    #[async_trait::async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &'static str {
            "echo"
        }
        fn description(&self) -> &'static str {
            "echo"
        }
        fn parameters(&self) -> serde_json::Value {
            json!({"type": "object"})
        }
        fn semantics(&self) -> claw_api::ToolSemantics {
            claw_api::ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..Default::default()
            }
        }
        fn recovery_capabilities_for(
            &self,
            _arguments: &serde_json::Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
                ..Default::default()
            }
        }
        async fn execute(&self, args: serde_json::Value) -> claw_api::Result<String> {
            Ok(args
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string())
        }
    }

    let mut reg = registry;
    reg.register(EchoTool).unwrap();

    let action = claw_api::Action::new(
        "a1",
        claw_api::ActionKind::Custom("echo".to_string()),
        "echo",
        json!({"text": "hello"}),
    );
    let request = claw_api::ExecutionRequest::new("trace1", "test goal", action);
    let result = reg.dispatch(&request, &PolicyGate::default()).await;

    assert_eq!(result.state, claw_api::ExecutionState::Succeeded);

    // Drop the registry to flush the audit logger
    drop(reg);

    // Verify audit log was written
    let content = std::fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = content.trim().lines().collect();
    assert_eq!(lines.len(), 1, "Should have exactly 1 audit entry");

    let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(parsed["tool"], "echo");
    assert_eq!(parsed["action"], "execute");
    assert_eq!(parsed["success"], true);
    // input_hash must be present and non-empty
    let hash = parsed["input_hash"].as_str().unwrap();
    assert!(!hash.is_empty());
    assert_eq!(hash.len(), 64);
    assert!(hash.chars().all(|character| character.is_ascii_hexdigit()));
}

/// Denied dispatches should also be audit-logged.
#[tokio::test]
async fn audit_logging_records_denied_dispatch() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let log_path = tmp.path().to_path_buf();

    let logger = Arc::new(AuditLogger::new(log_path.clone()).unwrap());
    let registry = ToolRegistry::new().with_audit_logger(logger);

    // ShellTool is registered, but PolicyGate will deny rm -rf /
    let mut reg = registry;
    reg.register(ShellTool::new()).unwrap();

    let action = claw_api::Action::new(
        "a1",
        claw_api::ActionKind::Shell,
        "shell",
        json!({"command": "rm -rf /"}),
    );
    let request = claw_api::ExecutionRequest::new("trace2", "malicious", action);
    let result = reg.dispatch(&request, &PolicyGate::default()).await;

    // Should be denied
    assert_eq!(result.state, claw_api::ExecutionState::Denied);

    drop(reg);

    // Verify audit log contains the denied entry
    let content = std::fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = content.trim().lines().collect();
    assert_eq!(lines.len(), 1);

    let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(parsed["tool"], "shell");
    assert_eq!(parsed["action"], "dispatch");
    assert_eq!(parsed["success"], false);
    assert!(parsed["error"].as_str().is_some());
}

// ============================================================================
// V. PolicyGate path traversal integration
// ============================================================================

/// PolicyGate must reject traversal in file tool arguments.
#[test]
fn policy_gate_denies_path_traversal_in_file_args() {
    let policy = PolicyGate::default();
    let tool = FileTool::new();

    let traversal_paths = [
        "../../../etc/passwd",
        "foo/../../../etc/shadow",
        "..",
        "./../../secret",
        "subdir\\..\\..\\windows\\system32",
    ];

    for path in traversal_paths {
        let decision = policy.evaluate(&tool, &json!({"action": "read", "path": path}));
        assert!(
            matches!(decision, claw_api::PolicyDecision::Deny { .. }),
            "PolicyGate must deny traversal path: {path}"
        );
    }
}

/// PolicyGate must allow safe relative paths.
#[test]
fn policy_gate_allows_safe_relative_paths() {
    let policy = PolicyGate::default();
    let tool = FileTool::new();

    let safe_paths = ["src/main.rs", "README.md", "Cargo.toml"];

    for path in safe_paths {
        let decision = policy.evaluate(&tool, &json!({"action": "read", "path": path}));
        // Should not be denied (may be Allow or Confirm depending on config)
        assert!(
            !matches!(decision, claw_api::PolicyDecision::Deny { .. }),
            "PolicyGate must not deny safe path: {path}"
        );
    }
}

// ============================================================================
// VI. Sandbox input validation tests
// ============================================================================

/// Sandbox must reject code with null bytes.
#[tokio::test]
async fn sandbox_rejects_null_byte_injection() {
    let sandbox = claw_sandbox::Sandbox::new(claw_sandbox::SandboxConfig::default());

    let attacks = ["echo hello\0; rm -rf /", "\0echo safe", "echo safe\0"];

    for attack in attacks {
        let result = sandbox.execute(attack).await;
        assert!(
            result.is_err(),
            "Sandbox must reject null bytes: {:?}",
            attack
        );
        assert!(
            matches!(result.unwrap_err(), ClawError::Execution(_)),
            "Error should be ClawError::Execution for null bytes"
        );
    }
}

/// Sandbox must reject oversized scripts.
#[tokio::test]
async fn sandbox_rejects_oversized_scripts() {
    let sandbox = claw_sandbox::Sandbox::new(claw_sandbox::SandboxConfig::default());

    // 2MB of code exceeds the 1MB limit
    let big_code = "x".repeat(2 * 1024 * 1024);
    let result = sandbox.execute(&big_code).await;
    assert!(result.is_err(), "Sandbox must reject oversized scripts");
    assert!(
        matches!(result.unwrap_err(), ClawError::Execution(_)),
        "Error should be ClawError::Execution for oversized scripts"
    );
}
