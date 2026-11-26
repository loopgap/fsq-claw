//! Execution model shared by the agent runtime and tools.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Type of action requested by the agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ActionKind {
    Shell,
    File,
    Fetch,
    Search,
    Memory,
    Mcp,
    ProviderCall,
    Custom(String),
}

/// A single executable action in an agent plan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
    pub kind: ActionKind,
    pub name: String,
    pub arguments: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl Action {
    /// Create a new action.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        kind: ActionKind,
        name: impl Into<String>,
        arguments: Value,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            name: name.into(),
            arguments,
            summary: None,
        }
    }

    /// Add a human-readable summary.
    #[must_use]
    pub fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }
}

/// A planned sequence of executable actions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionPlan {
    pub id: String,
    pub goal: String,
    pub actions: Vec<Action>,
    pub created_at: DateTime<Utc>,
}

impl ActionPlan {
    /// Create an action plan.
    #[must_use]
    pub fn new(id: impl Into<String>, goal: impl Into<String>, actions: Vec<Action>) -> Self {
        Self {
            id: id.into(),
            goal: goal.into(),
            actions,
            created_at: Utc::now(),
        }
    }
}

/// Execution request submitted to the runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionRequest {
    pub trace_id: String,
    pub goal: String,
    pub action: Action,
    /// Host-authenticated runtime snapshot identity.
    ///
    /// This is intentionally optional so requests created by compatibility
    /// callers keep their existing wire shape and behavior.  Device tools
    /// selected for protocol V2/Guarded execution must reject a request that
    /// does not carry this value; it must never be inferred from arguments or
    /// a trace identifier.
    #[serde(skip)]
    pub snapshot_fingerprint: Option<String>,
}

impl ExecutionRequest {
    /// Create a request for one action.
    #[must_use]
    pub fn new(trace_id: impl Into<String>, goal: impl Into<String>, action: Action) -> Self {
        Self {
            trace_id: trace_id.into(),
            goal: goal.into(),
            action,
            snapshot_fingerprint: None,
        }
    }

    /// Attach the immutable runtime snapshot identity at a host boundary.
    ///
    /// The runtime controller is the trusted source of this value.  This
    /// builder deliberately does not derive or validate it from model input;
    /// downstream safety-sensitive tools perform their own fail-closed
    /// validation before constructing a device command envelope.
    #[must_use]
    pub fn with_snapshot_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.snapshot_fingerprint = Some(fingerprint.into());
        self
    }
}

/// Fixed execution state machine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExecutionState {
    Pending,
    Authorized,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    Denied,
    /// A trusted composite tool paused on an original durable child run.
    Interrupted,
}

/// Original durable control boundary carried through composite execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolInterruption {
    Confirmation {
        trace_id: String,
        run_id: String,
        tool_name: String,
        reason: String,
    },
    Recovery {
        trace_id: String,
        run_id: String,
        action_id: String,
        tool_name: String,
    },
    ContextRecovery {
        trace_id: String,
        run_id: String,
        reason: String,
    },
}

impl ToolInterruption {
    /// Reconstruct the original core error without interpreting display text.
    #[must_use]
    pub fn as_error(&self) -> crate::ClawError {
        match self {
            Self::Confirmation {
                trace_id,
                run_id,
                tool_name,
                reason,
            } => crate::ClawError::ConfirmationRequired {
                trace_id: trace_id.clone(),
                run_id: run_id.clone(),
                tool_name: tool_name.clone(),
                reason: reason.clone(),
            },
            Self::Recovery {
                trace_id,
                run_id,
                action_id,
                tool_name,
            } => crate::ClawError::RecoveryRequired {
                trace_id: trace_id.clone(),
                run_id: run_id.clone(),
                action_id: action_id.clone(),
                tool_name: tool_name.clone(),
            },
            Self::ContextRecovery {
                trace_id,
                run_id,
                reason,
            } => crate::ClawError::ContextRecoveryRequired {
                trace_id: trace_id.clone(),
                run_id: run_id.clone(),
                reason: reason.clone(),
            },
        }
    }
    #[must_use]
    pub fn run_id(&self) -> &str {
        match self {
            Self::Confirmation { run_id, .. }
            | Self::Recovery { run_id, .. }
            | Self::ContextRecovery { run_id, .. } => run_id,
        }
    }
    #[must_use]
    pub fn trace_id(&self) -> &str {
        match self {
            Self::Confirmation { trace_id, .. }
            | Self::Recovery { trace_id, .. }
            | Self::ContextRecovery { trace_id, .. } => trace_id,
        }
    }
    #[must_use]
    /// The original context can be missing without proving a tool identity.
    pub fn tool_name(&self) -> Option<&str> {
        match self {
            Self::Confirmation { tool_name, .. } | Self::Recovery { tool_name, .. } => {
                Some(tool_name)
            }
            Self::ContextRecovery { .. } => None,
        }
    }
}

/// One execution failure with its human-readable projection and original control identity.
#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct ExecutionFailure {
    /// Human-readable projection retained for existing diagnostics.
    pub message: String,
    /// Original child identity when the failure is a durable control boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interruption: Option<Box<ToolInterruption>>,
}

impl ExecutionFailure {
    #[must_use]
    pub fn from_error(error: &crate::ClawError) -> Self {
        let interruption = match error {
            crate::ClawError::ConfirmationRequired {
                trace_id,
                run_id,
                tool_name,
                reason,
            } => Some(ToolInterruption::Confirmation {
                trace_id: trace_id.clone(),
                run_id: run_id.clone(),
                tool_name: tool_name.clone(),
                reason: reason.clone(),
            }),
            crate::ClawError::RecoveryRequired {
                trace_id,
                run_id,
                action_id,
                tool_name,
            } => Some(ToolInterruption::Recovery {
                trace_id: trace_id.clone(),
                run_id: run_id.clone(),
                action_id: action_id.clone(),
                tool_name: tool_name.clone(),
            }),
            crate::ClawError::ContextRecoveryRequired {
                trace_id,
                run_id,
                reason,
            } => Some(ToolInterruption::ContextRecovery {
                trace_id: trace_id.clone(),
                run_id: run_id.clone(),
                reason: reason.clone(),
            }),
            _ => None,
        };
        Self {
            message: error.to_string(),
            interruption: interruption.map(Box::new),
        }
    }
}

impl From<String> for ExecutionFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            interruption: None,
        }
    }
}
impl From<&str> for ExecutionFailure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}
impl std::ops::Deref for ExecutionFailure {
    type Target = str;
    fn deref(&self) -> &str {
        &self.message
    }
}
impl std::fmt::Display for ExecutionFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}
impl<'de> Deserialize<'de> for ExecutionFailure {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Legacy(String),
            Structured {
                message: String,
                #[serde(default)]
                interruption: Option<Box<ToolInterruption>>,
            },
        }
        Ok(match Wire::deserialize(deserializer)? {
            Wire::Legacy(message) => message.into(),
            Wire::Structured {
                message,
                interruption,
            } => Self {
                message,
                interruption,
            },
        })
    }
}

/// Tool risk classification.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum ToolRisk {
    #[default]
    Low,
    Medium,
    High,
    Critical,
}

/// Policy decision before dispatch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Confirm { reason: String },
    Deny { reason: String },
}

impl PolicyDecision {
    /// Returns true when the action may run without extra confirmation.
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Runtime limits applied to a tool execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolLimits {
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub max_concurrency: usize,
}

impl Default for ToolLimits {
    fn default() -> Self {
        Self {
            timeout_ms: 30_000,
            max_output_bytes: 1024 * 1024,
            max_concurrency: 4,
        }
    }
}

/// Metrics captured for one tool execution.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolMetrics {
    pub duration_ms: u64,
    pub output_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// Structured result for a dispatched action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub trace_id: String,
    pub action_id: String,
    pub tool_name: String,
    pub state: ExecutionState,
    pub decision: PolicyDecision,
    pub output: crate::ToolOutput,
    pub output_summary: String,
    pub raw_output_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ExecutionFailure>,
    pub metrics: ToolMetrics,
    pub next_steps: Vec<String>,
}

impl ExecutionResult {
    /// Build a denied result without executing the tool.
    #[must_use]
    pub fn denied(
        trace_id: impl Into<String>,
        action_id: impl Into<String>,
        tool_name: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let reason = reason.into();
        Self {
            trace_id: trace_id.into(),
            action_id: action_id.into(),
            tool_name: tool_name.into(),
            state: ExecutionState::Denied,
            decision: PolicyDecision::Deny {
                reason: reason.clone(),
            },
            output: crate::ToolOutput::default(),
            output_summary: reason.clone(),
            raw_output_truncated: false,
            error: Some(reason.into()),
            metrics: ToolMetrics::default(),
            next_steps: Vec::new(),
        }
    }
}

/// One step stored in a run session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionStep {
    pub action: Action,
    pub state: ExecutionState,
    pub decision: PolicyDecision,
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<ExecutionResult>,
}

/// Event emitted during execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ExecutionEvent {
    Planned {
        trace_id: String,
        goal: String,
        at: DateTime<Utc>,
    },
    Authorized {
        trace_id: String,
        action_id: String,
        decision: PolicyDecision,
        at: DateTime<Utc>,
    },
    ConfirmationRequested {
        trace_id: String,
        action_id: String,
        tool_name: String,
        reason: String,
        at: DateTime<Utc>,
    },
    ConfirmationApproved {
        trace_id: String,
        action_id: String,
        tool_name: String,
        at: DateTime<Utc>,
    },
    ConfirmationRejected {
        trace_id: String,
        action_id: String,
        tool_name: String,
        reason: String,
        at: DateTime<Utc>,
    },
    Started {
        trace_id: String,
        action_id: String,
        tool_name: String,
        at: DateTime<Utc>,
    },
    Completed {
        trace_id: String,
        action_id: String,
        result: ExecutionResult,
        at: DateTime<Utc>,
    },
    Failed {
        trace_id: String,
        action_id: String,
        error: String,
        at: DateTime<Utc>,
    },
}

/// Incremental event emitted during step-by-step agent processing.
///
/// Consumers can observe these events to build streaming UIs, log progress,
/// or implement early-cancellation logic. Each variant carries a `trace_id`
/// that ties it to a specific agent run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StepEvent {
    /// Agent began processing a user message.
    Started {
        trace_id: String,
        message: String,
        at: DateTime<Utc>,
    },
    /// The LLM is generating a text delta (for streaming display).
    TextDelta {
        trace_id: String,
        content: String,
        at: DateTime<Utc>,
    },
    /// Agent is about to execute a tool call.
    ToolCallPending {
        trace_id: String,
        tool_name: String,
        call_id: String,
        arguments: Value,
        at: DateTime<Utc>,
    },
    /// A tool call completed successfully.
    ToolCallCompleted {
        trace_id: String,
        tool_name: String,
        call_id: String,
        output_summary: String,
        duration_ms: u64,
        at: DateTime<Utc>,
    },
    /// A tool call failed or timed out.
    ToolCallFailed {
        trace_id: String,
        tool_name: String,
        call_id: String,
        error: String,
        at: DateTime<Utc>,
    },
    /// Agent finished processing — the final assistant response.
    Completed {
        trace_id: String,
        response: String,
        iteration: u32,
        at: DateTime<Utc>,
    },
    /// Agent hit the maximum iteration limit.
    MaxIterationsReached {
        trace_id: String,
        max_iterations: u32,
        at: DateTime<Utc>,
    },
    /// An error occurred during processing.
    Error {
        trace_id: String,
        error: String,
        at: DateTime<Utc>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_new_populates_fields() {
        let action = Action::new("a1", ActionKind::Shell, "shell", serde_json::json!({}));
        assert_eq!(action.id, "a1");
        assert_eq!(action.kind, ActionKind::Shell);
        assert_eq!(action.name, "shell");
    }

    #[test]
    fn execution_request_snapshot_identity_is_process_local_and_not_deserialized() {
        let action = Action::new(
            "a1",
            ActionKind::Custom("robot_control".into()),
            "robot_control",
            serde_json::json!({"action": "status"}),
        );
        let legacy = ExecutionRequest::new("trace", "status", action.clone());
        let encoded = serde_json::to_string(&legacy).unwrap();
        assert!(!encoded.contains("snapshot_fingerprint"));
        let decoded: ExecutionRequest = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.snapshot_fingerprint.is_none());

        let trusted = legacy.with_snapshot_fingerprint("snapshot-abc");
        let encoded = serde_json::to_string(&trusted).unwrap();
        assert!(!encoded.contains("snapshot_fingerprint"));
        let decoded: ExecutionRequest = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.snapshot_fingerprint.is_none());

        let mut forged: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        forged["snapshot_fingerprint"] = serde_json::json!("forged");
        let decoded: ExecutionRequest = serde_json::from_value(forged).unwrap();
        assert!(decoded.snapshot_fingerprint.is_none());
    }

    #[test]
    fn denied_result_is_structured() {
        let result = ExecutionResult::denied("t1", "a1", "shell", "blocked");
        assert_eq!(result.state, ExecutionState::Denied);
        assert_eq!(result.error.as_deref(), Some("blocked"));
        assert!(matches!(result.decision, PolicyDecision::Deny { .. }));
    }

    #[test]
    fn execution_failure_preserves_original_control_and_reads_legacy_text() {
        for error in [
            crate::ClawError::ConfirmationRequired {
                trace_id: "trace".into(),
                run_id: "child".into(),
                tool_name: "move".into(),
                reason: "operator decision".into(),
            },
            crate::ClawError::RecoveryRequired {
                trace_id: "trace".into(),
                run_id: "child".into(),
                action_id: "original-action".into(),
                tool_name: "move".into(),
            },
            crate::ClawError::ContextRecoveryRequired {
                trace_id: "trace".into(),
                run_id: "child".into(),
                reason: "original context unavailable".into(),
            },
        ] {
            let failure = ExecutionFailure::from_error(&error);
            let encoded = serde_json::to_string(&failure).unwrap();
            let decoded: ExecutionFailure = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, failure);
            let interruption = decoded.interruption.unwrap();
            assert_eq!(interruption.run_id(), "child");
            assert_eq!(interruption.as_error().to_string(), error.to_string());
        }
        let legacy: ExecutionFailure = serde_json::from_str("\"legacy failure\"").unwrap();
        assert_eq!(legacy.message, "legacy failure");
        assert!(legacy.interruption.is_none());
        assert!(
            serde_json::from_str::<ExecutionFailure>(
                r#"{"message":"failure","interruption":{"kind":"unknown"}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn step_event_started_serializes() {
        let event = StepEvent::Started {
            trace_id: "t1".to_string(),
            message: "hello".to_string(),
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Started"));
        assert!(json.contains("hello"));
    }

    #[test]
    fn step_event_tool_call_completed_serializes() {
        let event = StepEvent::ToolCallCompleted {
            trace_id: "t1".to_string(),
            tool_name: "grep".to_string(),
            call_id: "c1".to_string(),
            output_summary: "found 5 matches".to_string(),
            duration_ms: 42,
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("ToolCallCompleted"));
        assert!(json.contains("grep"));
        assert!(json.contains("42"));
    }

    #[test]
    fn step_event_completed_carries_response() {
        let event = StepEvent::Completed {
            trace_id: "t1".to_string(),
            response: "Here is your answer".to_string(),
            iteration: 2,
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Completed"));
        assert!(json.contains("Here is your answer"));
        assert!(json.contains("\"iteration\":2"));
    }

    #[test]
    fn step_event_error_serializes() {
        let event = StepEvent::Error {
            trace_id: "t1".to_string(),
            error: "connection timeout".to_string(),
            at: Utc::now(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Error"));
        assert!(json.contains("connection timeout"));
    }

    #[test]
    fn step_event_all_variants_clone() {
        let at = Utc::now();
        let events = vec![
            StepEvent::Started {
                trace_id: "t".into(),
                message: "m".into(),
                at,
            },
            StepEvent::TextDelta {
                trace_id: "t".into(),
                content: "c".into(),
                at,
            },
            StepEvent::ToolCallPending {
                trace_id: "t".into(),
                tool_name: "g".into(),
                call_id: "c".into(),
                arguments: serde_json::json!({}),
                at,
            },
            StepEvent::ToolCallCompleted {
                trace_id: "t".into(),
                tool_name: "g".into(),
                call_id: "c".into(),
                output_summary: "s".into(),
                duration_ms: 10,
                at,
            },
            StepEvent::ToolCallFailed {
                trace_id: "t".into(),
                tool_name: "g".into(),
                call_id: "c".into(),
                error: "e".into(),
                at,
            },
            StepEvent::Completed {
                trace_id: "t".into(),
                response: "r".into(),
                iteration: 1,
                at,
            },
            StepEvent::MaxIterationsReached {
                trace_id: "t".into(),
                max_iterations: 10,
                at,
            },
            StepEvent::Error {
                trace_id: "t".into(),
                error: "e".into(),
                at,
            },
        ];
        // All variants should clone and serialize without panicking
        for event in &events {
            let _cloned = event.clone();
            let _json = serde_json::to_string(event).unwrap();
        }
        assert_eq!(events.len(), 8);
    }
}
