use claw_api::PolicyDecision;
use claw_config::Config;
use claw_tools::FileTool;
use claw_tools::registry::PolicyGate;
use serde_json::json;

/// `read_only` policy mode must keep file reads available while denying writes.
#[test]
fn policy_gate_read_only_blocks_write() {
    let mut config = Config::default();
    config.security.policy_mode = "read_only".to_string();
    let policy = PolicyGate::from_config(&config);
    let tool = FileTool::new();

    let decision = policy.evaluate(
        &tool,
        &json!({"action": "write", "path": "test.txt", "content": "data"}),
    );

    assert!(matches!(decision, PolicyDecision::Deny { .. }));
}

#[test]
fn policy_gate_read_only_allows_read() {
    let mut config = Config::default();
    config.security.policy_mode = "read_only".to_string();
    let policy = PolicyGate::from_config(&config);
    let tool = FileTool::new();

    let decision = policy.evaluate(&tool, &json!({"action": "read", "path": "src/main.rs"}));

    assert!(matches!(decision, PolicyDecision::Allow));
}

/// `manual_confirm` must force confirmation for any non-read file action,
/// including a Medium-risk write/edit inside allowed_paths.
#[test]
fn policy_gate_manual_confirm_requires_confirmation_for_write() {
    let mut config = Config::default();
    config.security.policy_mode = "manual_confirm".to_string();
    let policy = PolicyGate::from_config(&config);
    let tool = FileTool::new();

    let write = policy.evaluate(
        &tool,
        &json!({"action": "write", "path": "src/main.rs", "content": "data"}),
    );
    assert!(matches!(write, PolicyDecision::Confirm { .. }));

    let edit = policy.evaluate(
        &tool,
        &json!({"action": "edit", "path": "src/main.rs", "old": "a", "new": "b"}),
    );
    assert!(matches!(edit, PolicyDecision::Confirm { .. }));
}

/// `manual_confirm` still allows file reads without confirmation.
#[test]
fn policy_gate_manual_confirm_allows_read() {
    let mut config = Config::default();
    config.security.policy_mode = "manual_confirm".to_string();
    let policy = PolicyGate::from_config(&config);
    let tool = FileTool::new();

    let decision = policy.evaluate(&tool, &json!({"action": "read", "path": "src/main.rs"}));

    assert!(matches!(decision, PolicyDecision::Allow));
}

/// `whitelist_auto` default strategy is unchanged: a Medium-risk write inside
/// allowed_paths stays auto-allowed.
#[test]
fn policy_gate_whitelist_auto_allows_medium_write() {
    let mut config = Config::default();
    config.security.policy_mode = "auto".to_string();
    let policy = PolicyGate::from_config(&config);
    let tool = FileTool::new();

    let decision = policy.evaluate(
        &tool,
        &json!({"action": "write", "path": "src/main.rs", "content": "data"}),
    );

    assert!(matches!(decision, PolicyDecision::Allow));
}
