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
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ToolOutput {
    #[serde(default)]
    pub content: Vec<ToolContent>,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolContent {
    Text {
        text: String,
    },
    Json {
        value: Value,
    },
    Binary {
        mime_type: String,
        #[serde(with = "crate::media::binary_base64")]
        data: Vec<u8>,
    },
    Media {
        reference: crate::media::MediaRef,
    },
}

impl ToolOutput {
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text { text: text.into() }],
            is_error: false,
        }
    }

    /// Keep an error result's content instead of converting it into successful text.
    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::text(text)
        }
    }

    /// Read one explicit JSON block, or the legacy single JSON-text result; ambiguous or error results are unavailable.
    pub fn structured_value(&self) -> crate::Result<std::borrow::Cow<'_, Value>> {
        if self.is_error {
            return Err(crate::ClawError::Tool(
                "error tool output has no successful structured value".into(),
            ));
        }
        let mut values = self.content.iter().filter_map(|content| match content {
            ToolContent::Json { value } => Some(value),
            _ => None,
        });
        if let Some(value) = values.next() {
            if values.next().is_some() {
                return Err(crate::ClawError::Tool(
                    "tool output has ambiguous JSON blocks".into(),
                ));
            }
            return Ok(std::borrow::Cow::Borrowed(value));
        }
        if let [ToolContent::Text { text }] = self.content.as_slice() {
            return serde_json::from_str(text)
                .map(std::borrow::Cow::Owned)
                .map_err(|error| {
                    crate::ClawError::Tool(format!("tool result is not structured: {error}"))
                });
        }
        Err(crate::ClawError::Tool(
            "tool output has no structured value".into(),
        ))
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
                ToolContent::Media { reference } => format!(
                    "[media {}; {} bytes; {}]",
                    reference.mime_type, reference.length, reference.id
                ),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

impl std::fmt::Display for ToolOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text_projection())
    }
}

impl<'de> Deserialize<'de> for ToolOutput {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        #[serde(deny_unknown_fields)]
        enum Wire {
            Legacy(String),
            Structured {
                #[serde(default)]
                content: Vec<ToolContent>,
                #[serde(default)]
                is_error: bool,
            },
        }
        Ok(match Wire::deserialize(deserializer)? {
            Wire::Legacy(text) => Self::text(text),
            Wire::Structured { content, is_error } => Self { content, is_error },
        })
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

/// The scope and lifetime of an executor's original-action records.
///
/// The scope must identify the executor session that supplies the guarantee;
/// it must not be selected by model-controlled arguments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolRecoveryWindow {
    /// Stable executor/session scope for the guarantee.
    pub scope: String,
    /// Minimum duration for which the executor retains the guarantee.
    pub retention_ms: u64,
}

/// What a successful tool return establishes about the underlying work.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolCompletionEvidence {
    /// A return or acknowledgment does not establish that work ended.
    #[default]
    Unknown,
    /// The executor reports that this execution ended.
    ExecutionFinished,
    /// The executor additionally reports that the physical target was observed.
    PhysicalTargetObserved,
}

/// Whether the tool future remains alive until its local work has exited.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolLocalWorkLifetime {
    /// Detached work may remain after the tool future returns.
    #[default]
    Unknown,
    /// Returning from the future proves that its local work has ended.
    FutureOwnsWork,
}

/// Executor guarantees used when a result is lost or a caller stops waiting.
///
/// The default makes no claim about cancellation, lookup, deduplication or
/// completion. An adapter may only declare guarantees it actually enforces.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ToolRecoveryCapabilities {
    /// Whether the invocation future owns its actual local work until exit.
    pub local_work: ToolLocalWorkLifetime,
    /// Whether an in-flight operation can be cancelled with confirmation.
    pub cancel_running: bool,
    /// How long and within what scope the original action can be queried.
    pub query: Option<ToolRecoveryWindow>,
    /// Lookup remains safe while the original execution is still running.
    pub query_independent: bool,
    /// How long and within what scope duplicate action identities are deduplicated.
    pub deduplication: Option<ToolRecoveryWindow>,
    /// Evidence established by a successful return.
    pub completion: ToolCompletionEvidence,
}

/// Result of looking up the original action, not a request to execute it again.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolActionQuery {
    Unknown,
    Pending {
        identity: ToolExecutionContext,
    },
    Finished {
        identity: ToolExecutionContext,
        output: ToolOutput,
    },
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
    /// Durable graph run selected by the trusted runtime, when available.
    pub run_id: Option<String>,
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
            run_id: None,
            snapshot_fingerprint: None,
            action_fingerprint: None,
        }
    }

    /// Bind this invocation to its original durable graph run.
    #[must_use]
    pub fn with_run_id(mut self, run_id: Option<String>) -> Self {
        self.run_id = run_id;
        self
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
    /// Return an immutable invocation view of a host-owned composite executor.
    /// The registry only uses this hook for its trusted builtin skill dispatcher.
    async fn execution_snapshot(
        &self,
        _arguments: &Value,
        _context: &ToolExecutionContext,
    ) -> Result<Option<std::sync::Arc<dyn Tool>>> {
        Ok(None)
    }
    /// Get the tool name
    fn name(&self) -> &str;

    /// Get the tool description
    fn description(&self) -> &str;

    /// Get the tool parameters schema
    fn parameters(&self) -> Value;

    /// Reject invalid arguments before confirmation or the side-effect window.
    ///
    /// This synchronous check must perform no I/O or state mutation. Execution
    /// must still validate its arguments; this check does not grant permission.
    fn validate_arguments(&self, _arguments: &Value) -> Result<()> {
        Ok(())
    }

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

    /// Stable host-selected identity of a shared physical execution resource.
    ///
    /// This value is captured at registration and must not depend on request
    /// arguments. Tools for the same physical resource must return the same ID.
    fn physical_resource(&self) -> Option<&str> {
        None
    }

    /// Recovery guarantees for this invocation. Unknown is the safe default.
    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities::default()
    }

    /// Look up an existing action using its original host-authenticated identity.
    ///
    /// The default makes no inference about whether the action occurred.
    async fn query_action(&self, _identity: &ToolExecutionContext) -> Result<ToolActionQuery> {
        Ok(ToolActionQuery::Unknown)
    }

    /// Whether the tool has a side-effect-free probe that owns its local work.
    fn health_probe_supported(&self) -> bool {
        false
    }

    /// Probe this capability without performing an action.
    async fn probe_health(&self) -> Result<()> {
        Err(crate::ClawError::ResourceLimit(
            "tool health probe unavailable".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_output_reads_legacy_text_and_retains_media_errors_without_a_parallel_string() {
        let legacy: ToolOutput = serde_json::from_str("\"legacy result\"").unwrap();
        assert_eq!(legacy, ToolOutput::text("legacy result"));
        let output = ToolOutput {
            content: vec![
                ToolContent::Json {
                    value: serde_json::json!({"fresh":false}),
                },
                ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2],
                },
            ],
            is_error: true,
        };
        let encoded = serde_json::to_string(&output).unwrap();
        assert!(encoded.contains("\"data\":\"AQI=\""));
        assert_eq!(
            serde_json::from_str::<ToolOutput>(&encoded).unwrap(),
            output
        );
        assert!(output.structured_value().is_err());
        let ambiguous = ToolOutput {
            is_error: false,
            content: vec![
                ToolContent::Json {
                    value: serde_json::json!({"first":true}),
                },
                ToolContent::Json {
                    value: serde_json::json!({"second":true}),
                },
            ],
        };
        assert!(ambiguous.structured_value().is_err());
    }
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
        async fn execute(&self, arguments: Value) -> Result<String> {
            if arguments.is_null() {
                return Err(crate::ClawError::Tool("adapter failure".into()));
            }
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

    #[tokio::test]
    async fn default_tool_adapters_preserve_text_and_errors() {
        let tool = MockTool {
            tool_name: "test",
            tool_desc: "desc",
        };
        let context = ToolExecutionContext::new("trace", "action");
        for output in [
            tool.execute_output(serde_json::json!({})).await.unwrap(),
            tool.execute_output_with_context(serde_json::json!({}), &context)
                .await
                .unwrap(),
        ] {
            assert_eq!(
                output.content,
                vec![ToolContent::Text {
                    text: "executed".into()
                }]
            );
            assert!(!output.is_error);
        }
        for result in [
            tool.execute_output(Value::Null).await,
            tool.execute_output_with_context(Value::Null, &context)
                .await,
        ] {
            assert!(
                matches!(result, Err(crate::ClawError::Tool(message)) if message == "adapter failure")
            );
        }
    }

    #[tokio::test]
    async fn default_context_adapter_preserves_structured_output() {
        struct StructuredOnlyTool(ToolOutput);

        #[async_trait]
        impl Tool for StructuredOnlyTool {
            fn name(&self) -> &str {
                "structured"
            }
            fn description(&self) -> &str {
                "structured output fixture"
            }
            fn parameters(&self) -> Value {
                serde_json::json!({"type": "object"})
            }
            async fn execute(&self, _arguments: Value) -> Result<String> {
                panic!("the context adapter must preserve execute_output")
            }
            async fn execute_output(&self, _arguments: Value) -> Result<ToolOutput> {
                Ok(self.0.clone())
            }
        }

        let output = ToolOutput {
            content: vec![
                ToolContent::Json {
                    value: serde_json::json!({"fresh": false}),
                },
                ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: vec![1, 2],
                },
            ],
            is_error: true,
        };
        let tool = StructuredOnlyTool(output.clone());
        let context = ToolExecutionContext::new("trace", "action");
        assert_eq!(
            tool.execute_output_with_context(serde_json::json!({}), &context)
                .await
                .unwrap(),
            output
        );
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
        assert!(legacy.run_id.is_none());
        assert!(legacy.snapshot_fingerprint.is_none());
        assert!(legacy.action_fingerprint.is_none());
        let trusted = legacy.with_snapshot_fingerprint(Some("snapshot-abc".to_string()));
        assert_eq!(
            trusted.snapshot_fingerprint.as_deref(),
            Some("snapshot-abc")
        );
        let trusted = trusted.with_action_fingerprint("action-hash");
        assert_eq!(trusted.action_fingerprint.as_deref(), Some("action-hash"));
        let trusted = trusted.with_run_id(Some("graph-run".to_string()));
        assert_eq!(trusted.run_id.as_deref(), Some("graph-run"));
    }
}
