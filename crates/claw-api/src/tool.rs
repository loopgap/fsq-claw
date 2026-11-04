//! Tool trait for agent tools

use crate::error::Result;
use crate::execution::{ActionKind, ToolLimits, ToolRisk};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bounded, structured result returned by a tool adapter.
///
/// Existing tools can continue implementing [`Tool::execute`] while callers use
/// [`Tool::execute_output`] to preserve JSON and media metadata from remote
/// adapters such as MCP.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolOutput {
    #[serde(default)]
    pub content: Vec<ToolContent>,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolContent {
    Text { text: String },
    Json { value: Value },
    Binary { mime_type: String, data: Vec<u8> },
}

impl ToolOutput {
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text { text: text.into() }],
            is_error: false,
        }
    }

    /// Deterministic, text-only representation used for LLM context.
    #[must_use]
    pub fn text_projection(&self) -> String {
        self.content
            .iter()
            .map(|content| match content {
                ToolContent::Text { text } => text.clone(),
                ToolContent::Json { value } => value.to_string(),
                ToolContent::Binary { mime_type, data } => {
                    format!("[binary {mime_type}; {} bytes]", data.len())
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Execution properties used by recovery and confirmation logic.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolSemantics {
    pub read_only: bool,
    pub idempotent: bool,
    pub destructive: bool,
    pub external_side_effect: bool,
    /// A state-changing command whose sole purpose is reducing physical risk.
    #[serde(default)]
    pub safety_action: bool,
}

impl Default for ToolSemantics {
    fn default() -> Self {
        Self {
            read_only: false,
            idempotent: false,
            destructive: false,
            external_side_effect: true,
            safety_action: false,
        }
    }
}

/// Policy hint that tools return to tell `PolicyGate` which
/// evaluation path to use. Removes hardcoded tool-name matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolPolicyHint {
    /// Default: risk-based decision only.
    Default,
    /// Tool executes shell commands — apply command allowlist/blocklist.
    Command,
    /// Tool operates on file paths — apply path allowlist/blocklist.
    File,
    /// Tool makes network requests — apply domain/method policy.
    Fetch,
    /// Tool searches within a path — apply path blocklist only.
    SearchPath,
    /// Tool writes to a device or hardware interface — apply device policy.
    /// On embedded targets, device writes are default-deny unless explicitly
    /// authorized via the device bridge policy.
    Device,
}

/// Trusted host identity attached to one tool dispatch.
///
/// Tools must not infer ownership from model-controlled arguments. Hardware
/// leases and other tenant-sensitive operations can instead key on this
/// context, which is derived from the execution request envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolExecutionContext {
    pub trace_id: String,
    pub action_id: String,
    /// Immutable runtime snapshot identity supplied by the host runtime.
    ///
    /// This is not serialized into plugin wire requests by the compatibility
    /// adapter.  Device tools may use it to bind a physical command to the
    /// exact lease that was authorized; absence must remain fail-closed for
    /// V2/Guarded execution.
    pub snapshot_fingerprint: Option<String>,
    /// Deterministic hash of the frozen action identity and arguments,
    /// calculated by the host registry before invoking the tool.
    pub action_fingerprint: Option<String>,
}

impl ToolExecutionContext {
    #[must_use]
    pub fn new(trace_id: impl Into<String>, action_id: impl Into<String>) -> Self {
        Self {
            trace_id: trace_id.into(),
            action_id: action_id.into(),
            snapshot_fingerprint: None,
            action_fingerprint: None,
        }
    }

    /// Attach the host-authenticated runtime snapshot identity.
    #[must_use]
    pub fn with_snapshot_fingerprint(mut self, fingerprint: Option<String>) -> Self {
        self.snapshot_fingerprint = fingerprint;
        self
    }

    /// Attach the host-computed identity of the exact action being dispatched.
    #[must_use]
    pub fn with_action_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.action_fingerprint = Some(fingerprint.into());
        self
    }
}

/// Trait for agent tools
#[async_trait]
pub trait Tool: Send + Sync {
    /// Get the tool name
    fn name(&self) -> &str;

    /// Get the tool description
    fn description(&self) -> &str;

    /// Get the tool parameters schema
    fn parameters(&self) -> Value;

    /// Execute the tool with given arguments
    async fn execute(&self, arguments: Value) -> Result<String>;

    /// Execute and return structured output.
    ///
    /// String-based tools inherit this compatibility adapter; protocol-native
    /// tools may override it to retain structured content.
    async fn execute_output(&self, arguments: Value) -> Result<ToolOutput> {
        self.execute(arguments).await.map(ToolOutput::text)
    }

    /// Execute with host-authenticated request identity.
    ///
    /// The compatibility default preserves existing structured tool output.
    async fn execute_output_with_context(
        &self,
        arguments: Value,
        _context: &ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.execute_output(arguments).await
    }

    /// Check if the tool requires confirmation
    fn requires_confirmation(&self) -> bool {
        false
    }

    /// Classify execution risk for the proposed arguments.
    fn classify(&self, _arguments: &Value) -> ToolRisk {
        if self.requires_confirmation() {
            ToolRisk::Medium
        } else {
            ToolRisk::Low
        }
    }

    /// Runtime limits for this tool.
    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    /// Get the tool category
    fn category(&self) -> &str {
        "general"
    }

    /// Declare which policy evaluation path this tool needs.
    /// `PolicyGate` uses this instead of matching on tool names.
    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Default
    }

    /// Declare the action kind for execution event tracking.
    /// The execution kernel uses this to classify tool calls in `ActionPlan`s
    /// and `ExecutionEvent`s without hardcoded name matching.
    ///
    /// Default returns `ActionKind::Custom(self.name())`.
    fn action_kind(&self) -> ActionKind {
        ActionKind::Custom(self.name().to_string())
    }

    /// Declare capabilities required for this tool to operate.
    ///
    /// The `PolicyGate` can check these against the active profile's
    /// capability set to deny tools that need capabilities the profile
    /// does not grant (e.g. "shell", "network", "device-write").
    ///
    /// Default: empty — no special capabilities required.
    fn required_capabilities(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Capabilities required for a concrete invocation.
    ///
    /// Argument-sensitive tools should override this instead of granting a
    /// broad write capability to their read-only operations.
    fn required_capabilities_for(&self, _arguments: &Value) -> Vec<&'static str> {
        self.required_capabilities()
    }

    /// Owned capability names for extensions whose requirements are loaded
    /// from a manifest at runtime. Builtins inherit the static declaration.
    fn required_capability_names(&self) -> Vec<String> {
        self.required_capabilities()
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Argument-sensitive owned capability names used by dynamic adapters.
    fn required_capability_names_for(&self, arguments: &Value) -> Vec<String> {
        self.required_capabilities_for(arguments)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Declare whether retrying this tool is safe after an interrupted run.
    fn semantics(&self) -> ToolSemantics {
        ToolSemantics::default()
    }

    /// Recovery semantics for a concrete invocation.
    fn semantics_for(&self, _arguments: &Value) -> ToolSemantics {
        self.semantics()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;
    use async_trait::async_trait;

    struct MockTool {
        tool_name: &'static str,
        tool_desc: &'static str,
    }

    #[async_trait]
    impl Tool for MockTool {
        fn name(&self) -> &'static str {
            self.tool_name
        }
        fn description(&self) -> &'static str {
            self.tool_desc
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: Value) -> Result<String> {
            Ok("executed".into())
        }
    }

    #[test]
    fn test_default_requires_confirmation() {
        let tool = MockTool {
            tool_name: "test",
            tool_desc: "desc",
        };
        assert!(!tool.requires_confirmation());
    }

    #[test]
    fn test_default_category() {
        let tool = MockTool {
            tool_name: "test",
            tool_desc: "desc",
        };
        assert_eq!(tool.category(), "general");
    }

    #[test]
    fn test_tool_name_and_description() {
        let tool = MockTool {
            tool_name: "bash",
            tool_desc: "run shell commands",
        };
        assert_eq!(tool.name(), "bash");
        assert_eq!(tool.description(), "run shell commands");
    }

    #[tokio::test]
    async fn test_tool_execute() {
        let tool = MockTool {
            tool_name: "test",
            tool_desc: "desc",
        };
        let result = tool.execute(serde_json::json!({})).await.unwrap();
        assert_eq!(result, "executed");
    }

    #[test]
    fn test_tool_parameters_returns_json() {
        let tool = MockTool {
            tool_name: "test",
            tool_desc: "desc",
        };
        let params = tool.parameters();
        assert!(params.is_object());
    }

    #[test]
    fn test_default_policy_hint() {
        let tool = MockTool {
            tool_name: "test",
            tool_desc: "desc",
        };
        assert_eq!(tool.policy_hint(), ToolPolicyHint::Default);
    }

    #[test]
    fn test_policy_hint_variants() {
        // Verify all variants are distinct
        assert_ne!(ToolPolicyHint::Default, ToolPolicyHint::Command);
        assert_ne!(ToolPolicyHint::File, ToolPolicyHint::Fetch);
        assert_ne!(ToolPolicyHint::SearchPath, ToolPolicyHint::Command);
    }

    #[test]
    fn test_default_action_kind() {
        let tool = MockTool {
            tool_name: "my-tool",
            tool_desc: "desc",
        };
        // Default action_kind returns Custom(name)
        match tool.action_kind() {
            crate::execution::ActionKind::Custom(name) => assert_eq!(name, "my-tool"),
            _ => panic!("Expected Custom action kind"),
        }
    }

    #[test]
    fn tool_execution_context_keeps_legacy_constructor_compatible() {
        let legacy = ToolExecutionContext::new("trace", "action");
        assert!(legacy.snapshot_fingerprint.is_none());
        assert!(legacy.action_fingerprint.is_none());
        let trusted = legacy.with_snapshot_fingerprint(Some("snapshot-abc".to_string()));
        assert_eq!(
            trusted.snapshot_fingerprint.as_deref(),
            Some("snapshot-abc")
        );
        let trusted = trusted.with_action_fingerprint("action-hash");
        assert_eq!(trusted.action_fingerprint.as_deref(), Some("action-hash"));
    }
}
