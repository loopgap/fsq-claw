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
