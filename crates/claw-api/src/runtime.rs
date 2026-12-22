//! Presentation-neutral request and runtime event contracts.

use crate::error::{ClawError, Result};
use crate::types::{ContentPart, MAX_MULTIMODAL_INPUT_BYTES, MAX_MULTIMODAL_PARTS, Message};
use serde::{Deserialize, Serialize};

/// State of a read-side projection exposed to presentation layers.
///
/// `Unavailable` is intentionally distinct from `Empty`: the former means
/// the runtime does not expose the capability, while the latter is a valid
/// projection with no records.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionState {
    Loading,
    Ready,
    Empty,
    Error,
    Unavailable,
}

/// Common envelope for runtime-owned read projections.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Projection<T> {
    pub state: ProjectionState,
    pub data: Option<T>,
    pub error: Option<RuntimeErrorInfo>,
    pub refreshed_at: Option<String>,
}

impl<T> Projection<T> {
    #[must_use]
    pub fn ready(data: T) -> Self {
        Self {
            state: ProjectionState::Ready,
            data: Some(data),
            error: None,
            refreshed_at: Some(chrono::Utc::now().to_rfc3339()),
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self {
            state: ProjectionState::Empty,
            data: None,
            error: None,
            refreshed_at: Some(chrono::Utc::now().to_rfc3339()),
        }
    }

    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            state: ProjectionState::Unavailable,
            data: None,
            error: None,
            refreshed_at: None,
        }
    }

    /// Represent a failed durable read without conflating it with an empty
    /// successful projection.
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            state: ProjectionState::Error,
            data: None,
            error: Some(RuntimeErrorInfo {
                code: "projection".to_string(),
                message: message.into(),
                retryable: true,
                recovery_required: false,
                audit_reference: None,
            }),
            refreshed_at: None,
        }
    }
}

/// Stable identity supplied by a presentation layer for one user request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandRequest {
    pub thread_id: String,
    pub request_id: String,
    pub user_message: String,
    pub snapshot_fingerprint: String,
    /// Optional request-level override for the thread's default agent.
    /// The effective value is persisted by the runtime before execution.
    pub agent_id: Option<String>,
    /// Request-scoped multimodal parts. These are persisted with the request
    /// and checkpoint, while the historical conversation schema remains text.
    #[serde(default)]
    pub input_parts: Vec<ContentPart>,
    /// Explicit fixed skills bypass model interpretation while retaining the original request lifecycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_invocations: Option<Vec<crate::SkillInvocation>>,
}

impl CommandRequest {
    /// Validate the identity fields before a request can reach a provider.
    pub fn validate(&self) -> Result<()> {
        if self.thread_id.trim().is_empty() {
            return Err(ClawError::Config("thread_id must not be empty".to_string()));
        }
        if self.request_id.trim().is_empty() {
            return Err(ClawError::Config(
                "request_id must not be empty".to_string(),
            ));
        }
        if self.skill_invocations.is_none()
            && self.user_message.trim().is_empty()
            && !self.input_parts.iter().any(|part| {
                matches!(part, ContentPart::Text { text } if !text.trim().is_empty())
                    || matches!(part, ContentPart::FileText { text, .. } if !text.trim().is_empty())
                    || matches!(
                        part,
                        ContentPart::ImageUrl { .. } | ContentPart::ImageBase64 { .. }
                    )
            })
        {
            return Err(ClawError::Config(
                "user message or multimodal input must not be empty".to_string(),
            ));
        }
        if self.snapshot_fingerprint.trim().is_empty() {
            return Err(ClawError::Config(
                "snapshot_fingerprint must not be empty".to_string(),
            ));
        }
        if self
            .agent_id
            .as_deref()
            .is_some_and(|agent_id| agent_id.trim().is_empty())
        {
            return Err(ClawError::Config(
                "agent_id must be non-empty when supplied".to_string(),
            ));
        }
        if self.input_parts.len() > MAX_MULTIMODAL_PARTS {
            return Err(ClawError::Config(format!(
                "multimodal input contains too many parts (maximum {MAX_MULTIMODAL_PARTS})"
            )));
        }
        let mut input_bytes = self.user_message.len();
        if let Some(invocations) = &self.skill_invocations {
            crate::skill::validate_invocations(invocations)?;
            input_bytes = input_bytes.saturating_add(crate::budget::serialized_json_size(
                invocations,
                256 * 1024,
            )?);
        }
        for part in &self.input_parts {
            part.validate().map_err(ClawError::Config)?;
            input_bytes = input_bytes.saturating_add(match part {
                ContentPart::Text { text } => text.len(),
                ContentPart::FileText {
                    name,
                    media_type,
                    text,
                } => name
                    .len()
                    .saturating_add(media_type.len())
                    .saturating_add(text.len()),
                ContentPart::ImageUrl { url, .. } => url.len(),
                ContentPart::ImageBase64 {
                    media_type, data, ..
                } => media_type.len().saturating_add(data.len()),
                ContentPart::ImageRef { .. } => {
                    return Err(ClawError::PermissionDenied(
                        "client-supplied media references are not accepted".into(),
                    ));
                }
            });
        }
        if input_bytes > MAX_MULTIMODAL_INPUT_BYTES {
            return Err(ClawError::Config(format!(
                "multimodal input exceeds {MAX_MULTIMODAL_INPUT_BYTES} bytes"
            )));
        }
        Ok(())
    }
}

/// Durable lifecycle state shared by every presentation adapter.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunLifecycleState {
    Accepted,
    Running,
    WaitingConfirmation,
    RecoveryRequired,
    Cancelling,
    Cancelled,
    CompletedPendingAck,
    Completed,
    Failed,
}

impl RunLifecycleState {
    /// True only when a consumer must stop consuming events for this run.
    ///
    /// `Cancelling` is progress, not an outcome: `cancel_control` emits
    /// `kind = Cancelled` with `state = Cancelling` first
    /// (`facade.rs`, `cancel_control`), and the real `state = Cancelled` only
    /// lands after the in-flight agent task returns.
    ///
    /// `RecoveryRequired` is deliberately **not** terminal. It is an
    /// operator-paused state, not an outcome: `RuntimeFacade::cancel` accepts
    /// it, and cancelling is the only way to dismiss an uncertain run, so it
    /// must stay visible in `RuntimeLifecycleSnapshot::active_runs`.
    /// `RuntimeFacade::resume` does **not** accept it — resuming requires
    /// `WaitingConfirmation` — so an uncertain run is resolved by acting on its
    /// durable recovery action, not by resuming the run itself. Treating
    /// `RecoveryRequired` as terminal would hide it from every active-run
    /// projection and leave no durable record an operator could act on.
    ///
    /// `CompletedPendingAck` is terminal for capacity and worker purposes even
    /// though the ACK receipt is still pending.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::CompletedPendingAck | Self::Completed | Self::Failed
        )
    }

    /// Whether an operator action is required before the run can progress.
    #[must_use]
    pub const fn requires_operator(self) -> bool {
        matches!(self, Self::WaitingConfirmation | Self::RecoveryRequired)
    }
}

/// Assurance mode for robot actions.
///
/// Only `Guarded` is retained: it requires the device to prove the protocol,
/// acknowledgement, telemetry and stop capabilities required by the
/// deterministic runtime guard.  A configuration explicitly selecting the
/// removed legacy mode is rejected at deserialization (fail-closed); it is
/// never silently mapped to `Guarded`.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RobotAssuranceMode {
    #[default]
    Guarded,
}

impl RobotAssuranceMode {
    /// Whether this mode requires the guarded device contract.
    #[must_use]
    pub const fn requires_guarded_capabilities(self) -> bool {
        matches!(self, Self::Guarded)
    }
}

impl<'de> Deserialize<'de> for RobotAssuranceMode {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.as_str() {
            "guarded" => Ok(Self::Guarded),
            "legacy" => Err(serde::de::Error::custom(
                "robot.assurance_mode: legacy assurance mode is no longer supported; only guarded is accepted",
            )),
            other => Err(serde::de::Error::custom(format!(
                "robot.assurance_mode: unknown variant `{other}`, expected `guarded`"
            ))),
        }
    }
}

/// Requested robot transport protocol.
///
/// `Auto` keeps the compatibility behaviour: the runtime may use the legacy
/// protocol when no guarded contract was requested.  Guarded operation still
/// requires an explicitly negotiated V2-capable device.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RobotProtocolMode {
    #[default]
    Auto,
    V1,
    V2,
}

/// Coarse operating state exposed to presentation adapters and diagnostics.
///
/// This is a projection, not a replacement for a device-side safety state or
/// an electrical emergency-stop circuit.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RobotOperatingState {
    #[default]
    Disconnected,
    SafeStopped,
    Ready,
    Armed,
    Executing,
    ProtectiveStopped,
    EmergencyStopped,
    RecoveryRequired,
}

impl RobotOperatingState {
    /// Whether an operator must inspect or reset the device before progress.
    #[must_use]
    pub const fn requires_operator(self) -> bool {
        matches!(
            self,
            Self::ProtectiveStopped | Self::EmergencyStopped | Self::RecoveryRequired
        )
    }

    /// Whether this projected state permits a motion command.
    #[cfg(test)]
    // 生产代码未调用（仅同文件 RobotDiagnostics::allows_motion 测试实现与测试使用）
    #[must_use]
    pub const fn allows_motion(self) -> bool {
        matches!(self, Self::Armed)
    }
}

/// Device telemetry fields needed to make a guarded action contract
/// meaningful.  A field is safe to rely on only after the device advertises it
/// during the current protocol session.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotTelemetryCapabilities {
    #[serde(default)]
    pub actual_velocity: bool,
    #[serde(default)]
    pub device_timestamp: bool,
    #[serde(default)]
    pub clearance: bool,
}

/// Device capabilities needed to make a guarded action contract meaningful.
///
/// The projection is deliberately conservative: a capability is false until
/// the connected device explicitly proves it.  Identity fields are bounded by
/// the transport adapter and contain no prompt, response or raw telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotCapabilities {
    #[serde(default)]
    pub protocol_version: u8,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub firmware_version: Option<String>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub supports_ack: bool,
    #[serde(default)]
    pub supports_deduplication: bool,
    #[serde(default)]
    pub supports_sequence_rejection: bool,
    #[serde(default)]
    pub supports_deadline: bool,
    #[serde(default)]
    pub supports_protective_stop_ack: bool,
    #[serde(default)]
    pub telemetry: RobotTelemetryCapabilities,
    /// True only when an independent safety-rated emergency-stop circuit is
    /// declared by the device.  This is not supplied by the host runtime.
    #[serde(default)]
    pub safety_rated_emergency_stop: bool,
}

impl RobotCapabilities {
    /// Capabilities currently provided by the legacy TCP adapter.
    #[must_use]
    pub fn legacy() -> Self {
        Self {
            protocol_version: 1,
            ..Self::default()
        }
    }

    /// Whether the capability set is sufficient for guarded host execution.
    #[must_use]
    pub const fn supports_guarded(&self) -> bool {
        self.protocol_version >= 2
            && self.supports_ack
            && self.supports_deduplication
            && self.supports_sequence_rejection
            && self.supports_deadline
            && self.supports_protective_stop_ack
            && self.telemetry.actual_velocity
            && self.telemetry.device_timestamp
            && self.telemetry.clearance
    }

    /// Whether the requested wire protocol is supported by this device.
    #[must_use]
    pub const fn supports_protocol(&self, mode: RobotProtocolMode) -> bool {
        match mode {
            RobotProtocolMode::Auto => self.protocol_version >= 1,
            RobotProtocolMode::V1 => self.protocol_version >= 1,
            RobotProtocolMode::V2 => self.protocol_version >= 2,
        }
    }
}

/// Stages returned by a V2 device acknowledgement.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RobotAckStage {
    Received,
    Accepted,
    Applied,
    SafeState,
    Rejected,
}

/// Bounded, presentation-neutral robot diagnostics.
///
/// No raw telemetry or command payload is retained here.  Device identity
/// fields remain optional until a transport capability handshake supplies
/// them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RobotDiagnostics {
    pub assurance_mode: RobotAssuranceMode,
    pub protocol_mode: RobotProtocolMode,
    pub operating_state: RobotOperatingState,
    pub connected: bool,
    pub telemetry_fresh: bool,
    pub lease_active: bool,
    pub telemetry_sequence: Option<u64>,
    pub capabilities: RobotCapabilities,
    pub capabilities_ready: bool,
    pub last_command_sequence: Option<u64>,
    pub command_attempts: u64,
    pub duplicate_commands_rejected: u64,
    pub protocol_rejections: u64,
    pub last_ack_stage: Option<RobotAckStage>,
    pub device_id: Option<String>,
    pub firmware_version: Option<String>,
    pub device_session_id: Option<String>,
    pub last_protective_stop_reason: Option<String>,
}

impl RobotDiagnostics {
    /// Whether the complete projected Guarded contract currently permits a
    /// motion request. This is diagnostic only; the device controller repeats
    /// the checks immediately before the network write.
    #[cfg(test)] // 生产代码未调用（Guarded 契约设备端仍独立复检），仅本文件测试使用
    #[must_use]
    pub fn allows_motion(&self) -> bool {
        self.assurance_mode == RobotAssuranceMode::Guarded
            && self.protocol_mode == RobotProtocolMode::V2
            && self.operating_state.allows_motion()
            && self.connected
            && self.telemetry_fresh
            && self.lease_active
            && self.capabilities_ready
            && self.capabilities.supports_guarded()
    }
}

/// Lifecycle of the host runtime itself.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LifecyclePhase {
    Running,
    Quiescing,
    Draining,
    Flushing,
    Closed,
}

/// A compact description of an action requiring operator attention.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionSummary {
    /// Durable graph run id that owns this pending action.
    ///
    /// Invariant: this is exactly the id the graph runner accepts. No consumer
    /// may re-wrap it as `format!("agent:{trace}:tool:{}", ...)`.
    #[serde(default)]
    pub run_id: String,
    /// Bare tool call id (`ToolCallId`), filled only when the producer actually
    /// knows one (`RecoveryRequired` does; `ConfirmationRequired` carries no
    /// separate id, so it is the empty string). Display layers render
    /// `if action_id.is_empty() { run_id } else { action_id }`.
    pub action_id: String,
    pub tool_name: String,
    pub reason: String,
}

/// Structured error transported by every presentation layer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeErrorInfo {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub recovery_required: bool,
    pub audit_reference: Option<String>,
}

/// The deterministic quality stage reached by one Evidence-Correction-Closure
/// cycle. ECC is a review signal, never an autonomous configuration or policy
/// mutation mechanism.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EccStage {
    Observed,
    Corrected,
    Verified,
    Closed,
    Escalated,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EccSignal {
    ReflectionIssue,
    ToolFailure,
    RecoveryRequired,
    ContextPressure,
    /// The environment confirmed the cycle's action actually took effect.
    EnvironmentSuccess,
    /// Tool actions ran but nothing took effect.
    EnvironmentFailure,
}

/// `verdict` column values.
///
/// A verdict is an environment statement about one cycle, never a planner
/// self-report. `NULL` is the honest value whenever the environment did not
/// decide: no tool action ran, or an action stayed uncertain and only an
/// operator can resolve it.
pub mod ecc_verdict {
    /// The environment (device ACK or committed tool return) proved success.
    pub const ENV_SUCCESS: &str = "env_success";
    /// Tool actions ran and the environment proved no effect.
    pub const ENV_FAILURE: &str = "env_failure";
    /// An operator confirmed success for an unobservable side effect.
    pub const OPERATOR_SUCCESS: &str = "operator_success";
    /// An operator confirmed the action did not take effect.
    pub const OPERATOR_FAILURE: &str = "operator_failure";
}

/// `verdict_source` column values.
pub mod ecc_verdict_source {
    /// A terminal device acknowledgement.
    pub const DEVICE_ACK: &str = "device_ack";
    /// A durable committed tool return.
    pub const TOOL_RETURN: &str = "tool_return";
    /// An explicit human decision. Never derived automatically.
    pub const OPERATOR: &str = "operator";
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum EccCorrection {
    ReviewLearningCandidate,
    TightenContext { target_tokens: usize },
    RequireHumanRecovery,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EccReviewStatus {
    NotRequired,
    Pending,
    Approved,
    Rejected,
}

/// A metadata-only durable ECC projection. It intentionally contains no user
/// prompt, model response, critique, or candidate content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EccCycleProjection {
    pub cycle_id: String,
    pub run_id: String,
    pub request_id: String,
    pub snapshot_fingerprint: String,
    pub stage: EccStage,
    pub score: u8,
    pub signals: Vec<EccSignal>,
    pub corrections: Vec<EccCorrection>,
    pub candidate_reference: Option<String>,
    pub audit_reference: Option<String>,
    pub review_status: EccReviewStatus,
    pub observed_at: String,
    pub corrected_at: Option<String>,
    pub verified_at: Option<String>,
    pub closed_at: Option<String>,
    pub updated_at: String,
    /// Environment verdict for this cycle (`ecc_verdict::*`), or `None` when
    /// the environment did not decide. Never inferred from planner text.
    pub verdict: Option<String>,
    /// Evidence class behind `verdict` (`ecc_verdict_source::*`).
    pub verdict_source: Option<String>,
    /// JSON array of per-action evidence records backing `verdict`.
    pub verdict_provenance: Option<String>,
}

/// Human decision for a reviewable ECC learning candidate.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EccReviewDecision {
    Approve,
    Reject,
}

impl RuntimeErrorInfo {
    #[must_use]
    pub fn from_error(error: &ClawError) -> Self {
        let (code, retryable, recovery_required) = match error {
            ClawError::Provider(_) => ("provider", false, false),
            ClawError::ProviderTransient(_) => ("provider", true, false),
            ClawError::Tool(_) => ("tool", false, false),
            ClawError::Memory(_) => ("memory", true, false),
            ClawError::Channel(_) => ("channel", true, false),
            ClawError::Config(_) => ("config", false, false),
            ClawError::Timeout(_) => ("timeout", true, false),
            ClawError::RateLimit(_) => ("rate_limit", true, false),
            ClawError::Auth(_) => ("auth", false, false),
            ClawError::Internal(_) => ("internal", false, false),
            ClawError::Agent(_) => ("agent", false, false),
            ClawError::Context(_) => ("context", false, false),
            ClawError::Scheduler(_) => ("scheduler", true, false),
            ClawError::ResourceLimit(_) => ("resource_limit", false, false),
            ClawError::Busy { .. } => ("busy", true, false),
            ClawError::RunBudgetExceeded(_) => ("run_budget_exceeded", false, false),
            ClawError::Execution(_) => ("execution", false, false),
            ClawError::PermissionDenied(_) => ("permission_denied", false, false),
            ClawError::ConfirmationRequired { .. } => ("confirmation_required", false, false),
            ClawError::RecoveryRequired { .. } => ("recovery_required", false, true),
            ClawError::ContextRecoveryRequired { .. } => ("context_recovery_required", false, true),
            ClawError::NotFound(_) => ("not_found", false, false),
            ClawError::Serialization(_) => ("serialization", false, false),
            ClawError::Io(_) => ("io", true, false),
            ClawError::Database(_) => ("database", true, false),
            ClawError::CredentialError(_) => ("credential", false, false),
            ClawError::CredentialNotFound(_) => ("credential_not_found", false, false),
            ClawError::IdempotencyConflict { .. } => ("idempotency_conflict", false, false),
            ClawError::GovernanceApprovalRequired { .. } => {
                ("governance_approval_required", false, false)
            }
            ClawError::GovernanceRejected { .. } => ("governance_rejected", false, false),
            ClawError::GovernanceStale { .. } => ("governance_stale", false, false),
            ClawError::Other(_) => ("other", false, false),
        };
        Self {
            code: code.to_string(),
            message: error.to_string(),
            retryable,
            recovery_required,
            audit_reference: match error {
                ClawError::RecoveryRequired { action_id, .. } => Some(action_id.clone()),
                _ => None,
            },
        }
    }
}

/// Runtime lifecycle and durable execution events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeEvent {
    pub thread_id: String,
    pub request_id: String,
    pub trace_id: String,
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
    pub sequence: u64,
    pub snapshot_fingerprint: String,
    pub state: RunLifecycleState,
    pub kind: RuntimeEventKind,
}

/// Original input projected for editing after a durable chat failure.
/// Reading it does not resume the source run or authorize a new request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunInput {
    pub thread_id: String,
    pub request_id: String,
    pub run_id: String,
    pub user_message: String,
    /// Original ordered parts; stored images are verified and encoded for this view.
    pub input_parts: Vec<ContentPart>,
}

/// Durable projection returned when a consumer detects an event gap or
/// reconnects after the presentation process was restarted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunSnapshot {
    pub thread_id: String,
    pub request_id: String,
    pub run_id: String,
    pub trace_id: String,
    pub agent_id: String,
    pub snapshot_fingerprint: String,
    pub state: RunLifecycleState,
    pub sequence: u64,
    pub messages: Vec<Message>,
    pub pending_action: Option<ActionSummary>,
    pub error: Option<RuntimeErrorInfo>,
    pub recovery_required: bool,
    pub ack_required: bool,
    pub ecc: Option<EccCycleProjection>,
    /// RFC3339 timestamps used by task projections; absent only for legacy
    /// serialized snapshots produced before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Runtime-wide lifecycle projection used by the GUI Run Center and TUI
/// status overlay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeLifecycleSnapshot {
    pub phase: LifecyclePhase,
    /// Runs that may still accept lifecycle/operator actions. Terminal runs
    /// are excluded so task lists remain bounded to live work.
    pub active_runs: Vec<RunSnapshot>,
    /// Completed runs awaiting acknowledgement. These are terminal for
    /// capacity purposes but remain visible to the ACK projection after a
    /// presentation process restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ack_pending_runs: Vec<RunSnapshot>,
    pub pending_confirmations: usize,
    pub recovery_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeEventKind {
    /// A presentation-layer compensation snapshot.  This is not written back
    /// to the runtime event ledger; it is emitted on the same transport as
    /// durable events so reconnecting clients need only one listener.
    Snapshot {
        snapshot: Box<RunSnapshot>,
    },
    Accepted,
    Token {
        content: String,
    },
    ToolStarted {
        action_id: String,
        tool_name: String,
    },
    ToolCompleted {
        action_id: String,
        tool_name: String,
        output: String,
        is_error: bool,
    },
    ConfirmationRequired {
        tool_name: String,
        reason: String,
    },
    RecoveryRequired {
        action_id: String,
        tool_name: String,
    },
    Completed {
        message: Message,
    },
    Cancelled {
        reason: String,
    },
    Failed {
        error: RuntimeErrorInfo,
    },
    AckRequired,
    EccUpdated {
        cycle: Box<EccCycleProjection>,
    },
}

/// Result of persisting and applying a configuration patch.
///
/// `generation` and `fingerprint` identify the active snapshot after the
/// update. A patch has one activation phase for all of its fields: when it
/// contains a restart-required field the complete patch is saved for the next
/// restart and none of its fields becomes active now, so these values continue
/// to identify the current active snapshot and `active_for_new_requests` is
/// false.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigUpdateResult {
    /// Generation of the active snapshot after this update.
    pub generation: u64,
    /// Fingerprint of the active snapshot after this update.
    pub fingerprint: String,
    /// Configuration paths included in the complete patch submitted by this
    /// update. Entries are plain field paths such as `agent.stream` without
    /// activation-phase suffixes; when `restart_required` is true none of them
    /// is active yet.
    pub changed_fields: Vec<String>,
    /// Whether the complete patch is active for new requests. False when the
    /// whole patch is deferred to the next restart.
    pub active_for_new_requests: bool,
    /// Whether this patch requires a restart. Scoped to this patch; it does
    /// not report previously deferred changes already saved on disk.
    #[serde(default)]
    pub restart_required: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_skill_request_requires_a_bounded_nonempty_plan() {
        let mut request: CommandRequest = serde_json::from_value(serde_json::json!({
            "thread_id":"thread", "request_id":"request", "snapshot_fingerprint":"snapshot",
            "user_message":"", "skill_invocations":[{"skill":"inspect","arguments":{}}]
        }))
        .unwrap();
        assert!(request.validate().is_ok());
        request.skill_invocations = Some(Vec::new());
        assert!(request.validate().is_err());
        request.skill_invocations = Some(vec![crate::SkillInvocation {
            skill: "inspect".into(),
            arguments: serde_json::json!({"value":"\"".repeat(128 * 1024)}),
        }]);
        assert!(matches!(
            request.validate(),
            Err(ClawError::ResourceLimit(_))
        ));
        request.skill_invocations = None;
        assert!(request.validate().is_err());
    }

    #[test]
    fn command_request_requires_stable_identity() {
        let request = CommandRequest {
            skill_invocations: None,
            thread_id: "thread".into(),
            request_id: "request".into(),
            user_message: "hello".into(),
            snapshot_fingerprint: "sha256:abc".into(),
            agent_id: Some("default".into()),
            input_parts: Vec::new(),
        };
        request.validate().unwrap();
        let mut invalid = request;
        invalid.request_id.clear();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn image_only_command_request_is_valid_but_unsafe_input_is_not() {
        let request = CommandRequest {
            skill_invocations: None,
            thread_id: "thread".into(),
            request_id: "request".into(),
            user_message: String::new(),
            snapshot_fingerprint: "sha256:abc".into(),
            agent_id: None,
            input_parts: vec![ContentPart::ImageBase64 {
                media_type: "image/jpeg".into(),
                data: "aGVsbG8=".into(),
                detail: Some(crate::ImageDetail::Auto),
            }],
        };
        request.validate().unwrap();
        let mut unsafe_request = request;
        unsafe_request.input_parts = vec![ContentPart::ImageUrl {
            url: "javascript:alert(1)".into(),
            detail: None,
        }];
        assert!(unsafe_request.validate().is_err());
    }

    #[test]
    fn provider_retryability_preserves_type_without_parsing_the_message() {
        for message in [
            "HTTP error: connection reset",
            "Stream error: connection reset",
            "Warmup error: connection reset",
            "API error (503): unavailable",
            "Parse error: malformed response",
        ] {
            let permanent = RuntimeErrorInfo::from_error(&ClawError::Provider(message.into()));
            let transient =
                RuntimeErrorInfo::from_error(&ClawError::ProviderTransient(message.into()));
            assert_eq!(permanent.code, "provider");
            assert!(!permanent.retryable, "{message}");
            assert!(!permanent.recovery_required);
            assert_eq!(permanent.audit_reference, None);
            assert_eq!(
                transient,
                RuntimeErrorInfo {
                    retryable: true,
                    ..permanent
                }
            );
        }
    }

    #[test]
    fn provider_error_projection_keeps_the_legacy_json_shape() {
        let legacy = serde_json::json!({
            "code": "provider", "message": "Provider error: invalid request",
            "retryable": false, "recovery_required": false, "audit_reference": null
        });
        let decoded: RuntimeErrorInfo = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), legacy);
        assert_eq!(
            decoded,
            RuntimeErrorInfo::from_error(&ClawError::Provider("invalid request".into()))
        );
    }

    #[test]
    fn recovery_errors_are_not_retryable() {
        let error = ClawError::RecoveryRequired {
            trace_id: "trace".into(),
            run_id: "run".into(),
            action_id: "action".into(),
            tool_name: "write".into(),
        };
        let info = RuntimeErrorInfo::from_error(&error);
        assert_eq!(info.code, "recovery_required");
        assert!(!info.retryable);
        assert!(info.recovery_required);
        assert_eq!(info.audit_reference.as_deref(), Some("action"));
    }

    #[test]
    fn missing_context_requires_recovery_without_inventing_an_action() {
        let info = RuntimeErrorInfo::from_error(&ClawError::ContextRecoveryRequired {
            trace_id: "trace".into(),
            run_id: "run".into(),
            reason: "original budget is missing".into(),
        });
        assert_eq!(info.code, "context_recovery_required");
        assert!(!info.retryable);
        assert!(info.recovery_required);
        assert_eq!(info.audit_reference, None);
    }

    #[test]
    fn busy_errors_are_retryable_and_structured() {
        let error = ClawError::Busy {
            scope: "runtime_runs".to_string(),
            limit: 4,
            active: 4,
        };
        let info = RuntimeErrorInfo::from_error(&error);
        assert_eq!(info.code, "busy");
        assert!(info.retryable);
        assert!(!info.recovery_required);
    }

    #[test]
    fn projections_keep_empty_and_unavailable_distinct() {
        assert_eq!(Projection::<String>::empty().state, ProjectionState::Empty);
        assert_eq!(
            Projection::<String>::unavailable().state,
            ProjectionState::Unavailable
        );
        assert_eq!(
            Projection::ready("ok".to_string()).data.as_deref(),
            Some("ok")
        );
    }

    /// K-2: assert every variant explicitly so a newly added variant cannot be
    /// silently mis-classified by `is_terminal`.
    #[test]
    fn lifecycle_terminal_verdict_is_pinned_per_variant() {
        // Terminal outcomes.
        assert!(RunLifecycleState::Cancelled.is_terminal());
        assert!(RunLifecycleState::Completed.is_terminal());
        assert!(RunLifecycleState::Failed.is_terminal());
        assert!(RunLifecycleState::CompletedPendingAck.is_terminal());
        // Progress and operator-paused states are not outcomes.
        assert!(!RunLifecycleState::Cancelling.is_terminal());
        assert!(!RunLifecycleState::Running.is_terminal());
        assert!(!RunLifecycleState::Accepted.is_terminal());
        assert!(!RunLifecycleState::WaitingConfirmation.is_terminal());
        assert!(
            !RunLifecycleState::RecoveryRequired.is_terminal(),
            "RecoveryRequired is operator-paused: cancel/resume still accept it and it stays in active_runs"
        );

        // Any variant not listed above would be a silent classification gap.
        let classified = [
            RunLifecycleState::Accepted,
            RunLifecycleState::Running,
            RunLifecycleState::WaitingConfirmation,
            RunLifecycleState::RecoveryRequired,
            RunLifecycleState::Cancelling,
            RunLifecycleState::Cancelled,
            RunLifecycleState::CompletedPendingAck,
            RunLifecycleState::Completed,
            RunLifecycleState::Failed,
        ];
        let mut names: Vec<String> = classified
            .iter()
            .filter_map(|state| serde_json::to_value(state).ok())
            .filter_map(|value| value.as_str().map(ToString::to_string))
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            classified.len(),
            "every RunLifecycleState variant must be pinned by this test"
        );
    }

    #[test]
    fn lifecycle_helpers_share_terminal_and_operator_semantics() {
        assert!(RunLifecycleState::CompletedPendingAck.is_terminal());
        assert!(RunLifecycleState::Completed.is_terminal());
        assert!(RunLifecycleState::Cancelled.is_terminal());
        assert!(RunLifecycleState::Failed.is_terminal());
        assert!(!RunLifecycleState::WaitingConfirmation.is_terminal());
        assert!(RunLifecycleState::WaitingConfirmation.requires_operator());
        assert!(RunLifecycleState::RecoveryRequired.requires_operator());
        assert!(!RunLifecycleState::Running.requires_operator());
    }

    #[test]
    fn projection_errors_are_explicit() {
        let projection = Projection::<String>::error("database unavailable");
        assert_eq!(projection.state, ProjectionState::Error);
        assert!(projection.data.is_none());
        assert_eq!(
            projection
                .error
                .as_ref()
                .map(|error| error.message.as_str()),
            Some("database unavailable")
        );
    }

    #[test]
    fn robot_contract_defaults_to_guarded_assurance() {
        assert_eq!(RobotAssuranceMode::default(), RobotAssuranceMode::Guarded);
        assert_eq!(RobotProtocolMode::default(), RobotProtocolMode::Auto);
        let capabilities = RobotCapabilities::legacy();
        assert_eq!(capabilities.protocol_version, 1);
        assert!(!capabilities.supports_guarded());
        assert!(capabilities.supports_protocol(RobotProtocolMode::Auto));
        assert!(capabilities.supports_protocol(RobotProtocolMode::V1));
        assert!(!capabilities.supports_protocol(RobotProtocolMode::V2));
    }

    #[test]
    fn legacy_assurance_mode_is_rejected_with_structured_field_path() {
        let error = serde_json::from_str::<RobotAssuranceMode>("\"legacy\"").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("robot.assurance_mode"), "{message}");
        assert!(message.contains("legacy"), "{message}");
        let unknown = serde_json::from_str::<RobotAssuranceMode>("\"v1\"").unwrap_err();
        assert!(unknown.to_string().contains("robot.assurance_mode"));
    }

    #[test]
    fn robot_contract_types_use_stable_snake_case_wire_names() {
        assert_eq!(
            serde_json::to_string(&RobotAssuranceMode::Guarded).unwrap(),
            "\"guarded\""
        );
        assert_eq!(
            serde_json::to_string(&RobotProtocolMode::V2).unwrap(),
            "\"v2\""
        );
        assert_eq!(
            serde_json::to_string(&RobotOperatingState::ProtectiveStopped).unwrap(),
            "\"protective_stopped\""
        );
    }

    #[test]
    fn robot_operating_state_requires_operator_after_a_stop() {
        assert!(RobotOperatingState::ProtectiveStopped.requires_operator());
        assert!(RobotOperatingState::EmergencyStopped.requires_operator());
        assert!(RobotOperatingState::RecoveryRequired.requires_operator());
        assert!(RobotOperatingState::Armed.allows_motion());
        assert!(!RobotOperatingState::Ready.allows_motion());
    }

    #[test]
    fn robot_diagnostics_requires_complete_guarded_contract_for_motion() {
        let mut diagnostics = RobotDiagnostics {
            assurance_mode: RobotAssuranceMode::Guarded,
            protocol_mode: RobotProtocolMode::V2,
            operating_state: RobotOperatingState::Armed,
            connected: true,
            telemetry_fresh: true,
            lease_active: true,
            capabilities_ready: true,
            capabilities: RobotCapabilities {
                protocol_version: 2,
                supports_ack: true,
                supports_deduplication: true,
                supports_sequence_rejection: true,
                supports_deadline: true,
                supports_protective_stop_ack: true,
                telemetry: RobotTelemetryCapabilities {
                    actual_velocity: true,
                    device_timestamp: true,
                    clearance: true,
                },
                ..RobotCapabilities::default()
            },
            ..RobotDiagnostics::default()
        };
        assert!(diagnostics.allows_motion());
        diagnostics.telemetry_fresh = false;
        assert!(!diagnostics.allows_motion());
        diagnostics.telemetry_fresh = true;
        diagnostics.operating_state = RobotOperatingState::ProtectiveStopped;
        assert!(!diagnostics.allows_motion());
    }
}
