//! Safe, transport-neutral robot control primitives.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use claw_api::ToolLocalWorkLifetime;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;

pub use claw_api::{RobotAssuranceMode, RobotOperatingState, RobotProtocolMode};

use crate::{Device, DeviceError, DeviceMessage};

const MAX_TELEMETRY_FAULTS: usize = 32;
const MAX_FAULT_BYTES: usize = 256;
const MAX_PROTOCOL_ID_BYTES: usize = 128;
const MAX_PROTOCOL_FINGERPRINT_BYTES: usize = 128;
const MAX_PROTOCOL_DEADLINE_MS: u64 = 60_000;
const MAX_PROTOCOL_FRAME_BYTES: usize = 64 * 1024;
const MAX_RECENT_COMMAND_IDS: usize = 64;
const MAX_INTERLEAVED_PROTOCOL_FRAMES: usize = 8;
const MAX_PENDING_PROTOCOL_FRAMES: usize = 8;
const ROBOT_PROTOCOL_V1: u8 = 1;
const ROBOT_PROTOCOL_V2: u8 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RobotMode {
    Idle,
    Active,
    Fault,
    EmergencyStopped,
}

/// Capabilities reported by a device during a protocol V2 handshake.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotTelemetryCapabilities {
    #[serde(default)]
    pub actual_velocity: bool,
    #[serde(default)]
    pub device_timestamp: bool,
    #[serde(default)]
    pub clearance: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotDeviceCapabilities {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u8,
    #[serde(default, alias = "id")]
    pub device_id: String,
    #[serde(default)]
    pub firmware_version: Option<String>,
    #[serde(alias = "boot_id")]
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
}

fn default_protocol_version() -> u8 {
    ROBOT_PROTOCOL_V1
}

impl RobotDeviceCapabilities {
    fn validate(&self) -> Result<(), RobotError> {
        validate_bounded_identifier("device_id", &self.device_id, MAX_PROTOCOL_ID_BYTES, false)?;
        validate_bounded_identifier("session_id", &self.session_id, MAX_PROTOCOL_ID_BYTES, true)?;
        if self
            .firmware_version
            .as_deref()
            .is_some_and(|version| version.len() > MAX_PROTOCOL_ID_BYTES)
        {
            return Err(RobotError::InvalidProtocol(
                "firmware_version exceeds the protocol bound".to_string(),
            ));
        }
        if self.protocol_version < ROBOT_PROTOCOL_V1 {
            return Err(RobotError::InvalidProtocol(
                "unsupported robot protocol version".to_string(),
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn supports_guarded_motion(&self) -> bool {
        self.protocol_version >= ROBOT_PROTOCOL_V2
            && self.supports_ack
            && self.supports_deduplication
            && self.supports_sequence_rejection
            && self.supports_deadline
            && self.supports_protective_stop_ack
            && self.telemetry.actual_velocity
            && self.telemetry.device_timestamp
            && self.telemetry.clearance
    }
}

/// A bounded set of deterministic host-side motion constraints.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SafetyEnvelope {
    pub max_linear_mm_s: i32,
    pub max_angular_mdeg_s: i32,
    pub max_motion_duration_ms: u32,
    pub max_command_age_ms: u32,
    #[serde(default)]
    pub max_acceleration_mm_s2: Option<u32>,
    #[serde(default)]
    pub max_deceleration_mm_s2: Option<u32>,
    #[serde(default)]
    pub max_jerk_mm_s3: Option<u32>,
    #[serde(default)]
    pub min_clearance_mm: Option<u32>,
    #[serde(default)]
    pub safety_margin_mm: Option<u32>,
    #[serde(default)]
    pub max_telemetry_age_ms: Option<u32>,
    #[serde(default)]
    pub max_device_timestamp_age_ms: Option<u32>,
}

impl Default for SafetyEnvelope {
    fn default() -> Self {
        Self {
            max_linear_mm_s: 1_000,
            max_angular_mdeg_s: 180_000,
            max_motion_duration_ms: 10_000,
            max_command_age_ms: 1_000,
            max_acceleration_mm_s2: None,
            max_deceleration_mm_s2: None,
            max_jerk_mm_s3: None,
            min_clearance_mm: None,
            safety_margin_mm: None,
            max_telemetry_age_ms: None,
            max_device_timestamp_age_ms: None,
        }
    }
}

impl SafetyEnvelope {
    #[must_use]
    pub fn from_limits(limits: &RobotLimits) -> Self {
        let max_motion_duration_ms =
            u32::try_from(limits.max_motion_duration.as_millis()).unwrap_or(u32::MAX);
        Self {
            max_linear_mm_s: limits.max_linear_mm_s,
            max_angular_mdeg_s: limits.max_angular_mdeg_s,
            max_motion_duration_ms,
            max_command_age_ms: u32::try_from(limits.command_timeout.as_millis())
                .unwrap_or(u32::MAX),
            ..Self::default()
        }
    }

    fn validate_against(&self, limits: &RobotLimits) -> Result<(), RobotError> {
        if self.max_linear_mm_s <= 0
            || self.max_angular_mdeg_s <= 0
            || self.max_motion_duration_ms == 0
            || self.max_command_age_ms == 0
            || u128::from(self.max_motion_duration_ms) > limits.max_motion_duration.as_millis()
            || self.max_linear_mm_s > limits.max_linear_mm_s
            || self.max_angular_mdeg_s > limits.max_angular_mdeg_s
            || u128::from(self.max_command_age_ms) > limits.command_timeout.as_millis()
            || self.max_telemetry_age_ms.is_some_and(|age| {
                age == 0 || u128::from(age) > limits.telemetry_timeout.as_millis()
            })
            || self.max_device_timestamp_age_ms.is_some_and(|age| {
                age == 0 || u128::from(age) > limits.telemetry_timeout.as_millis()
            })
            || [
                self.max_acceleration_mm_s2,
                self.max_deceleration_mm_s2,
                self.max_jerk_mm_s3,
                self.min_clearance_mm,
                self.safety_margin_mm,
            ]
            .into_iter()
            .any(|value| value == Some(0))
            || self
                .min_clearance_mm
                .zip(self.safety_margin_mm)
                .is_some_and(|(clearance, margin)| clearance.checked_add(margin).is_none())
        {
            return Err(RobotError::InvalidConfig(
                "safety envelope must be positive, bounded by robot timeouts, and have no clearance overflow"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Optional enriched telemetry needed by Guarded mode.
///
/// The original [`RobotTelemetry`] wire shape remains unchanged. This type is
/// deliberately separate so old devices and callers continue to deserialize
/// without manufacturing safety data that the device did not provide.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotGuardedTelemetry {
    pub telemetry: RobotTelemetry,
    pub actual_linear_mm_s: i32,
    pub actual_angular_mdeg_s: i32,
    pub device_timestamp_ms: u64,
    pub clearance_mm: u32,
    #[serde(default)]
    pub device_session_id: String,
}

/// Controller configuration layered on top of the unchanged [`RobotLimits`].
#[derive(Debug, Clone)]
pub struct RobotControllerOptions {
    pub assurance_mode: RobotAssuranceMode,
    pub protocol_mode: RobotProtocolMode,
    pub safety_envelope: SafetyEnvelope,
}

impl Default for RobotControllerOptions {
    fn default() -> Self {
        Self {
            assurance_mode: RobotAssuranceMode::Guarded,
            protocol_mode: RobotProtocolMode::Auto,
            safety_envelope: SafetyEnvelope::default(),
        }
    }
}

impl RobotControllerOptions {
    #[must_use]
    pub fn guarded(safety_envelope: SafetyEnvelope) -> Self {
        Self {
            assurance_mode: RobotAssuranceMode::Guarded,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope,
        }
    }
}

/// V2 command envelope. It is bounded and contains no prompt or response data.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotCommandEnvelope {
    pub protocol_version: u8,
    pub command_id: String,
    #[serde(alias = "session_id")]
    pub device_session_id: String,
    pub lease_epoch: u64,
    pub sequence: u64,
    pub deadline_ms: u64,
    pub action_fingerprint: String,
    pub snapshot_fingerprint: String,
    pub payload: RobotCommand,
}

/// Controller-owned context for constructing one V2 command envelope.
///
/// The sequence is allocated while the controller's command lock is held; it
/// is never derived from wall-clock time or a caller-provided identifier.
/// Protective actions may obtain a context without an active lease, while the
/// current lease epoch is still carried into the envelope for device-side
/// fencing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RobotV2CommandContext {
    pub device_session_id: String,
    pub lease_epoch: u64,
    pub sequence: u64,
    pub max_deadline_ms: u64,
}

impl RobotCommandEnvelope {
    #[must_use]
    #[allow(
        clippy::too_many_arguments,
        reason = "the constructor mirrors the fixed V2 wire envelope fields"
    )]
    pub fn new(
        command_id: impl Into<String>,
        device_session_id: impl Into<String>,
        lease_epoch: u64,
        sequence: u64,
        deadline_ms: u64,
        action_fingerprint: impl Into<String>,
        snapshot_fingerprint: impl Into<String>,
        payload: RobotCommand,
    ) -> Self {
        Self {
            protocol_version: ROBOT_PROTOCOL_V2,
            command_id: command_id.into(),
            device_session_id: device_session_id.into(),
            lease_epoch,
            sequence,
            deadline_ms,
            action_fingerprint: action_fingerprint.into(),
            snapshot_fingerprint: snapshot_fingerprint.into(),
            payload,
        }
    }

    fn validate(&self) -> Result<(), RobotError> {
        if self.protocol_version != ROBOT_PROTOCOL_V2
            || self.sequence == 0
            || self.deadline_ms == 0
            || self.deadline_ms > MAX_PROTOCOL_DEADLINE_MS
        {
            return Err(RobotError::InvalidEnvelope(
                "protocol, sequence, or deadline is invalid".to_string(),
            ));
        }
        if matches!(&self.payload, RobotCommand::Motion { .. }) && self.lease_epoch == 0 {
            return Err(RobotError::InvalidEnvelope(
                "motion commands require a non-zero lease epoch".to_string(),
            ));
        }
        validate_bounded_identifier("command_id", &self.command_id, MAX_PROTOCOL_ID_BYTES, true)?;
        validate_bounded_identifier(
            "device_session_id",
            &self.device_session_id,
            MAX_PROTOCOL_ID_BYTES,
            true,
        )?;
        validate_bounded_identifier(
            "action_fingerprint",
            &self.action_fingerprint,
            MAX_PROTOCOL_FINGERPRINT_BYTES,
            true,
        )?;
        validate_bounded_identifier(
            "snapshot_fingerprint",
            &self.snapshot_fingerprint,
            MAX_PROTOCOL_FINGERPRINT_BYTES,
            true,
        )?;
        Ok(())
    }
}

#[derive(Debug, Serialize)]
struct RobotCapabilitiesRequest {
    #[serde(rename = "type")]
    message_type: &'static str,
    protocol_version: u8,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RobotCapabilitiesResponse {
    Wrapped {
        capabilities: RobotDeviceCapabilities,
    },
    Direct(RobotDeviceCapabilities),
}

impl RobotCapabilitiesResponse {
    fn into_capabilities(self) -> RobotDeviceCapabilities {
        match self {
            Self::Wrapped { capabilities } | Self::Direct(capabilities) => capabilities,
        }
    }
}

enum V2Frame {
    Ack(RobotAck),
    Capabilities(RobotDeviceCapabilities),
    GuardedTelemetry(RobotGuardedTelemetry),
    Telemetry(RobotTelemetry),
}

fn decode_v2_frame(payload: &[u8]) -> Result<V2Frame, RobotError> {
    if payload.len() > MAX_PROTOCOL_FRAME_BYTES {
        return Err(RobotError::InvalidProtocol(format!(
            "V2 frame exceeds the {}-byte protocol bound",
            MAX_PROTOCOL_FRAME_BYTES
        )));
    }
    // Decode the most specific frame first. An ACK also contains a session ID
    // and could otherwise be accepted as a capability response with defaults.
    if let Ok(ack) = serde_json::from_slice::<RobotAck>(payload) {
        return Ok(V2Frame::Ack(ack));
    }
    // Guarded telemetry is more specific than the legacy frame and carries
    // the device-session fence needed to reject delayed frames after reboot.
    if let Ok(telemetry) = serde_json::from_slice::<RobotGuardedTelemetry>(payload) {
        RobotController::validate_guarded_telemetry_shape(&telemetry)?;
        return Ok(V2Frame::GuardedTelemetry(telemetry));
    }
    if let Ok(telemetry) = serde_json::from_slice::<RobotTelemetry>(payload) {
        RobotController::validate_telemetry(&telemetry)?;
        return Ok(V2Frame::Telemetry(telemetry));
    }
    if let Ok(response) = serde_json::from_slice::<RobotCapabilitiesResponse>(payload) {
        let capabilities = response.into_capabilities();
        capabilities.validate()?;
        return Ok(V2Frame::Capabilities(capabilities));
    }
    Err(RobotError::InvalidProtocol(
        "unknown or malformed V2 device frame".to_string(),
    ))
}

#[derive(Clone, Copy)]
enum V2ExpectedFrame {
    Ack,
    Capabilities,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RobotAckStage {
    Received,
    Accepted,
    Applied,
    SafeState,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotAck {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u8,
    pub command_id: String,
    #[serde(alias = "session_id")]
    pub device_session_id: String,
    pub sequence: u64,
    pub stage: RobotAckStage,
    #[serde(default)]
    pub error_code: Option<String>,
}

impl RobotAck {
    fn validate_shape(&self) -> Result<(), RobotError> {
        if self.protocol_version != ROBOT_PROTOCOL_V2 {
            return Err(RobotError::InvalidProtocol(
                "ACK must use protocol V2".to_string(),
            ));
        }
        validate_bounded_identifier(
            "ack.command_id",
            &self.command_id,
            MAX_PROTOCOL_ID_BYTES,
            true,
        )?;
        validate_bounded_identifier(
            "ack.device_session_id",
            &self.device_session_id,
            MAX_PROTOCOL_ID_BYTES,
            true,
        )?;
        validate_bounded_identifier(
            "ack.error_code",
            self.error_code.as_deref().unwrap_or_default(),
            MAX_PROTOCOL_ID_BYTES,
            false,
        )?;
        if matches!(self.stage, RobotAckStage::Rejected) && self.error_code.is_none() {
            return Err(RobotError::InvalidProtocol(
                "rejected ack must include an error code".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_for(&self, envelope: &RobotCommandEnvelope) -> Result<(), RobotError> {
        self.validate_shape()?;
        if self.command_id != envelope.command_id
            || self.device_session_id != envelope.device_session_id
            || self.sequence != envelope.sequence
        {
            return Err(RobotError::InvalidProtocol(
                "ack does not match the command envelope".to_string(),
            ));
        }
        Ok(())
    }
}

impl RobotAckStage {
    fn advances_after(self, previous: Self) -> bool {
        fn rank(stage: RobotAckStage) -> u8 {
            match stage {
                RobotAckStage::Received => 0,
                RobotAckStage::Accepted => 1,
                RobotAckStage::Applied => 2,
                RobotAckStage::SafeState => 3,
                RobotAckStage::Rejected => 4,
            }
        }

        rank(self) > rank(previous)
    }
}

/// Bounded, read-only diagnostics for projection and operator surfaces.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotControllerDiagnostics {
    pub assurance_mode: RobotAssuranceMode,
    pub protocol_mode: RobotProtocolMode,
    pub operating_state: RobotOperatingState,
    pub capabilities_ready: bool,
    pub telemetry_sequence: Option<u64>,
    pub last_command_sequence: Option<u64>,
    pub command_attempts: u64,
    pub duplicate_commands_rejected: u64,
    pub protocol_rejections: u64,
    pub last_ack_stage: Option<RobotAckStage>,
}

fn validate_bounded_identifier(
    name: &str,
    value: &str,
    max_bytes: usize,
    required: bool,
) -> Result<(), RobotError> {
    if (required && value.is_empty()) || value.len() > max_bytes {
        return Err(RobotError::InvalidProtocol(format!(
            "{name} must be non-empty and no longer than {max_bytes} bytes"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotTelemetry {
    #[serde(default)]
    pub sequence: u64,
    pub mode: RobotMode,
    pub emergency_stop: bool,
    pub battery_percent: Option<u8>,
    pub faults: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotStatus {
    pub connected: bool,
    pub telemetry_fresh: bool,
    pub emergency_stopped: bool,
    pub safety_stop_latched: bool,
    pub stop_pending: bool,
    pub lease_active: bool,
    pub telemetry: Option<RobotTelemetry>,
    #[serde(default)]
    pub assurance_mode: RobotAssuranceMode,
    #[serde(default)]
    pub protocol_mode: RobotProtocolMode,
    #[serde(default)]
    pub operating_state: RobotOperatingState,
    #[serde(default)]
    pub capabilities_ready: bool,
}

impl RobotTelemetry {
    #[must_use]
    pub fn nominal() -> Self {
        Self {
            sequence: 0,
            mode: RobotMode::Idle,
            emergency_stop: false,
            battery_percent: None,
            faults: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RobotCommand {
    Motion {
        linear_mm_s: i32,
        angular_mdeg_s: i32,
        duration_ms: u32,
    },
    Stop,
    EmergencyStop,
}

impl RobotCommand {
    #[must_use]
    pub fn motion(linear_mm_s: i32, angular_mdeg_s: i32, duration_ms: u32) -> Self {
        Self::Motion {
            linear_mm_s,
            angular_mdeg_s,
            duration_ms,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RobotLimits {
    pub max_linear_mm_s: i32,
    pub max_angular_mdeg_s: i32,
    pub max_motion_duration: Duration,
    pub lease_duration: Duration,
    pub telemetry_timeout: Duration,
    pub command_timeout: Duration,
}

impl Default for RobotLimits {
    fn default() -> Self {
        Self {
            max_linear_mm_s: 1_000,
            max_angular_mdeg_s: 180_000,
            max_motion_duration: Duration::from_secs(10),
            lease_duration: Duration::from_secs(5),
            telemetry_timeout: Duration::from_secs(1),
            command_timeout: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Error)]
pub enum RobotError {
    #[error("invalid robot configuration: {0}")]
    InvalidConfig(String),
    #[error(transparent)]
    Device(#[from] DeviceError),
    #[error("robot command encoding failed: {0}")]
    Encoding(#[from] serde_json::Error),
    #[error("robot telemetry is stale")]
    TelemetryStale,
    #[error("robot telemetry sequence is not newer than the last accepted frame")]
    TelemetryOutOfOrder,
    #[error("invalid robot telemetry: {0}")]
    InvalidTelemetry(String),
    #[error("robot control lease is held by another owner")]
    LeaseDenied,
    #[error("robot emergency stop is latched")]
    EmergencyStopped,
    #[error("a safety stop is pending delivery")]
    SafetyStopPending,
    #[error("motion command exceeds configured limits")]
    MotionOutOfRange,
    #[error("robot shutdown failed: {0}")]
    Shutdown(String),
    #[error("robot protocol error: {0}")]
    InvalidProtocol(String),
    #[error("robot command envelope is invalid: {0}")]
    InvalidEnvelope(String),
    #[error("guarded mode requires protocol V2 and an explicit command envelope")]
    GuardedRequiresV2,
    #[error("guarded mode does not have the required device capability: {0}")]
    UnsupportedCapability(String),
    #[error("robot safety stop is latched; explicit operator reset is required")]
    SafetyStopLatched,
    #[error("guarded telemetry is missing or incomplete")]
    GuardedTelemetryIncomplete,
    #[error("robot command was rejected by the device: {0}")]
    CommandRejected(String),
    #[error("robot action rejected by the safety governor: {0}")]
    ActionRejected(String),
}

#[derive(Default)]
struct RobotState {
    owner: Option<String>,
    lease_until: Option<Instant>,
    telemetry_at: Option<Instant>,
    telemetry: Option<RobotTelemetry>,
    telemetry_sequence: Option<u64>,
    emergency_stopped: bool,
    safety_stop_latched: bool,
    pending_safety_command: Option<RobotCommand>,
    motion_deadline: Option<Instant>,
    lease_epoch: u64,
    capabilities: Option<RobotDeviceCapabilities>,
    guarded_telemetry: Option<RobotGuardedTelemetry>,
    last_command_sequence: Option<u64>,
    next_command_sequence: u64,
    recent_command_ids: VecDeque<String>,
    command_attempts: u64,
    duplicate_commands_rejected: u64,
    protocol_rejections: u64,
    last_ack_stage: Option<RobotAckStage>,
    recovery_required: bool,
}

/// Serializes safety-checked commands onto an already connected device.
pub struct RobotController {
    device: Arc<dyn Device>,
    limits: RobotLimits,
    options: RobotControllerOptions,
    local_work_lifetime: ToolLocalWorkLifetime,
    safe_stop_ack_proves_completion: bool,
    /// Protocol actually negotiated by the capability handshake, once known.
    /// `None` before the handshake; callers fall back to the requested mode.
    negotiated_protocol: StdMutex<Option<RobotProtocolMode>>,
    state: Mutex<RobotState>,
    write_lock: Mutex<()>,
    /// Serializes all protocol reads so telemetry cannot consume a V2 ACK.
    protocol_io_lock: Mutex<()>,
    /// Frames observed by the telemetry pump that belong to a request/response
    /// exchange. This is deliberately fixed-size; an unexpected stream is a
    /// protocol failure rather than an unbounded buffering opportunity.
    pending_protocol_frames: Mutex<VecDeque<V2Frame>>,
}

impl RobotController {
    #[must_use]
    pub fn new(device: Arc<dyn Device>) -> Self {
        Self::with_limits(device, RobotLimits::default())
    }

    #[must_use]
    pub fn with_limits(device: Arc<dyn Device>, limits: RobotLimits) -> Self {
        let options = RobotControllerOptions {
            safety_envelope: SafetyEnvelope::from_limits(&limits),
            ..RobotControllerOptions::default()
        };
        Self::with_options(device, limits, options)
    }

    #[must_use]
    pub fn with_options(
        device: Arc<dyn Device>,
        limits: RobotLimits,
        options: RobotControllerOptions,
    ) -> Self {
        Self {
            device,
            limits,
            options,
            local_work_lifetime: ToolLocalWorkLifetime::Unknown,
            safe_stop_ack_proves_completion: false,
            negotiated_protocol: StdMutex::new(None),
            state: Mutex::new(RobotState::default()),
            write_lock: Mutex::new(()),
            protocol_io_lock: Mutex::new(()),
            pending_protocol_frames: Mutex::new(VecDeque::new()),
        }
    }

    /// Bind guarantees independently verified by the trusted host.
    ///
    /// The host must inspect the actual backend rather than trust its declaration,
    /// a preloaded response, or a remote peer's claim. A SafeState ACK is not a
    /// physical measurement. The proof is retained only for a verified local
    /// lifetime and V2 protocol.
    #[must_use]
    pub fn with_host_verified_backend(
        device: Arc<dyn Device>,
        limits: RobotLimits,
        options: RobotControllerOptions,
        safe_stop_ack_proves_completion: bool,
    ) -> Self {
        let local_work_lifetime = device.local_work_lifetime();
        let safe_stop_ack_proves_completion = safe_stop_ack_proves_completion
            && local_work_lifetime == ToolLocalWorkLifetime::FutureOwnsWork
            && options.protocol_mode == RobotProtocolMode::V2;
        let mut controller = Self::with_options(device, limits, options);
        controller.local_work_lifetime = local_work_lifetime;
        controller.safe_stop_ack_proves_completion = safe_stop_ack_proves_completion;
        controller
    }

    /// Return the host-verified local work lifetime, or Unknown.
    #[must_use]
    pub fn local_work_lifetime(&self) -> ToolLocalWorkLifetime {
        self.local_work_lifetime
    }

    /// Whether a matching V2 SafeState ACK proves the host-verified stop outcome.
    #[must_use]
    pub fn safe_stop_ack_proves_completion(&self) -> bool {
        self.safe_stop_ack_proves_completion
    }

    /// Construct a controller that will remain fail-closed until a valid V2
    /// capability handshake and enriched telemetry have been received.
    #[must_use]
    pub fn guarded(
        device: Arc<dyn Device>,
        limits: RobotLimits,
        safety_envelope: SafetyEnvelope,
    ) -> Self {
        Self::with_options(
            device,
            limits,
            RobotControllerOptions::guarded(safety_envelope),
        )
    }

    #[must_use]
    pub fn assurance_mode(&self) -> RobotAssuranceMode {
        self.options.assurance_mode
    }

    /// Effective protocol after the capability handshake; before the handshake
    /// this falls back to the requested configured mode.
    #[must_use]
    pub fn protocol_mode(&self) -> RobotProtocolMode {
        self.negotiated_protocol
            .lock()
            .ok()
            .and_then(|guard| *guard)
            .unwrap_or(self.options.protocol_mode)
    }

    async fn exchange_v2(
        &self,
        payload: Vec<u8>,
        expected: V2ExpectedFrame,
        expected_ack: Option<(&str, &str, u64)>,
    ) -> Result<(V2Frame, Vec<V2Frame>), RobotError> {
        let _protocol_io_guard = self.protocol_io_lock.lock().await;
        let start = Instant::now();
        let deadline = start
            .checked_add(self.limits.command_timeout)
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "command timeout cannot be represented as a monotonic deadline".to_string(),
                )
            })?;
        let write_remaining = deadline.saturating_duration_since(Instant::now());
        if write_remaining.is_zero() {
            return Err(RobotError::Device(DeviceError::TimedOut(
                self.limits.command_timeout,
            )));
        }

        // `poll_telemetry` uses the same controller pump and may have deferred
        // a response that arrived while no request exchange was active. Never
        // silently treat a stale ACK as the ACK for a newly-created command.
        // Capability responses are harmless and can complete a repeated
        // handshake; all other pending frame types fail closed.
        if let Some(pending) = self.pending_protocol_frames.lock().await.pop_front() {
            match (expected, pending) {
                (V2ExpectedFrame::Capabilities, frame @ V2Frame::Capabilities(_)) => {
                    return Ok((frame, Vec::new()));
                }
                (V2ExpectedFrame::Ack, V2Frame::Ack(_)) => {
                    return Err(RobotError::InvalidProtocol(
                        "stale V2 ACK was received before the command exchange".to_string(),
                    ));
                }
                _ => {
                    return Err(RobotError::InvalidProtocol(
                        "unexpected deferred V2 frame for the requested exchange".to_string(),
                    ));
                }
            }
        }

        self.device
            .write(&DeviceMessage::tx(payload), write_remaining)
            .await?;

        let mut telemetry_frames = Vec::new();
        let mut last_ack_stage = None;
        for _ in 0..MAX_INTERLEAVED_PROTOCOL_FRAMES {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let response = tokio::time::timeout(remaining, self.device.read(remaining))
                .await
                .map_err(|_| RobotError::Device(DeviceError::TimedOut(remaining)))??;
            match decode_v2_frame(&response.payload)? {
                frame @ (V2Frame::Telemetry(_) | V2Frame::GuardedTelemetry(_)) => {
                    telemetry_frames.push(frame);
                }
                V2Frame::Ack(ack) if matches!(expected, V2ExpectedFrame::Ack) => {
                    ack.validate_shape()?;
                    if let Some((command_id, session_id, sequence)) = expected_ack
                        && (ack.command_id != command_id
                            || ack.device_session_id != session_id
                            || ack.sequence != sequence)
                    {
                        return Err(RobotError::InvalidProtocol(
                            "ack does not match the command envelope".to_string(),
                        ));
                    }
                    if let Some(previous) = last_ack_stage
                        && !ack.stage.advances_after(previous)
                    {
                        return Err(RobotError::InvalidProtocol(
                            "V2 ACK stage regressed or was repeated".to_string(),
                        ));
                    }
                    last_ack_stage = Some(ack.stage);
                    if matches!(ack.stage, RobotAckStage::Received | RobotAckStage::Accepted) {
                        continue;
                    }
                    return Ok((V2Frame::Ack(ack), telemetry_frames));
                }
                frame @ V2Frame::Capabilities(_)
                    if matches!(expected, V2ExpectedFrame::Capabilities) =>
                {
                    return Ok((frame, telemetry_frames));
                }
                V2Frame::Ack(_) | V2Frame::Capabilities(_) => {
                    return Err(RobotError::InvalidProtocol(
                        "unexpected V2 frame while waiting for the requested response".to_string(),
                    ));
                }
            }
        }
        Err(RobotError::Device(DeviceError::TimedOut(
            self.limits.command_timeout,
        )))
    }

    pub async fn record_telemetry(&self, telemetry: RobotTelemetry) -> Result<(), RobotError> {
        Self::validate_telemetry(&telemetry)?;
        let mut state = self.state.lock().await;
        Self::record_telemetry_state(&mut state, telemetry)
    }

    fn record_telemetry_state(
        state: &mut RobotState,
        telemetry: RobotTelemetry,
    ) -> Result<(), RobotError> {
        if telemetry.emergency_stop
            || matches!(
                &telemetry.mode,
                RobotMode::Fault | RobotMode::EmergencyStopped
            )
        {
            state.emergency_stopped = true;
        }
        if state
            .telemetry_sequence
            .is_some_and(|sequence| telemetry.sequence <= sequence)
        {
            return Err(RobotError::TelemetryOutOfOrder);
        }
        state.telemetry_at = Some(Instant::now());
        state.telemetry_sequence = Some(telemetry.sequence);
        state.telemetry = Some(telemetry);
        Ok(())
    }

    /// Record the enriched telemetry required by Guarded mode.
    ///
    /// The legacy telemetry shape is kept as the source of truth for existing
    /// callers; the enriched fields are held in memory only and are never
    /// persisted by this crate.
    pub async fn record_guarded_telemetry(
        &self,
        telemetry: RobotGuardedTelemetry,
    ) -> Result<(), RobotError> {
        Self::validate_guarded_telemetry_shape(&telemetry)?;
        if self.limits.max_linear_mm_s <= 0 || self.limits.max_angular_mdeg_s <= 0 {
            return Err(RobotError::InvalidConfig(
                "robot velocity limits must be positive".to_string(),
            ));
        }
        if i64::from(telemetry.actual_linear_mm_s).abs() > i64::from(self.limits.max_linear_mm_s)
            || i64::from(telemetry.actual_angular_mdeg_s).abs()
                > i64::from(self.limits.max_angular_mdeg_s)
        {
            return Err(RobotError::InvalidTelemetry(
                "actual velocity exceeds robot limits".to_string(),
            ));
        }
        let mut state = self.state.lock().await;
        Self::record_guarded_telemetry_state(&mut state, telemetry)
    }

    fn validate_guarded_telemetry_shape(
        telemetry: &RobotGuardedTelemetry,
    ) -> Result<(), RobotError> {
        Self::validate_telemetry(&telemetry.telemetry)?;
        validate_bounded_identifier(
            "device_session_id",
            &telemetry.device_session_id,
            MAX_PROTOCOL_ID_BYTES,
            true,
        )?;
        if telemetry.device_timestamp_ms == 0 {
            return Err(RobotError::InvalidTelemetry(
                "device_timestamp_ms must be non-zero for guarded telemetry".to_string(),
            ));
        }
        Ok(())
    }

    fn record_guarded_telemetry_state(
        state: &mut RobotState,
        telemetry: RobotGuardedTelemetry,
    ) -> Result<(), RobotError> {
        if let Some(capabilities) = &state.capabilities
            && capabilities.session_id != telemetry.device_session_id
        {
            return Err(RobotError::InvalidTelemetry(
                "guarded telemetry belongs to another device session".to_string(),
            ));
        }
        if let Some(previous) = &state.guarded_telemetry
            && previous.device_session_id == telemetry.device_session_id
            && telemetry.device_timestamp_ms <= previous.device_timestamp_ms
        {
            return Err(RobotError::InvalidTelemetry(
                "device timestamp must increase monotonically within a device session".to_string(),
            ));
        }
        Self::record_telemetry_state(state, telemetry.telemetry.clone())?;
        state.guarded_telemetry = Some(telemetry);
        Ok(())
    }

    fn record_v2_telemetry_state(
        &self,
        state: &mut RobotState,
        frame: V2Frame,
    ) -> Result<RobotTelemetry, RobotError> {
        match frame {
            V2Frame::GuardedTelemetry(telemetry) => {
                Self::validate_guarded_telemetry_shape(&telemetry)?;
                if i64::from(telemetry.actual_linear_mm_s).abs()
                    > i64::from(self.limits.max_linear_mm_s)
                    || i64::from(telemetry.actual_angular_mdeg_s).abs()
                        > i64::from(self.limits.max_angular_mdeg_s)
                {
                    return Err(RobotError::InvalidTelemetry(
                        "actual velocity exceeds robot limits".to_string(),
                    ));
                }
                let legacy = telemetry.telemetry.clone();
                Self::record_guarded_telemetry_state(state, telemetry)?;
                Ok(legacy)
            }
            V2Frame::Telemetry(telemetry) => {
                if self.options.assurance_mode == RobotAssuranceMode::Guarded {
                    return Err(RobotError::GuardedTelemetryIncomplete);
                }
                Self::record_telemetry_state(state, telemetry.clone())?;
                Ok(telemetry)
            }
            V2Frame::Ack(_) | V2Frame::Capabilities(_) => Err(RobotError::InvalidProtocol(
                "non-telemetry frame passed to telemetry recorder".to_string(),
            )),
        }
    }

    fn validate_telemetry(telemetry: &RobotTelemetry) -> Result<(), RobotError> {
        if telemetry.battery_percent.is_some_and(|value| value > 100) {
            return Err(RobotError::InvalidTelemetry(
                "battery_percent must be between 0 and 100".to_string(),
            ));
        }
        if telemetry.faults.len() > MAX_TELEMETRY_FAULTS
            || telemetry
                .faults
                .iter()
                .any(|fault| fault.len() > MAX_FAULT_BYTES)
        {
            return Err(RobotError::InvalidTelemetry(
                "fault telemetry exceeds configured bounds".to_string(),
            ));
        }
        Ok(())
    }

    pub async fn poll_telemetry(&self) -> Result<RobotTelemetry, RobotError> {
        // Commands acquire `write_lock` before entering the protocol exchange;
        // telemetry does the same so a background poll can never read the
        // response to a command after that command has crossed the write
        // boundary. The protocol lock then serializes all transport reads.
        let _write_guard = self.write_lock.lock().await;
        let _protocol_io_guard = self.protocol_io_lock.lock().await;
        let message = self.device.read(self.limits.command_timeout).await?;
        match decode_v2_frame(&message.payload)? {
            frame @ (V2Frame::Telemetry(_) | V2Frame::GuardedTelemetry(_)) => {
                let mut state = self.state.lock().await;
                self.record_v2_telemetry_state(&mut state, frame)
            }
            frame @ (V2Frame::Ack(_) | V2Frame::Capabilities(_)) => {
                let mut pending = self.pending_protocol_frames.lock().await;
                if pending.len() >= MAX_PENDING_PROTOCOL_FRAMES {
                    return Err(RobotError::InvalidProtocol(
                        "deferred V2 protocol frame queue is full".to_string(),
                    ));
                }
                pending.push_back(frame);
                Err(RobotError::InvalidProtocol(
                    "V2 protocol response deferred to its controller exchange".to_string(),
                ))
            }
        }
    }

    /// Negotiate protocol V2 capabilities once for the current device session.
    ///
    /// The handshake is request/response based on the existing `Device` trait;
    /// no transport-specific path or durable telemetry store is introduced.
    pub async fn negotiate_capabilities(&self) -> Result<RobotDeviceCapabilities, RobotError> {
        if self.options.protocol_mode == RobotProtocolMode::V1 {
            return Err(RobotError::GuardedRequiresV2);
        }

        let request = serde_json::to_vec(&RobotCapabilitiesRequest {
            message_type: "capabilities_request",
            protocol_version: ROBOT_PROTOCOL_V2,
        })?;
        let (frame, telemetry_frames) = self
            .exchange_v2(request, V2ExpectedFrame::Capabilities, None)
            .await?;
        let V2Frame::Capabilities(capabilities) = frame else {
            return Err(RobotError::InvalidProtocol(
                "capability exchange returned a non-capability frame".to_string(),
            ));
        };

        if self.options.assurance_mode == RobotAssuranceMode::Guarded
            && !capabilities.supports_guarded_motion()
        {
            return Err(RobotError::UnsupportedCapability(
                "protocol V2 ACK, deduplication, deadline, protective-stop ACK, and enriched telemetry are required"
                    .to_string(),
            ));
        }

        let mut state = self.state.lock().await;
        let session_changed = state
            .capabilities
            .as_ref()
            .is_some_and(|previous| previous.session_id != capabilities.session_id);
        if session_changed {
            // Telemetry sequence and freshness are scoped to one device boot
            // session. Retaining the previous session's high-water mark would
            // reject every valid low-sequence frame after a device restart.
            state.telemetry_at = None;
            state.telemetry = None;
            state.telemetry_sequence = None;
            state.last_command_sequence = None;
            state.next_command_sequence = 0;
            state.recent_command_ids.clear();
            state.guarded_telemetry = None;
            state.last_ack_stage = None;
        }
        state.capabilities = Some(capabilities.clone());
        let negotiated = if capabilities.protocol_version >= 2 {
            RobotProtocolMode::V2
        } else {
            RobotProtocolMode::V1
        };
        let mut negotiated_guard = match self.negotiated_protocol.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *negotiated_guard = Some(negotiated);
        for telemetry in telemetry_frames {
            self.record_v2_telemetry_state(&mut state, telemetry)?;
        }
        Ok(capabilities)
    }

    /// Return the current capability snapshot without performing I/O.
    pub async fn capabilities(&self) -> Option<RobotDeviceCapabilities> {
        self.state.lock().await.capabilities.clone()
    }

    /// Return bounded diagnostics for operator and projection layers.
    pub async fn diagnostics(&self) -> RobotControllerDiagnostics {
        let state = self.state.lock().await;
        let connected = self.device.is_connected();
        let telemetry_fresh = state
            .telemetry_at
            .is_some_and(|at| at.elapsed() <= self.limits.telemetry_timeout);
        RobotControllerDiagnostics {
            assurance_mode: self.options.assurance_mode,
            protocol_mode: self.protocol_mode(),
            operating_state: self.operating_state(&state, connected, telemetry_fresh),
            capabilities_ready: state
                .capabilities
                .as_ref()
                .is_some_and(RobotDeviceCapabilities::supports_guarded_motion),
            telemetry_sequence: state.telemetry_sequence,
            last_command_sequence: state.last_command_sequence,
            command_attempts: state.command_attempts,
            duplicate_commands_rejected: state.duplicate_commands_rejected,
            protocol_rejections: state.protocol_rejections,
            last_ack_stage: state.last_ack_stage,
        }
    }

    pub async fn acquire_lease(&self, owner: &str) -> Result<(), RobotError> {
        let mut state = self.state.lock().await;
        let now = Instant::now();
        if let (Some(current), Some(expires)) = (&state.owner, state.lease_until)
            && expires > now
            && current != owner
        {
            return Err(RobotError::LeaseDenied);
        }
        state.owner = Some(owner.to_string());
        state.lease_until = Some(now + self.limits.lease_duration);
        state.lease_epoch = state.lease_epoch.wrapping_add(1).max(1);
        Ok(())
    }

    pub async fn execute(&self, owner: &str, command: RobotCommand) -> Result<(), RobotError> {
        if self.options.assurance_mode == RobotAssuranceMode::Guarded
            || self.options.protocol_mode == RobotProtocolMode::V2
        {
            // A V2-selected device must never receive a legacy V1 command.
            // Callers must use the ACKed envelope path so the selected wire
            // protocol is unambiguous.
            return Err(RobotError::GuardedRequiresV2);
        }
        if let RobotCommand::Motion {
            linear_mm_s,
            angular_mdeg_s,
            duration_ms,
        } = &command
        {
            self.validate_motion(*linear_mm_s, *angular_mdeg_s, *duration_ms)?;
        }

        // The write lock covers both the final safety check and transport I/O.
        // This creates one total order: if E-stop wins the lock, an older motion
        // is re-checked and rejected; if motion wins, E-stop is the next write.
        let _write_guard = self.write_lock.lock().await;
        let mut state = self.state.lock().await;
        match command {
            RobotCommand::EmergencyStop => {
                state.emergency_stopped = true;
                state.owner = None;
                state.lease_until = None;
                state.pending_safety_command = Some(RobotCommand::EmergencyStop);
                self.write_command(&RobotCommand::EmergencyStop).await?;
                state.pending_safety_command = None;
                state.motion_deadline = None;
                Ok(())
            }
            RobotCommand::Stop => {
                state.owner = None;
                state.lease_until = None;
                state.pending_safety_command = Some(RobotCommand::Stop);
                self.write_command(&RobotCommand::Stop).await?;
                state.pending_safety_command = None;
                state.motion_deadline = None;
                state.safety_stop_latched = true;
                Ok(())
            }
            RobotCommand::Motion {
                linear_mm_s,
                angular_mdeg_s,
                duration_ms,
            } => {
                if state.emergency_stopped {
                    return Err(RobotError::EmergencyStopped);
                }
                if state.safety_stop_latched {
                    return Err(RobotError::SafetyStopLatched);
                }
                if state.pending_safety_command.is_some() {
                    return Err(RobotError::SafetyStopPending);
                }
                let now = Instant::now();
                if state
                    .telemetry_at
                    .is_none_or(|at| now.duration_since(at) > self.limits.telemetry_timeout)
                {
                    return Err(RobotError::TelemetryStale);
                }
                let Some(lease_until) = state.lease_until else {
                    return Err(RobotError::LeaseDenied);
                };
                if state.owner.as_deref() != Some(owner) || lease_until <= now {
                    return Err(RobotError::LeaseDenied);
                }

                let command = RobotCommand::Motion {
                    linear_mm_s,
                    angular_mdeg_s,
                    duration_ms,
                };
                let motion_deadline = std::cmp::min(
                    now + Duration::from_millis(u64::from(duration_ms)),
                    lease_until,
                );
                self.write_command(&command).await?;
                state.motion_deadline = Some(motion_deadline);

                // A slow transport may consume the entire command lease. Do not
                // return while an already-expired motion remains unbounded.
                if motion_deadline <= Instant::now() {
                    state.pending_safety_command = Some(RobotCommand::Stop);
                    self.write_command(&RobotCommand::Stop).await?;
                    state.pending_safety_command = None;
                    state.motion_deadline = None;
                    state.owner = None;
                    state.lease_until = None;
                    state.safety_stop_latched = true;
                }
                Ok(())
            }
        }
    }

    /// Execute a protocol V2 command and wait for the device ACK.
    ///
    /// The envelope is sent exactly once. Once a command crosses the transport
    /// boundary its sequence and ID are consumed even if the ACK is lost, so a
    /// caller cannot accidentally replay a non-idempotent motion command.
    pub async fn execute_v2(
        &self,
        owner: &str,
        envelope: RobotCommandEnvelope,
    ) -> Result<RobotAck, RobotError> {
        envelope.validate()?;
        if envelope.deadline_ms > u64::from(self.options.safety_envelope.max_command_age_ms) {
            return Err(RobotError::InvalidEnvelope(
                "command deadline exceeds the configured safety envelope".to_string(),
            ));
        }
        if self.options.protocol_mode == RobotProtocolMode::V1 {
            return Err(RobotError::GuardedRequiresV2);
        }
        if let RobotCommand::Motion {
            linear_mm_s,
            angular_mdeg_s,
            duration_ms,
        } = &envelope.payload
        {
            self.validate_motion(*linear_mm_s, *angular_mdeg_s, *duration_ms)?;
        }
        // Serialization is deterministic and bounded by the envelope fields;
        // perform it before changing the in-memory command/recovery state.
        let encoded_envelope = serde_json::to_vec(&envelope)?;

        let _write_guard = self.write_lock.lock().await;
        let mut state = self.state.lock().await;
        let capabilities = state.capabilities.clone().ok_or_else(|| {
            RobotError::UnsupportedCapability(
                "protocol V2 capability handshake is required".to_string(),
            )
        })?;
        if capabilities.protocol_version < ROBOT_PROTOCOL_V2
            || !capabilities.supports_ack
            || !capabilities.supports_deduplication
            || !capabilities.supports_sequence_rejection
            || !capabilities.supports_deadline
        {
            return Err(RobotError::UnsupportedCapability(
                "device does not provide the required V2 command guarantees".to_string(),
            ));
        }
        if envelope.device_session_id != capabilities.session_id {
            return Err(RobotError::InvalidEnvelope(
                "command session does not match the negotiated device session".to_string(),
            ));
        }
        if state
            .recent_command_ids
            .iter()
            .any(|command_id| command_id == &envelope.command_id)
        {
            state.duplicate_commands_rejected = state.duplicate_commands_rejected.saturating_add(1);
            return Err(RobotError::InvalidProtocol(
                "duplicate command_id in the bounded replay window".to_string(),
            ));
        }
        if state
            .last_command_sequence
            .is_some_and(|sequence| envelope.sequence <= sequence)
        {
            state.protocol_rejections = state.protocol_rejections.saturating_add(1);
            return Err(RobotError::InvalidProtocol(
                "command sequence is not newer than the last accepted sequence".to_string(),
            ));
        }
        if envelope.lease_epoch != state.lease_epoch {
            state.protocol_rejections = state.protocol_rejections.saturating_add(1);
            return Err(RobotError::InvalidEnvelope(
                "command lease epoch is stale".to_string(),
            ));
        }

        let command = envelope.payload.clone();
        match &command {
            RobotCommand::Motion { duration_ms, .. } => {
                if state.recovery_required {
                    return Err(RobotError::ActionRejected(
                        "an earlier command has an uncertain device outcome; operator recovery is required"
                            .to_string(),
                    ));
                }
                if state.emergency_stopped {
                    return Err(RobotError::EmergencyStopped);
                }
                if state.safety_stop_latched {
                    return Err(RobotError::SafetyStopLatched);
                }
                if state.pending_safety_command.is_some() {
                    return Err(RobotError::SafetyStopPending);
                }
                if self.options.assurance_mode == RobotAssuranceMode::Guarded {
                    if !capabilities.supports_guarded_motion() {
                        return Err(RobotError::UnsupportedCapability(
                            "guarded motion capabilities are incomplete".to_string(),
                        ));
                    }
                    self.validate_guarded_motion(&state, &capabilities, &command)?;
                }
                let now = Instant::now();
                let telemetry_stale = state
                    .telemetry_at
                    .is_none_or(|at| now.duration_since(at) > self.limits.telemetry_timeout);
                if telemetry_stale {
                    return Err(RobotError::TelemetryStale);
                }
                let Some(lease_until) = state.lease_until else {
                    return Err(RobotError::LeaseDenied);
                };
                if state.owner.as_deref() != Some(owner) || lease_until <= now {
                    return Err(RobotError::LeaseDenied);
                }
                state.motion_deadline = Some(std::cmp::min(
                    now + Duration::from_millis(u64::from(*duration_ms)),
                    lease_until,
                ));
            }
            RobotCommand::Stop => {
                if self.options.assurance_mode == RobotAssuranceMode::Guarded
                    && !capabilities.supports_protective_stop_ack
                {
                    return Err(RobotError::UnsupportedCapability(
                        "guarded mode requires protective-stop ACK".to_string(),
                    ));
                }
                state.owner = None;
                state.lease_until = None;
                state.pending_safety_command = Some(RobotCommand::Stop);
            }
            RobotCommand::EmergencyStop => {
                state.emergency_stopped = true;
                state.owner = None;
                state.lease_until = None;
                state.pending_safety_command = Some(RobotCommand::EmergencyStop);
            }
        }

        state.command_attempts = state.command_attempts.saturating_add(1);
        state.last_command_sequence = Some(envelope.sequence);
        state.next_command_sequence = state.next_command_sequence.max(envelope.sequence);
        state
            .recent_command_ids
            .push_back(envelope.command_id.clone());
        if state.recent_command_ids.len() > MAX_RECENT_COMMAND_IDS {
            let _ = state.recent_command_ids.pop_front();
        }

        let exchange_result = self
            .exchange_v2(
                encoded_envelope,
                V2ExpectedFrame::Ack,
                Some((
                    &envelope.command_id,
                    &envelope.device_session_id,
                    envelope.sequence,
                )),
            )
            .await;
        let (frame, telemetry_frames) = match exchange_result {
            Ok(result) => result,
            Err(error) => {
                // A write may have reached the device even when the response
                // is lost or malformed. Retain the motion deadline/pending
                // safety command and require explicit operator recovery.
                state.recovery_required = true;
                return Err(error);
            }
        };
        for telemetry in telemetry_frames {
            if let Err(error) = self.record_v2_telemetry_state(&mut state, telemetry) {
                state.recovery_required = true;
                return Err(error);
            }
        }
        let V2Frame::Ack(ack) = frame else {
            state.recovery_required = true;
            return Err(RobotError::InvalidProtocol(
                "command exchange returned a non-ACK frame".to_string(),
            ));
        };
        if let Err(error) = ack.validate_for(&envelope) {
            state.protocol_rejections = state.protocol_rejections.saturating_add(1);
            state.recovery_required = true;
            return Err(error);
        }
        state.last_ack_stage = Some(ack.stage);
        if matches!(ack.stage, RobotAckStage::Rejected) {
            state.protocol_rejections = state.protocol_rejections.saturating_add(1);
            match command {
                RobotCommand::Motion { .. } => {
                    // A matching Rejected ACK proves this motion was not
                    // applied, so its provisional deadline can be cleared.
                    state.motion_deadline = None;
                }
                RobotCommand::Stop | RobotCommand::EmergencyStop => {
                    // Rejection is not a SafeState proof. Preserve the pending
                    // safety fact and require operator recovery instead of
                    // allowing diagnostics to fall back to Ready.
                    state.recovery_required = true;
                }
            }
            return Err(RobotError::CommandRejected(
                ack.error_code
                    .clone()
                    .unwrap_or_else(|| "device rejected command".to_string()),
            ));
        }

        let expected_stage = match &command {
            RobotCommand::Motion { .. } => RobotAckStage::Applied,
            RobotCommand::Stop | RobotCommand::EmergencyStop => RobotAckStage::SafeState,
        };
        if ack.stage != expected_stage {
            state.recovery_required = true;
            return Err(RobotError::InvalidProtocol(format!(
                "ack stage {:?} does not prove {:?}",
                ack.stage, expected_stage
            )));
        }

        match command {
            RobotCommand::Motion { duration_ms, .. } => {
                let now = Instant::now();
                let lease_until = state.lease_until.unwrap_or(now);
                state.motion_deadline = Some(std::cmp::min(
                    now + Duration::from_millis(u64::from(duration_ms)),
                    lease_until,
                ));
            }
            RobotCommand::Stop => {
                state.pending_safety_command = None;
                state.motion_deadline = None;
                state.safety_stop_latched = true;
            }
            RobotCommand::EmergencyStop => {
                state.pending_safety_command = None;
                state.motion_deadline = None;
                state.safety_stop_latched = true;
                state.emergency_stopped = true;
            }
        }
        Ok(ack)
    }

    /// Return the monotonically increasing lease epoch for envelope creation.
    pub async fn lease_epoch(&self) -> u64 {
        self.state.lock().await.lease_epoch
    }

    /// Allocate the next controller-owned V2 sequence and return the current
    /// device/session fencing context.
    ///
    /// This does not require an active lease so a trusted stop or emergency
    /// action can still be constructed after lease expiry. Motion ownership
    /// and lease validity remain enforced by [`Self::execute_v2`]. The command
    /// sequence is reserved under the same lock used by command execution and
    /// disconnect, so concurrent callers receive distinct strictly increasing
    /// values without a request-keyed map.
    pub async fn allocate_v2_command_context(&self) -> Result<RobotV2CommandContext, RobotError> {
        if self.options.protocol_mode == RobotProtocolMode::V1 {
            return Err(RobotError::GuardedRequiresV2);
        }
        let max_deadline_ms = u64::from(self.options.safety_envelope.max_command_age_ms)
            .min(MAX_PROTOCOL_DEADLINE_MS);
        if max_deadline_ms == 0 {
            return Err(RobotError::InvalidConfig(
                "V2 command deadline must be positive".to_string(),
            ));
        }

        let _write_guard = self.write_lock.lock().await;
        let mut state = self.state.lock().await;
        if !self.device.is_connected() {
            return Err(RobotError::Device(DeviceError::NotConnected));
        }
        let capabilities = state.capabilities.as_ref().ok_or_else(|| {
            RobotError::UnsupportedCapability(
                "protocol V2 capability handshake is required before allocating a command context"
                    .to_string(),
            )
        })?;
        if capabilities.protocol_version < ROBOT_PROTOCOL_V2
            || !capabilities.supports_ack
            || !capabilities.supports_deduplication
            || !capabilities.supports_sequence_rejection
            || !capabilities.supports_deadline
        {
            return Err(RobotError::UnsupportedCapability(
                "device does not provide the required V2 command guarantees".to_string(),
            ));
        }
        let device_session_id = capabilities.session_id.clone();
        let sequence = state.next_command_sequence.checked_add(1).ok_or_else(|| {
            RobotError::InvalidConfig("V2 command sequence space is exhausted".to_string())
        })?;
        state.next_command_sequence = sequence;
        Ok(RobotV2CommandContext {
            device_session_id,
            lease_epoch: state.lease_epoch,
            sequence,
            max_deadline_ms,
        })
    }

    /// Explicitly re-arm after a protective stop.
    pub async fn reset_safety_stop(&self) -> Result<(), RobotError> {
        let mut state = self.state.lock().await;
        if state.emergency_stopped {
            return Err(RobotError::EmergencyStopped);
        }
        if state.pending_safety_command.is_some() || state.motion_deadline.is_some() {
            return Err(RobotError::SafetyStopPending);
        }
        if state
            .telemetry_at
            .is_none_or(|at| at.elapsed() > self.limits.telemetry_timeout)
        {
            return Err(RobotError::TelemetryStale);
        }
        if state.telemetry.as_ref().is_some_and(|telemetry| {
            matches!(
                &telemetry.mode,
                RobotMode::Fault | RobotMode::EmergencyStopped
            )
        }) {
            return Err(RobotError::EmergencyStopped);
        }
        if self.options.assurance_mode == RobotAssuranceMode::Guarded {
            let capabilities = state.capabilities.as_ref().ok_or_else(|| {
                RobotError::UnsupportedCapability(
                    "guarded mode requires a completed capability handshake".to_string(),
                )
            })?;
            if !capabilities.supports_guarded_motion() {
                return Err(RobotError::UnsupportedCapability(
                    "guarded mode capabilities are incomplete".to_string(),
                ));
            }
            let guarded = state
                .guarded_telemetry
                .as_ref()
                .ok_or(RobotError::GuardedTelemetryIncomplete)?;
            if guarded.device_session_id != capabilities.session_id {
                return Err(RobotError::GuardedTelemetryIncomplete);
            }
        }
        state.safety_stop_latched = false;
        Ok(())
    }

    /// Deliver a pending safety command or stop once after a safety deadline.
    pub async fn enforce_watchdog(&self) -> Result<bool, RobotError> {
        let _write_guard = self.write_lock.lock().await;
        let mut state = self.state.lock().await;
        let now = Instant::now();
        let telemetry_stale = state
            .telemetry_at
            .is_none_or(|at| now.duration_since(at) > self.limits.telemetry_timeout);
        let motion_expired = state
            .motion_deadline
            .is_some_and(|deadline| deadline <= now);
        let lease_expired_while_moving = state.motion_deadline.is_some()
            && state.lease_until.is_none_or(|expires| expires <= now);

        let command = if let Some(command) = state.pending_safety_command.clone() {
            Some(command)
        } else if (telemetry_stale || motion_expired || lease_expired_while_moving)
            && !state.safety_stop_latched
        {
            state.pending_safety_command = Some(RobotCommand::Stop);
            Some(RobotCommand::Stop)
        } else {
            None
        };

        let Some(command) = command else {
            return Ok(false);
        };
        if self.options.assurance_mode == RobotAssuranceMode::Guarded
            || self.options.protocol_mode == RobotProtocolMode::V2
        {
            // Never downgrade a V2-selected device (or Guarded safety action)
            // to a V1 raw write. The caller must provide a V2 envelope and
            // obtain a SafeState ACK.
            return Err(RobotError::GuardedRequiresV2);
        }
        state.owner = None;
        state.lease_until = None;
        self.write_command(&command).await?;
        state.pending_safety_command = None;
        state.motion_deadline = None;
        state.safety_stop_latched = true;
        if matches!(command, RobotCommand::EmergencyStop) {
            state.emergency_stopped = true;
        }
        Ok(true)
    }

    pub async fn telemetry_is_fresh(&self) -> bool {
        self.state
            .lock()
            .await
            .telemetry_at
            .is_some_and(|at| at.elapsed() <= self.limits.telemetry_timeout)
    }

    pub async fn status(&self) -> RobotStatus {
        let state = self.state.lock().await;
        let now = Instant::now();
        let telemetry_fresh = state
            .telemetry_at
            .is_some_and(|at| at.elapsed() <= self.limits.telemetry_timeout);
        RobotStatus {
            connected: self.device.is_connected(),
            telemetry_fresh,
            emergency_stopped: state.emergency_stopped,
            safety_stop_latched: state.safety_stop_latched,
            stop_pending: state.pending_safety_command.is_some(),
            lease_active: state.owner.is_some()
                && state.lease_until.is_some_and(|expires| expires > now),
            telemetry: state.telemetry.clone(),
            assurance_mode: self.options.assurance_mode,
            protocol_mode: self.protocol_mode(),
            operating_state: self.operating_state(
                &state,
                self.device.is_connected(),
                telemetry_fresh,
            ),
            capabilities_ready: state
                .capabilities
                .as_ref()
                .is_some_and(RobotDeviceCapabilities::supports_guarded_motion),
        }
    }

    /// Close the underlying transport after callers have drained command use.
    pub async fn disconnect(&self) -> Result<(), RobotError> {
        let _write_guard = self.write_lock.lock().await;
        self.device.disconnect().await?;
        let mut state = self.state.lock().await;
        state.owner = None;
        state.lease_until = None;
        state.motion_deadline = None;
        state.capabilities = None;
        state.guarded_telemetry = None;
        state.last_command_sequence = None;
        state.next_command_sequence = 0;
        state.recent_command_ids.clear();
        state.last_ack_stage = None;
        {
            let mut negotiated_guard = match self.negotiated_protocol.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *negotiated_guard = None;
        }
        self.pending_protocol_frames.lock().await.clear();
        Ok(())
    }

    fn operating_state(
        &self,
        state: &RobotState,
        connected: bool,
        telemetry_fresh: bool,
    ) -> RobotOperatingState {
        if state.recovery_required {
            return RobotOperatingState::RecoveryRequired;
        }
        if !connected {
            return RobotOperatingState::Disconnected;
        }
        if state.emergency_stopped {
            return RobotOperatingState::EmergencyStopped;
        }
        if state.safety_stop_latched || state.pending_safety_command.is_some() {
            return RobotOperatingState::ProtectiveStopped;
        }
        if state
            .motion_deadline
            .is_some_and(|deadline| deadline > Instant::now())
        {
            return RobotOperatingState::Executing;
        }
        if state.owner.is_some()
            && state
                .lease_until
                .is_some_and(|expires| expires > Instant::now())
        {
            return RobotOperatingState::Armed;
        }
        if telemetry_fresh {
            RobotOperatingState::Ready
        } else {
            RobotOperatingState::SafeStopped
        }
    }

    fn validate_guarded_motion(
        &self,
        state: &RobotState,
        capabilities: &RobotDeviceCapabilities,
        command: &RobotCommand,
    ) -> Result<(), RobotError> {
        self.options
            .safety_envelope
            .validate_against(&self.limits)?;
        let max_acceleration = self
            .options
            .safety_envelope
            .max_acceleration_mm_s2
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "guarded mode requires an explicit acceleration limit".to_string(),
                )
            })?;
        let max_deceleration = self
            .options
            .safety_envelope
            .max_deceleration_mm_s2
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "guarded mode requires an explicit deceleration limit".to_string(),
                )
            })?;
        let max_jerk = self.options.safety_envelope.max_jerk_mm_s3.ok_or_else(|| {
            RobotError::InvalidConfig("guarded mode requires an explicit jerk limit".to_string())
        })?;
        let min_clearance = self
            .options
            .safety_envelope
            .min_clearance_mm
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "guarded mode requires an explicit minimum clearance".to_string(),
                )
            })?;
        let safety_margin = self
            .options
            .safety_envelope
            .safety_margin_mm
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "guarded mode requires an explicit safety margin".to_string(),
                )
            })?;
        let max_telemetry_age_ms = self
            .options
            .safety_envelope
            .max_telemetry_age_ms
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "guarded mode requires an explicit telemetry age limit".to_string(),
                )
            })?;
        let max_device_timestamp_age_ms = self
            .options
            .safety_envelope
            .max_device_timestamp_age_ms
            .ok_or_else(|| {
                RobotError::InvalidConfig(
                    "guarded mode requires an explicit device timestamp age limit".to_string(),
                )
            })?;
        let guarded = state
            .guarded_telemetry
            .as_ref()
            .ok_or(RobotError::GuardedTelemetryIncomplete)?;
        if guarded.device_session_id != capabilities.session_id {
            return Err(RobotError::GuardedTelemetryIncomplete);
        }
        if matches!(
            &guarded.telemetry.mode,
            RobotMode::Fault | RobotMode::EmergencyStopped
        ) || guarded.telemetry.emergency_stop
        {
            return Err(RobotError::EmergencyStopped);
        }
        if guarded.device_timestamp_ms == 0 {
            return Err(RobotError::GuardedTelemetryIncomplete);
        }
        let receive_age_ms = state
            .telemetry_at
            .ok_or(RobotError::GuardedTelemetryIncomplete)?
            .elapsed()
            .as_millis();
        // Device timestamps are intentionally not compared with the host wall
        // clock: absent a trusted synchronization contract, receive age is
        // the only sound freshness signal.  The device timestamp is checked
        // for non-zero monotonic integrity when telemetry is recorded.
        let allowed_age_ms = u128::from(max_telemetry_age_ms.min(max_device_timestamp_age_ms));
        if receive_age_ms > allowed_age_ms {
            return Err(RobotError::TelemetryStale);
        }
        let required_clearance = min_clearance.checked_add(safety_margin).ok_or_else(|| {
            RobotError::InvalidConfig(
                "guarded clearance and safety margin overflow the bounded envelope".to_string(),
            )
        })?;
        if guarded.clearance_mm < required_clearance {
            return Err(RobotError::ActionRejected(
                "current clearance is below the minimum clearance plus safety margin".to_string(),
            ));
        }
        if i64::from(guarded.actual_linear_mm_s).abs()
            > i64::from(self.options.safety_envelope.max_linear_mm_s)
            || i64::from(guarded.actual_angular_mdeg_s).abs()
                > i64::from(self.options.safety_envelope.max_angular_mdeg_s)
        {
            return Err(RobotError::ActionRejected(
                "actual velocity is outside the safety envelope".to_string(),
            ));
        }
        let RobotCommand::Motion {
            linear_mm_s,
            duration_ms,
            ..
        } = command
        else {
            return Ok(());
        };
        if *duration_ms > self.options.safety_envelope.max_motion_duration_ms {
            return Err(RobotError::MotionOutOfRange);
        }

        // With no acceleration telemetry, conservatively assume current
        // acceleration is zero and bound the requested velocity delta over
        // the command duration.  All arithmetic is widened before division
        // so malformed values cannot wrap into an accepted action.
        let velocity_delta = i128::from(*linear_mm_s)
            .saturating_sub(i128::from(guarded.actual_linear_mm_s))
            .unsigned_abs();
        let duration_ms = u128::from(*duration_ms).max(1);
        let required_acceleration = (velocity_delta
            .saturating_mul(1_000)
            .saturating_add(duration_ms - 1))
            / duration_ms;
        if required_acceleration > u128::from(max_acceleration) {
            return Err(RobotError::ActionRejected(
                "requested acceleration exceeds the safety envelope".to_string(),
            ));
        }
        let required_jerk = required_acceleration
            .saturating_mul(1_000)
            .saturating_add(duration_ms - 1)
            / duration_ms;
        if required_jerk > u128::from(max_jerk) {
            return Err(RobotError::ActionRejected(
                "requested jerk exceeds the safety envelope".to_string(),
            ));
        }
        let speed = i64::from(guarded.actual_linear_mm_s).abs();
        let deceleration = i64::from(max_deceleration);
        let denominator = deceleration.saturating_mul(2);
        let braking_distance = speed
            .saturating_mul(speed)
            .saturating_add(denominator.saturating_sub(1))
            / denominator;
        let required_stopping_clearance =
            braking_distance.saturating_add(i64::from(required_clearance));
        if required_stopping_clearance > i64::from(guarded.clearance_mm) {
            return Err(RobotError::ActionRejected(
                "available clearance is smaller than braking distance plus the configured clearance margin"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn validate_motion(
        &self,
        linear_mm_s: i32,
        angular_mdeg_s: i32,
        duration_ms: u32,
    ) -> Result<(), RobotError> {
        if duration_ms == 0
            || i64::from(linear_mm_s).abs() > i64::from(self.limits.max_linear_mm_s)
            || i64::from(angular_mdeg_s).abs() > i64::from(self.limits.max_angular_mdeg_s)
            || Duration::from_millis(u64::from(duration_ms)) > self.limits.max_motion_duration
        {
            return Err(RobotError::MotionOutOfRange);
        }
        Ok(())
    }

    async fn write_command(&self, command: &RobotCommand) -> Result<(), RobotError> {
        self.device
            .write(
                &DeviceMessage::tx(serde_json::to_vec(command)?),
                self.limits.command_timeout,
            )
            .await?;
        Ok(())
    }
}
