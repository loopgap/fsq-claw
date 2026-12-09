//! Policy-gated robot control tool.

use std::sync::Arc;

use async_trait::async_trait;
use claw_api::{
    ClawError, Result, Tool, ToolCompletionEvidence, ToolExecutionContext, ToolOutput,
    ToolPolicyHint, ToolRecoveryCapabilities, ToolRisk, ToolSemantics,
};
use claw_device_bridge::{
    RobotAckStage, RobotAssuranceMode, RobotCommand, RobotCommandEnvelope, RobotController,
    RobotProtocolMode,
};
use serde_json::Value;
use tokio::sync::Mutex;

pub struct RobotTool {
    controller: Arc<RobotController>,
    fallback_owner: String,
    robot_id: Option<String>,
    /// Keep context allocation and V2 exchange in sequence order. The bridge
    /// owns the sequence counter; this bounded lock prevents two tool calls
    /// from reserving adjacent sequences and sending them out of order.
    v2_command_lock: Mutex<()>,
}

impl RobotTool {
    #[must_use]
    pub fn new(controller: Arc<RobotController>, owner: impl Into<String>) -> Self {
        Self {
            controller,
            fallback_owner: owner.into(),
            robot_id: None,
            v2_command_lock: Mutex::new(()),
        }
    }

    /// Bind the tool to a stable physical identity registered by the host.
    ///
    /// # Errors
    /// Returns an error when the identity is empty, malformed, or too long.
    pub fn with_host_binding(
        controller: Arc<RobotController>,
        owner: impl Into<String>,
        robot_id: String,
    ) -> Result<Self> {
        Self::validate_host_robot_id(&robot_id)?;
        Ok(Self {
            robot_id: Some(robot_id),
            ..Self::new(controller, owner)
        })
    }

    /// Validate a host-registered identity before opening a device connection.
    ///
    /// # Errors
    /// Returns an error when the identity is empty, malformed, or too long.
    pub fn validate_host_robot_id(robot_id: &str) -> Result<()> {
        if robot_id.is_empty()
            || robot_id.len() > 128
            || robot_id.trim() != robot_id
            || robot_id.chars().any(char::is_control)
        {
            return Err(ClawError::Tool("invalid host robot identity".to_string()));
        }
        Ok(())
    }

    fn action(arguments: &Value) -> Result<&str> {
        arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ClawError::Tool("missing robot action".to_string()))
    }

    fn i32_arg(arguments: &Value, name: &str) -> Result<i32> {
        arguments
            .get(name)
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| ClawError::Tool(format!("missing or invalid {name}")))
    }

    fn u32_arg(arguments: &Value, name: &str) -> Result<u32> {
        arguments
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| ClawError::Tool(format!("missing or invalid {name}")))
    }

    async fn execute_state_change(
        &self,
        command: RobotCommand,
        owner: &str,
        context: Option<&ToolExecutionContext>,
    ) -> Result<Option<RobotAckStage>> {
        if self.controller.assurance_mode() == RobotAssuranceMode::Guarded
            || self.controller.protocol_mode() == RobotProtocolMode::V2
        {
            let context = context.ok_or_else(|| {
                ClawError::Tool(
                    "V2/Guarded robot execution requires a trusted runtime snapshot fingerprint"
                        .to_string(),
                )
            })?;
            let snapshot_fingerprint = context
                .snapshot_fingerprint
                .as_deref()
                .filter(|fingerprint| !fingerprint.is_empty())
                .ok_or_else(|| {
                    ClawError::Tool(
                        "V2/Guarded robot execution requires a trusted runtime snapshot fingerprint"
                            .to_string(),
                    )
                })?;
            let action_fingerprint = context
                .action_fingerprint
                .as_deref()
                .filter(|fingerprint| !fingerprint.is_empty())
                .ok_or_else(|| {
                    ClawError::Tool(
                        "V2/Guarded robot execution requires a trusted action fingerprint"
                            .to_string(),
                    )
                })?;
            // The controller owns session fencing, lease epoch, deadline and
            // strict sequence allocation. Do not derive any of those values
            // from model input or wall-clock time.
            let _v2_guard = self.v2_command_lock.lock().await;
            let command_context = self
                .controller
                .allocate_v2_command_context()
                .await
                .map_err(|error| ClawError::Tool(error.to_string()))?;
            let envelope = RobotCommandEnvelope::new(
                context.action_id.clone(),
                command_context.device_session_id,
                command_context.lease_epoch,
                command_context.sequence,
                command_context.max_deadline_ms,
                action_fingerprint,
                snapshot_fingerprint,
                command,
            );
            let ack = self
                .controller
                .execute_v2(owner, envelope)
                .await
                .map_err(|error| ClawError::Tool(error.to_string()))?;
            Ok(Some(ack.stage))
        } else {
            self.controller
                .execute(owner, command)
                .await
                .map_err(|error| ClawError::Tool(error.to_string()))?;
            Ok(None)
        }
    }

    async fn execute_for_owner(
        &self,
        arguments: Value,
        owner: &str,
        context: Option<&ToolExecutionContext>,
    ) -> Result<String> {
        let action = Self::action(&arguments)?;
        match action {
            "status" => {
                return serde_json::to_string(&self.controller.status().await)
                    .map_err(|error| ClawError::Tool(error.to_string()));
            }
            "observe" => {
                let telemetry = self
                    .controller
                    .poll_telemetry()
                    .await
                    .map_err(|error| ClawError::Tool(error.to_string()))?;
                return serde_json::to_string(&telemetry)
                    .map_err(|error| ClawError::Tool(error.to_string()));
            }
            "acquire" => self
                .controller
                .acquire_lease(owner)
                .await
                .map_err(|error| ClawError::Tool(error.to_string()))?,
            "motion" => {
                let command = RobotCommand::motion(
                    Self::i32_arg(&arguments, "linear_mm_s")?,
                    Self::i32_arg(&arguments, "angular_mdeg_s")?,
                    Self::u32_arg(&arguments, "duration_ms")?,
                );
                let ack_stage = self.execute_state_change(command, owner, context).await?;
                return Ok(self.action_output(action, ack_stage).await);
            }
            "stop" => {
                let ack_stage = self
                    .execute_state_change(RobotCommand::Stop, owner, context)
                    .await?;
                return Ok(self.action_output(action, ack_stage).await);
            }
            "emergency_stop" => {
                let ack_stage = self
                    .execute_state_change(RobotCommand::EmergencyStop, owner, context)
                    .await?;
                return Ok(self.action_output(action, ack_stage).await);
            }
            _ => return Err(ClawError::Tool(format!("unknown robot action: {action}"))),
        }
        Ok(self.action_output(action, None).await)
    }

    /// Build a truthful result for a state-changing robot action.
    ///
    /// Legacy writes expose only host transport completion. V2 output is
    /// emitted from the terminal device ACK, so an `Applied`/`SafeState`
    /// status is never reported before the device proves it.
    ///
    /// Every action ends with a bounded controller snapshot so the next model
    /// turn reads the resulting world state instead of relying on its own
    /// memory of whether it last polled `status`/`observe`. The snapshot is a
    /// decoded-frame projection owned by the controller; nothing is synthesized.
    async fn action_output(&self, action: &str, ack_stage: Option<RobotAckStage>) -> String {
        let post_action_state = self.controller.status().await;
        if let Some(stage) = ack_stage {
            let stage = serde_json::to_value(stage).unwrap_or(Value::String("unknown".into()));
            if matches!(action, "stop" | "emergency_stop") {
                return serde_json::json!({
                    "ok": true,
                    "action": action,
                    "request_status": "request_sent",
                    "request_transport": "host_write_succeeded",
                    "application_status": "safe_state",
                    "safe_state": "confirmed",
                    "safe_state_confirmed": true,
                    "safe_state_confirmation_source": "device_ack",
                    "ack_stage": stage,
                    "post_action_state": &post_action_state
                })
                .to_string();
            }
            return serde_json::json!({
                "ok": true,
                "action": action,
                "application_status": "applied",
                "ack_stage": stage,
                "post_action_state": &post_action_state
            })
            .to_string();
        }
        if matches!(action, "stop" | "emergency_stop") {
            serde_json::json!({
                "ok": true,
                "action": action,
                "request_status": "request_sent",
                "request_transport": "host_write_succeeded",
                "application_status": "unconfirmed",
                "safe_state": "unconfirmed",
                "safe_state_confirmed": false,
                "safe_state_confirmation_source": "device_ack_unavailable",
                "post_action_state": &post_action_state
            })
            .to_string()
        } else {
            serde_json::json!({
                "ok": true,
                "action": action,
                "post_action_state": &post_action_state
            })
            .to_string()
        }
    }
}

#[async_trait]
impl Tool for RobotTool {
    fn name(&self) -> &str {
        "robot_control"
    }

    fn description(&self) -> &str {
        "Acquire control and send bounded robot motion, stop, or emergency-stop commands"
    }

    fn parameters(&self) -> Value {
        // Each action states its own parameter requirements: `motion` is the
        // only action that needs the three motion integers, and nothing outside
        // this schema tells the model that. The persisted action name `motion`
        // is kept unchanged so existing checkpoints and `ToolActionRecord`
        // entries stay replayable.
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["status", "observe", "acquire", "motion", "stop", "emergency_stop"],
                    "description": "status: read live controller state (no arguments). observe: read one fresh telemetry frame from the device (no arguments). acquire: take the control lease (no arguments). motion: bounded motion, requires linear_mm_s, angular_mdeg_s and duration_ms. stop: brake and confirm the device safe state (no arguments). emergency_stop: latched protective stop (no arguments)."
                },
                "linear_mm_s": {
                    "type": "integer",
                    "description": "motion only: linear velocity in millimetres per second"
                },
                "angular_mdeg_s": {
                    "type": "integer",
                    "description": "motion only: angular velocity in millidegrees per second"
                },
                "duration_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "motion only: bounded command duration in milliseconds"
                }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        self.execute_for_owner(arguments, &self.fallback_owner, None)
            .await
    }

    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> Result<ToolOutput> {
        self.execute_for_owner(arguments, &context.trace_id, Some(context))
            .await
            .map(ToolOutput::text)
    }

    fn classify(&self, arguments: &Value) -> ToolRisk {
        match arguments.get("action").and_then(Value::as_str) {
            Some("status" | "observe" | "stop" | "emergency_stop") => ToolRisk::Low,
            Some("acquire") => ToolRisk::Medium,
            Some("motion") => ToolRisk::High,
            _ => ToolRisk::Critical,
        }
    }

    fn category(&self) -> &str {
        "robot"
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Device
    }

    fn physical_resource(&self) -> Option<&str> {
        self.robot_id.as_deref()
    }

    fn recovery_capabilities_for(&self, arguments: &Value) -> ToolRecoveryCapabilities {
        let completion = match arguments.get("action").and_then(Value::as_str) {
            // Acquiring the lease only updates the controller's local state.
            Some("acquire") => ToolCompletionEvidence::ExecutionFinished,
            Some("stop" | "emergency_stop")
                if self.controller.protocol_mode() == RobotProtocolMode::V2
                    && self.controller.safe_stop_ack_proves_completion() =>
            {
                ToolCompletionEvidence::ExecutionFinished
            }
            _ => ToolCompletionEvidence::Unknown,
        };
        ToolRecoveryCapabilities {
            local_work: self.controller.local_work_lifetime(),
            completion,
            ..ToolRecoveryCapabilities::default()
        }
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        // Catalog the union for host capability assembly; concrete policy
        // checks still use `required_capabilities_for` below.
        vec!["device-read", "device-write"]
    }

    fn required_capabilities_for(&self, arguments: &Value) -> Vec<&'static str> {
        match arguments.get("action").and_then(Value::as_str) {
            Some("status" | "observe") => vec!["device-read"],
            _ => vec!["device-write"],
        }
    }

    fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
        match arguments.get("action").and_then(Value::as_str) {
            // `status` and `observe` only read controller state and decoded
            // telemetry frames. Marking them as externally effectful made the
            // field contradict its own `read_only` value; every consumer pairs
            // `external_side_effect && !read_only`, so this is a pure
            // self-consistency fix with no execution-path change.
            Some("status" | "observe") => ToolSemantics {
                read_only: true,
                idempotent: true,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            },
            Some("stop" | "emergency_stop") => ToolSemantics {
                read_only: false,
                idempotent: true,
                destructive: false,
                external_side_effect: true,
                safety_action: true,
            },
            _ => ToolSemantics::default(),
        }
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics::default()
    }
}

/// Production Microduck motion tool over the robotd agent channel.
///
/// The official daemon (API 47) exposes no skill-call method; the agent socket
/// serves exactly `agent.observe`, `agent.acquire`, `agent.move` and
/// `agent.stop`, and this tool maps those primitives fail-closed onto three
/// actions:
///
/// - `observe` reads one fresh daemon state frame (read-only).
/// - `move` observes, takes the connection-bound lease, submits one bounded
///   velocity intent, and holds the connection open until the intent deadline
///   has passed before dropping it. Dropping or deadline expiry makes robotd
///   revoke the intent and stop; the tool never claims physical motion.
/// - `stop` observes, takes the lease, and submits the official stop, whose
///   synchronous acknowledgment proves only that the velocity intent was
///   cleared.
///
/// Every action uses one connection per invocation. Velocities, action ids
/// and deadlines are validated before any socket is opened, and missing or
/// failing sockets surface as failures instead of fabricated success.
#[cfg(unix)]
pub mod microduck_motion {
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use claw_api::microduck::{
        MOTION_ACQUIRE_METHOD, MOTION_CAPABILITY, MOTION_DEADLINE_HORIZON_MS, MOTION_MAX_VELOCITY,
        MOTION_MOVE_METHOD, MOTION_OBSERVE_METHOD, MOTION_STOP_METHOD, MOTION_TIMEOUT_MS,
        MOTION_TOOL,
    };
    use claw_api::{
        ClawError, Result, Tool, ToolCompletionEvidence, ToolExecutionContext,
        ToolLocalWorkLifetime, ToolOutput, ToolPolicyHint, ToolRecoveryCapabilities, ToolRisk,
        ToolSemantics,
    };
    use claw_device_bridge::microduck_agent::{
        AgentClient, AgentError, Applied, Lease, MoveAction, Observation, RobotState, StopAction,
    };
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use tokio::net::UnixStream;

    /// Local grace added on top of the deadline horizon so the hold always
    /// outlasts the intent window: the deadline is at most
    /// `MOTION_DEADLINE_HORIZON_MS` after the observation reply, and dropping
    /// the connection afterwards revokes the lease and clears any remaining
    /// intent daemon-side.
    const MOTION_HOLD_MARGIN_MS: u64 = 100;
    /// The daemon resets its per-lease sequence on `agent.acquire`
    /// (`integrations/microduck/robotd-agent.patch`, new file
    /// `robotd/src/agent.rs:623`). Move starts at 1; a trusted stop on that
    /// same lease uses the next sequence without acquiring another lease.
    const FRESH_LEASE_SEQUENCE: u64 = 1;
    /// Action identifier bound enforced by the patch-added agent channel
    /// (`integrations/microduck/robotd-agent.patch`, new file
    /// `robotd/src/agent.rs:637`; the file is not part of reference commit
    /// d13be2c1a2f4b1e0b0e499b08b92f870518b1384).
    const MAX_ACTION_ID_BYTES: usize = 128;

    async fn move_feedback(
        client: &mut AgentClient<UnixStream>,
        before: &Observation,
        lease: &Lease,
        action: &MoveAction,
    ) -> std::result::Result<(Applied, Observation), AgentError> {
        for attempt in 0..3 {
            if let Some(record) = client.applied().await?
                && record.session == before.session
                && record.lease == lease.lease
                && record.action_id == action.action_id
                && record.sequence == action.sequence
                && record.observation == before.observation
                && record.applied_ms >= before.captured_ms
                && record.applied_ms <= action.deadline_ms
            {
                let after = client.observe().await?;
                let expected = [action.vx, action.vy, action.vyaw];
                let matching_intent = after
                    .state
                    .as_ref()
                    .and_then(|state| state.movement.as_ref())
                    .is_some_and(|movement| {
                        movement
                            .requested
                            .iter()
                            .zip(expected)
                            .all(|(actual, expected)| {
                                (actual - f64::from(expected)).abs() <= f64::from(f32::EPSILON)
                            })
                    });
                if after.session == before.session
                    && after.observation > before.observation
                    && after.captured_ms >= record.applied_ms
                    && after.captured_ms <= action.deadline_ms
                    && matching_intent
                {
                    return Ok((record, after));
                }
                break;
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        Err(AgentError::Uncertain {
            action_id: action.action_id.clone(),
            reason: "accepted intent has no matching write and fresh observed state".into(),
        })
    }

    /// Map an agent-channel failure onto the core error vocabulary without
    /// inventing a state the daemon did not report.
    fn agent_error(stage: &str, error: AgentError) -> ClawError {
        let message = format!("{stage}: {error}");
        match error {
            // An uncertain action must never be retried automatically; keep
            // the action identifier in the surfaced message.
            AgentError::Uncertain { .. } => ClawError::Tool(format!(
                "{message} (uncertain; the action must not be retried automatically)"
            )),
            AgentError::Rejected { .. } | AgentError::InvalidInput(_) => ClawError::Tool(message),
            AgentError::Unavailable | AgentError::Communication(_) => ClawError::Io(message),
        }
    }

    /// Read and locally validate one velocity argument. The daemon's agent
    /// arbitration refuses non-finite values and magnitudes above
    /// `MOTION_MAX_VELOCITY`; mirroring that bound locally keeps a doomed
    /// request from ever opening a socket.
    fn velocity(arguments: &Value, name: &str) -> Result<f32> {
        let raw = arguments
            .get(name)
            .and_then(Value::as_f64)
            .ok_or_else(|| ClawError::Tool(format!("missing or invalid {name}")))?;
        if !raw.is_finite() {
            return Err(ClawError::Tool(format!("{name} must be finite")));
        }
        if raw.abs() > f64::from(MOTION_MAX_VELOCITY) {
            return Err(ClawError::Tool(format!(
                "{name} exceeds the daemon velocity cap {MOTION_MAX_VELOCITY}"
            )));
        }
        // Rounding to f32 cannot push a value below the cap above it.
        Ok(raw as f32)
    }

    /// Pick the action identifier sent to the daemon: the trusted runtime
    /// action id when available, else a fixed fallback. The daemon bounds the
    /// identifier to 128 bytes; oversized identifiers are refused before any
    /// connection is opened.
    fn bounded_action_id(context: Option<&ToolExecutionContext>, fallback: &str) -> Result<String> {
        let id = context
            .map(|context| context.action_id.as_str())
            .filter(|id| !id.is_empty())
            .unwrap_or(fallback);
        if id.len() > MAX_ACTION_ID_BYTES {
            return Err(ClawError::Tool(
                "action id exceeds the daemon's 128 byte bound".to_string(),
            ));
        }
        Ok(id.to_string())
    }

    /// Project the observed daemon state verbatim; absent measurements stay
    /// absent instead of becoming zeros.
    fn state_json(state: Option<&RobotState>) -> Value {
        let Some(state) = state else {
            return Value::Null;
        };
        json!({
            "move": state.movement.as_ref().map(|movement| {
                json!({
                    "requested": movement.requested,
                    "applied": movement.applied,
                    "limited_by": movement.limited_by,
                })
            }),
            "loop": state.control_loop.as_ref().map(|control_loop| {
                json!({"hz": control_loop.hz, "missed": control_loop.missed})
            }),
            "velocities": state.velocities,
        })
    }

    /// Original scope resolved by the host, never from tool-supplied owner fields.
    pub struct MotionScope {
        owner: std::sync::Arc<dyn Send + Sync>,
        snapshot_fingerprint: String,
        budget: claw_api::TaskBudget,
    }

    impl MotionScope {
        /// Bind an admitted action to the original authenticated host scope.
        #[must_use]
        pub fn new(
            owner: std::sync::Arc<dyn Send + Sync>,
            snapshot_fingerprint: String,
            budget: claw_api::TaskBudget,
        ) -> Self {
            Self {
                owner,
                snapshot_fingerprint,
                budget,
            }
        }

        fn check_live(&self, phase: claw_api::BudgetPhase) -> Result<()> {
            if self.budget.is_cancelled() || self.budget.remaining(phase).is_zero() {
                return Err(ClawError::ResourceLimit(
                    "original motion scope expired or cancelled".into(),
                ));
            }
            Ok(())
        }

        fn same_owner(&self, other: &Self) -> bool {
            std::sync::Arc::ptr_eq(&self.owner, &other.owner)
                && self.snapshot_fingerprint == other.snapshot_fingerprint
        }
    }

    /// Deferred host wiring, checked against the original durable facade control.
    #[async_trait]
    pub trait MotionScopeResolver: Send + Sync {
        /// Resolve the exact admitted action; failure must happen before socket I/O.
        async fn resolve_motion_scope(
            &self,
            context: &ToolExecutionContext,
            arguments: &Value,
        ) -> Result<MotionScope>;
    }

    struct MotionConnection {
        client: Option<AgentClient<UnixStream>>,
        next_sequence: u64,
    }

    impl MotionConnection {
        fn client(&mut self) -> Result<&mut AgentClient<UnixStream>> {
            self.client
                .as_mut()
                .ok_or_else(|| ClawError::Tool("original motion connection was closed".into()))
        }
    }

    struct LiveMotion {
        scope: Option<MotionScope>,
        action_id: String,
        lease: Lease,
        intent_ends_at: Instant,
        connection: tokio::sync::Mutex<MotionConnection>,
        owned: tokio::sync::watch::Sender<bool>,
        stopped: tokio::sync::watch::Sender<bool>,
        stop_handoff: std::sync::Mutex<Option<std::sync::Weak<StopReservation>>>,
    }

    impl LiveMotion {
        fn check_live(&self) -> Result<()> {
            if !*self.owned.borrow()
                || *self.stopped.borrow()
                || Instant::now() >= self.intent_ends_at
            {
                return Err(ClawError::Tool(
                    "original motion connection is no longer live".into(),
                ));
            }
            if let Some(scope) = &self.scope {
                scope.check_live(claw_api::BudgetPhase::Ordinary)?;
            }
            Ok(())
        }
    }

    struct StopReservation {
        live: std::sync::Arc<LiveMotion>,
        scope: MotionScope,
        context: ToolExecutionContext,
        deadline: Instant,
        consumed: std::sync::atomic::AtomicBool,
        revoked: std::sync::atomic::AtomicBool,
    }

    impl StopReservation {
        fn check_live(&self) -> Result<()> {
            if self.revoked.load(std::sync::atomic::Ordering::Acquire)
                || !*self.live.owned.borrow()
                || *self.live.stopped.borrow()
                || Instant::now() >= self.deadline
            {
                return Err(ClawError::Tool(
                    "original stop handoff expired or was revoked".into(),
                ));
            }
            self.scope.check_live(claw_api::BudgetPhase::Recovery)?;
            if let Some(original) = &self.live.scope {
                original.check_live(claw_api::BudgetPhase::Recovery)?;
            }
            Ok(())
        }

        fn matches(&self, context: Option<&ToolExecutionContext>) -> bool {
            context.is_some_and(|context| {
                context.trace_id == self.context.trace_id
                    && context.action_id == self.context.action_id
                    && context.run_id == self.context.run_id
                    && context.snapshot_fingerprint == self.context.snapshot_fingerprint
            })
        }

        fn revoke(&self) {
            self.revoked
                .store(true, std::sync::atomic::Ordering::Release);
            self.live.owned.send_replace(false);
            if let Ok(mut connection) = self.live.connection.try_lock() {
                connection.client.take();
            }
        }
    }

    /// One fresh stop request's authority to retain the original motion socket.
    /// Dropping the request always revokes it; the tool stores only a weak reference.
    pub struct StopHandoff {
        reservation: std::sync::Arc<StopReservation>,
    }

    impl StopHandoff {
        /// Observe this request's existing absolute deadline without retaining authority.
        #[must_use]
        pub fn monitor(&self) -> StopHandoffMonitor {
            StopHandoffMonitor {
                reservation: std::sync::Arc::downgrade(&self.reservation),
            }
        }
    }

    impl Drop for StopHandoff {
        fn drop(&mut self) {
            self.reservation.revoke();
        }
    }

    /// Deadline observation scoped to an actual admission or execution future.
    pub struct StopHandoffMonitor {
        reservation: std::sync::Weak<StopReservation>,
    }

    impl StopHandoffMonitor {
        /// Revoke expired/cancelled authority while allowing durable work to settle.
        pub async fn run<F: std::future::Future>(
            self,
            future: F,
            cancellation: Option<tokio::sync::watch::Receiver<bool>>,
        ) -> F::Output {
            let Some(reservation) = self.reservation.upgrade() else {
                return future.await;
            };
            let mut lost = reservation.live.owned.subscribe();
            let cancelled = async move {
                if let Some(mut cancellation) = cancellation {
                    loop {
                        if *cancellation.borrow_and_update() {
                            return;
                        }
                        if cancellation.changed().await.is_err() {
                            break;
                        }
                    }
                }
                std::future::pending::<()>().await;
            };
            if reservation.check_live().is_err() {
                reservation.revoke();
                return future.await;
            }
            tokio::pin!(future);
            tokio::select! {
                biased;
                () = cancelled => {
                    reservation.revoke();
                    future.await
                }
                () = tokio::time::sleep_until(reservation.deadline.into()) => {
                    reservation.revoke();
                    future.await
                }
                _ = lost.changed() => {
                    reservation.revoke();
                    future.await
                }
                result = &mut future => result,
            }
        }
    }

    // Abort/error drops revoke synchronously. Only explicit normal completion may hand off.
    struct MotionLifetime<'a> {
        location: &'a std::sync::Mutex<Option<std::sync::Weak<LiveMotion>>>,
        connection: std::sync::Arc<LiveMotion>,
        transferred: bool,
    }

    impl MotionLifetime<'_> {
        fn finish(mut self) {
            if let Ok(handoff) = self.connection.stop_handoff.lock()
                && let Some(reservation) = handoff.as_ref().and_then(std::sync::Weak::upgrade)
                && reservation.check_live().is_ok()
            {
                self.transferred = true;
            }
        }
    }

    impl Drop for MotionLifetime<'_> {
        fn drop(&mut self) {
            if self.transferred {
                return;
            }
            let _handoff = self.connection.stop_handoff.lock();
            self.connection.owned.send_replace(false);
            if let Ok(mut connection) = self.connection.connection.try_lock() {
                connection.client.take();
            }
            if let Ok(mut location) = self.location.lock()
                && location.as_ref().is_some_and(|current| {
                    current.ptr_eq(&std::sync::Arc::downgrade(&self.connection))
                })
            {
                *location = None;
            }
        }
    }

    /// Policy-gated Microduck motion tool assembled by the trusted host.
    pub struct MicroduckMotionTool {
        socket: PathBuf,
        resource_id: String,
        scope: std::sync::OnceLock<std::sync::Arc<dyn MotionScopeResolver>>,
        active: std::sync::Mutex<Option<std::sync::Weak<LiveMotion>>>,
        // One stop admission is retained until its actual graph/tool work settles.
        reserved_stop:
            std::sync::Mutex<Option<(ToolExecutionContext, std::sync::Weak<StopReservation>)>>,
    }

    impl MicroduckMotionTool {
        /// Bind the tool to the host-selected agent socket. Socket
        /// reachability is checked per invocation, so a transient daemon
        /// restart surfaces as a normal tool failure instead of a startup one.
        #[must_use]
        pub fn new(socket: PathBuf) -> Self {
            // RuntimeServices canonicalizes the host-selected endpoint before registration.
            let resource_id = format!(
                "microduck-agent:{:x}",
                Sha256::digest(socket.as_os_str().as_bytes())
            );
            Self {
                socket,
                resource_id,
                scope: std::sync::OnceLock::new(),
                active: std::sync::Mutex::new(None),
                reserved_stop: std::sync::Mutex::new(None),
            }
        }

        /// Attach the host's original scope resolver once, before dispatch.
        ///
        /// # Errors
        /// Rejects replacement of an already attached resolver.
        pub fn bind_scope_resolver(
            &self,
            resolver: std::sync::Arc<dyn MotionScopeResolver>,
        ) -> Result<()> {
            self.scope.set(resolver).map_err(|_| {
                ClawError::PermissionDenied("motion scope resolver was already bound".into())
            })
        }

        /// Reserve a fresh authenticated stop without socket I/O, before durable preparation.
        ///
        /// # Errors
        /// Rejects expired, mismatched, or already reserved original motion authority.
        pub fn reserve_stop_handoff(
            &self,
            scope: MotionScope,
            context: ToolExecutionContext,
        ) -> Result<Option<StopHandoff>> {
            let Some(live) = self.active_connection()? else {
                return Ok(None);
            };
            let mut handoff = live.stop_handoff.lock().map_err(|_| {
                ClawError::ResourceLimit("stop handoff location is unavailable".into())
            })?;
            if handoff
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .is_some()
            {
                return Err(ClawError::ResourceLimit(
                    "original stop handoff is already reserved".into(),
                ));
            }
            // Preserve a denied fresh request until its durable dispatch rejects it.
            *self.reserved_stop.lock().map_err(|_| {
                ClawError::ResourceLimit("stop request identity is unavailable".into())
            })? = Some((context.clone(), std::sync::Weak::new()));
            live.check_live()?;
            scope.check_live(claw_api::BudgetPhase::Recovery)?;
            if !live
                .scope
                .as_ref()
                .is_some_and(|original| scope.same_owner(original))
                || context.run_id.is_none()
                || context.snapshot_fingerprint.as_deref()
                    != Some(scope.snapshot_fingerprint.as_str())
            {
                return Err(ClawError::PermissionDenied(
                    "stop does not belong to the original motion owner and snapshot".into(),
                ));
            }
            let remaining = Duration::from_millis(2000)
                .min(scope.budget.remaining(claw_api::BudgetPhase::Recovery))
                .min(live.scope.as_ref().map_or(Duration::ZERO, |original| {
                    original.budget.remaining(claw_api::BudgetPhase::Recovery)
                }));
            let reservation = std::sync::Arc::new(StopReservation {
                live: std::sync::Arc::clone(&live),
                scope,
                context,
                deadline: Instant::now() + remaining,
                consumed: std::sync::atomic::AtomicBool::new(false),
                revoked: std::sync::atomic::AtomicBool::new(false),
            });
            *handoff = Some(std::sync::Arc::downgrade(&reservation));
            let guard = StopHandoff { reservation };
            *self.reserved_stop.lock().map_err(|_| {
                ClawError::ResourceLimit("stop request identity is unavailable".into())
            })? = Some((
                guard.reservation.context.clone(),
                std::sync::Arc::downgrade(&guard.reservation),
            ));
            Ok(Some(guard))
        }

        async fn original_scope(
            &self,
            arguments: &Value,
            context: Option<&ToolExecutionContext>,
        ) -> Result<Option<MotionScope>> {
            let Some(resolver) = self.scope.get() else {
                // Standalone compatibility invocations never share a connection.
                return Ok(None);
            };
            let context = context.ok_or_else(|| {
                ClawError::PermissionDenied("motion requires its original facade context".into())
            })?;
            let scope = resolver.resolve_motion_scope(context, arguments).await?;
            let phase = if Self::action(arguments)? == "stop" {
                claw_api::BudgetPhase::Recovery
            } else {
                claw_api::BudgetPhase::Ordinary
            };
            scope.check_live(phase)?;
            Ok(Some(scope))
        }

        fn active_connection(&self) -> Result<Option<std::sync::Arc<LiveMotion>>> {
            let location = self.active.lock().map_err(|_| {
                ClawError::ResourceLimit("motion connection location is unavailable".into())
            })?;
            Ok(location.as_ref().and_then(std::sync::Weak::upgrade))
        }

        fn publish_connection<'a>(
            &'a self,
            connection: std::sync::Arc<LiveMotion>,
        ) -> Result<MotionLifetime<'a>> {
            if connection.scope.is_some() {
                let mut location = self.active.lock().map_err(|_| {
                    ClawError::ResourceLimit("motion connection location is unavailable".into())
                })?;
                if location
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .is_some()
                {
                    return Err(ClawError::ResourceLimit(
                        "original motion connection is still held".into(),
                    ));
                }
                *location = Some(std::sync::Arc::downgrade(&connection));
            }
            Ok(MotionLifetime {
                location: &self.active,
                connection,
                transferred: false,
            })
        }

        fn action(arguments: &Value) -> Result<&str> {
            arguments
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| ClawError::Tool("missing microduck motion action".to_string()))
        }

        async fn connect(&self) -> Result<AgentClient<UnixStream>> {
            AgentClient::connect(&self.socket, Duration::from_millis(MOTION_TIMEOUT_MS))
                .await
                .map_err(|error| agent_error("agent socket connect", error))
        }

        /// Read one fresh observation and close the connection.
        async fn run_observe(&self) -> Result<String> {
            let mut client = self.connect().await?;
            let observation = client
                .observe()
                .await
                .map_err(|error| agent_error(MOTION_OBSERVE_METHOD, error))?;
            drop(client);
            Ok(json!({
                "ok": true,
                "action": "observe",
                "session": observation.session,
                "observation": observation.observation,
                "captured_ms": observation.captured_ms,
                "state": state_json(observation.state.as_ref()),
            })
            .to_string())
        }

        /// Submit one bounded velocity intent and hold the connection until
        /// the intent deadline has passed.
        async fn run_move(
            &self,
            arguments: &Value,
            context: Option<&ToolExecutionContext>,
        ) -> Result<String> {
            // Local validation happens before any socket is opened so a
            // request the daemon must refuse never reaches the device.
            let velocities = [
                velocity(arguments, "vx")?,
                velocity(arguments, "vy")?,
                velocity(arguments, "vyaw")?,
            ];
            let action_id = bounded_action_id(context, "microduck_move")?;
            let scope = self.original_scope(arguments, context).await?;
            if scope.is_some() && self.active_connection()?.is_some() {
                return Err(ClawError::ResourceLimit(
                    "original motion connection is still held".into(),
                ));
            }
            let mut client = self.connect().await?;
            let observation = client
                .observe()
                .await
                .map_err(|error| agent_error(MOTION_OBSERVE_METHOD, error))?;
            let observed_at = Instant::now();
            let lease = client
                .acquire()
                .await
                .map_err(|error| agent_error(MOTION_ACQUIRE_METHOD, error))?
                .clone();
            if lease.session != observation.session {
                return Err(ClawError::Tool(
                    "daemon session changed before move; no move sent".into(),
                ));
            }
            let deadline_ms = observation
                .captured_ms
                .checked_add(MOTION_DEADLINE_HORIZON_MS)
                .ok_or_else(|| ClawError::Tool("observation capture time overflow".to_string()))?;
            let action = MoveAction {
                action_id: action_id.clone(),
                sequence: FRESH_LEASE_SEQUENCE,
                deadline_ms,
                observation: observation.observation,
                vx: velocities[0],
                vy: velocities[1],
                vyaw: velocities[2],
            };
            let (owned, mut owned_wait) = tokio::sync::watch::channel(true);
            let (stopped, mut stop_wait) = tokio::sync::watch::channel(false);
            let live = std::sync::Arc::new(LiveMotion {
                scope,
                action_id: action_id.clone(),
                lease: lease.clone(),
                intent_ends_at: observed_at + Duration::from_millis(MOTION_DEADLINE_HORIZON_MS),
                connection: tokio::sync::Mutex::new(MotionConnection {
                    client: Some(client),
                    next_sequence: FRESH_LEASE_SEQUENCE + 1,
                }),
                owned,
                stopped,
                stop_handoff: std::sync::Mutex::new(None),
            });
            let lifetime = self.publish_connection(std::sync::Arc::clone(&live))?;
            let mut revoked = live.owned.subscribe();
            let send_and_feedback = async {
                let mut connection = live.connection.lock().await;
                live.check_live()?;
                let ack = connection
                    .client()?
                    .move_action(action.clone())
                    .await
                    .map_err(|error| agent_error(MOTION_MOVE_METHOD, error))?;
                let feedback =
                    move_feedback(connection.client()?, &observation, &lease, &action).await;
                Ok((ack, feedback))
            };
            let (ack, feedback) = tokio::select! {
                biased;
                _ = revoked.changed() => Err(ClawError::Tool("original motion connection was revoked".into())),
                result = send_and_feedback => result,
            }?;
            let (write_record, after, feedback_error) = match feedback {
                Ok((record, after)) => (
                    Some(
                        json!({"session":record.session,"action_id":record.action_id,"sequence":record.sequence,"observation":record.observation,"applied_ms":record.applied_ms}),
                    ),
                    Some(
                        json!({"session":after.session,"observation":after.observation,"captured_ms":after.captured_ms,"state":state_json(after.state.as_ref())}),
                    ),
                    None,
                ),
                Err(error) => (
                    None,
                    None,
                    Some(match error {
                        AgentError::Rejected { code, .. } => {
                            format!("feedback endpoint refused ({code})")
                        }
                        _ => "matching write or fresh state is unavailable".into(),
                    }),
                ),
            };
            // The acknowledgment proves queue acceptance only. Holding the
            // connection until the deadline has passed is what keeps the
            // intent alive: dropping earlier would revoke it immediately.
            let hold = Duration::from_millis(MOTION_DEADLINE_HORIZON_MS + MOTION_HOLD_MARGIN_MS);
            if let Some(remaining) = hold.checked_sub(observed_at.elapsed())
                && !*stop_wait.borrow()
                && *owned_wait.borrow()
            {
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => {},
                    _ = stop_wait.changed() => {},
                    _ = owned_wait.changed() => {},
                }
            }
            lifetime.finish();
            drop(live);
            Ok(json!({
                "ok": write_record.is_some(),
                "action": "move",
                "request_status": "accepted",
                "request_transport": "agent_socket",
                "application_status": if write_record.is_some() { "write_and_fresh_state_observed" } else { "unconfirmed" },
                "write_record": write_record,
                "post_observation": after,
                "feedback_error": feedback_error,
                "evidence_source": "fake_control_cycle_write",
                "physical_target": "unknown",
                "action_id": ack.action_id,
                "session": observation.session,
                "observation": observation.observation,
                "intent_deadline_ms": deadline_ms,
                "vx": velocities[0],
                "vy": velocities[1],
                "vyaw": velocities[2],
                "stopping": "robotd owns stopping after the deadline; queue acceptance does not prove physical motion",
            })
            .to_string())
        }

        /// Submit the official stop and report exactly what its
        /// synchronous acknowledgment proves.
        async fn run_stop(
            &self,
            arguments: &Value,
            context: Option<&ToolExecutionContext>,
        ) -> Result<String> {
            let action_id = bounded_action_id(context, "microduck_stop")?;
            let scope = self.original_scope(arguments, context).await?;
            let reserved = self
                .reserved_stop
                .lock()
                .map_err(|_| {
                    ClawError::ResourceLimit("stop request identity is unavailable".into())
                })?
                .as_ref()
                .filter(|(expected, _)| {
                    context.is_some_and(|context| {
                        context.trace_id == expected.trace_id
                            && context.action_id == expected.action_id
                            && context.run_id == expected.run_id
                            && context.snapshot_fingerprint == expected.snapshot_fingerprint
                    })
                })
                .map(|(_, reservation)| {
                    reservation.upgrade().ok_or_else(|| {
                        ClawError::Tool(
                            "original stop handoff was released; stop was not reconnected".into(),
                        )
                    })
                })
                .transpose()?;
            let live = match reserved {
                Some(reservation) => Some(std::sync::Arc::clone(&reservation.live)),
                None => self.active_connection()?,
            };
            if let Some(live) = live {
                let reservation = live
                    .stop_handoff
                    .lock()
                    .map_err(|_| {
                        ClawError::ResourceLimit("stop handoff location is unavailable".into())
                    })?
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade);
                let _execution = if let Some(reservation) = &reservation {
                    reservation.check_live()?;
                    if !reservation.matches(context)
                        || reservation
                            .consumed
                            .swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        return Err(ClawError::PermissionDenied(
                            "stop handoff identity was changed or consumed".into(),
                        ));
                    }
                    Some(StopHandoff {
                        reservation: std::sync::Arc::clone(reservation),
                    })
                } else {
                    None
                };
                let original = live.scope.as_ref().ok_or_else(|| {
                    ClawError::PermissionDenied("original motion has no trusted owner".into())
                })?;
                if !scope
                    .as_ref()
                    .is_some_and(|scope| scope.same_owner(original))
                {
                    return Err(ClawError::PermissionDenied(
                        "stop does not belong to the original motion owner and snapshot".into(),
                    ));
                }
                let mut lost = live.owned.subscribe();
                if let Some(reservation) = &reservation {
                    reservation.check_live()?;
                } else {
                    live.check_live()?;
                }
                let result = tokio::select! {
                    biased;
                    _ = lost.changed() => Err(ClawError::Tool("original motion connection was revoked; stop was not retried".into())),
                    () = async {
                        if let Some(reservation) = &reservation {
                            tokio::time::sleep_until(reservation.deadline.into()).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => Err(ClawError::Timeout("original stop handoff deadline expired".into())),
                    result = self.stop_held_connection(&live, &action_id, reservation.as_deref()) => result,
                };
                if result.is_err() {
                    live.owned.send_replace(false);
                }
                return result;
            }
            let mut client = self.connect().await?;
            // The stop deadline lives on the daemon clock, so the stop flow
            // also starts from a fresh observation.
            let observation = client
                .observe()
                .await
                .map_err(|error| agent_error(MOTION_OBSERVE_METHOD, error))?;
            let lease = client
                .acquire()
                .await
                .map_err(|error| agent_error(MOTION_ACQUIRE_METHOD, error))?;
            if lease.session != observation.session {
                return Err(ClawError::Tool(
                    "daemon session changed before stop; no stop sent".into(),
                ));
            }
            if let Some(scope) = &scope {
                scope.check_live(claw_api::BudgetPhase::Recovery)?;
            }
            Self::stop_on_client(&mut client, observation, &action_id, FRESH_LEASE_SEQUENCE).await
        }

        async fn stop_held_connection(
            &self,
            live: &LiveMotion,
            action_id: &str,
            reservation: Option<&StopReservation>,
        ) -> Result<String> {
            let mut connection = live.connection.lock().await;
            let check =
                || reservation.map_or_else(|| live.check_live(), StopReservation::check_live);
            check()?;
            let observation = connection
                .client()?
                .observe()
                .await
                .map_err(|error| agent_error(MOTION_OBSERVE_METHOD, error))?;
            check()?;
            if observation.session != live.lease.session {
                return Err(ClawError::Tool(
                    "original daemon session changed before stop; no stop sent".into(),
                ));
            }
            let sequence = connection.next_sequence;
            connection.next_sequence = sequence.checked_add(1).ok_or_else(|| {
                ClawError::Tool("original motion sequence exhausted; no stop sent".into())
            })?;
            let output =
                Self::stop_on_client(connection.client()?, observation, action_id, sequence)
                    .await?;
            let mut output: Value = serde_json::from_str(&output)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            output["control_source"] = json!("original_connection");
            output["controlled_action_id"] = json!(live.action_id);
            live.stopped.send_replace(true);
            Ok(output.to_string())
        }

        async fn stop_on_client(
            client: &mut AgentClient<UnixStream>,
            observation: Observation,
            action_id: &str,
            sequence: u64,
        ) -> Result<String> {
            let deadline_ms = observation
                .captured_ms
                .checked_add(MOTION_DEADLINE_HORIZON_MS)
                .ok_or_else(|| ClawError::Tool("observation capture time overflow".to_string()))?;
            let ack = client
                .stop(StopAction {
                    action_id: action_id.to_owned(),
                    sequence,
                    deadline_ms,
                })
                .await
                .map_err(|error| agent_error(MOTION_STOP_METHOD, error))?;
            let mut after = None;
            for attempt in 0..3 {
                match client.observe().await {
                    Ok(frame)
                        if frame.session == observation.session
                            && frame.observation > observation.observation
                            && frame.captured_ms >= observation.captured_ms
                            && frame
                                .state
                                .as_ref()
                                .and_then(|state| state.movement.as_ref())
                                .is_some_and(|movement| {
                                    movement
                                        .requested
                                        .iter()
                                        .chain(&movement.applied)
                                        .all(|value| value.abs() <= f64::from(f32::EPSILON))
                                }) =>
                    {
                        after = Some(
                            json!({"session":frame.session,"observation":frame.observation,"captured_ms":frame.captured_ms,"state":state_json(frame.state.as_ref())}),
                        );
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            Ok(json!({
                "ok": true,
                "action": "stop",
                "request_status": "accepted",
                "request_transport": "agent_socket",
                "application_status": "velocity_intent_cleared",
                "action_id": ack.action_id,
                "session": observation.session,
                "feedback_status": if after.is_some() { "intent_clear_and_fresh_state_observed" } else { "unconfirmed" },
                "post_observation": after,
                "safe_state": "unconfirmed",
                "safe_state_confirmation_source": "daemon_ack_clears_velocity_intent_only",
                "stopping": "robotd is responsible for stopping; this does not prove physical stopping",
            })
            .to_string())
        }

        async fn execute_for_owner(
            &self,
            arguments: Value,
            context: Option<&ToolExecutionContext>,
        ) -> Result<ToolOutput> {
            let text = match Self::action(&arguments)? {
                "observe" => self.run_observe().await,
                "move" => self.run_move(&arguments, context).await,
                "stop" => self.run_stop(&arguments, context).await,
                other => Err(ClawError::Tool(format!(
                    "unknown microduck motion action: {other}"
                ))),
            }?;
            let value: Value = serde_json::from_str(&text)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            let is_error = value["action"] == "move"
                && value["application_status"] != "write_and_fresh_state_observed";
            Ok(ToolOutput {
                content: vec![claw_api::ToolContent::Json { value }],
                is_error,
            })
        }
    }

    #[async_trait]
    impl Tool for MicroduckMotionTool {
        fn physical_resource(&self) -> Option<&str> {
            Some(&self.resource_id)
        }

        fn name(&self) -> &str {
            MOTION_TOOL
        }

        fn description(&self) -> &str {
            "Observe the Microduck agent state or queue one bounded velocity intent and stops over the robotd agent channel"
        }

        fn parameters(&self) -> Value {
            // Each action states its own parameter requirements. Velocities
            // use the daemon's native twist units (vx forward m/s, vy left
            // m/s, vyaw yaw rate rad/s, positive turns left) and are capped by
            // the daemon's own agent arbitration.
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["observe", "move", "stop"],
                        "description": "observe: read one fresh daemon state frame (no arguments). move: submit one bounded velocity intent, requires vx, vy and vyaw; the intent expires at the daemon deadline and robotd owns stopping. stop: submit the official stop that clears the velocity intent (no arguments)."
                    },
                    "vx": {
                        "type": "number",
                        "description": "move only: forward velocity in metres per second"
                    },
                    "vy": {
                        "type": "number",
                        "description": "move only: lateral velocity in metres per second, positive is left"
                    },
                    "vyaw": {
                        "type": "number",
                        "description": "move only: yaw rate in radians per second, positive turns left"
                    }
                },
                "required": ["action"]
            })
        }

        async fn execute(&self, arguments: Value) -> Result<String> {
            let output = self.execute_for_owner(arguments, None).await?;
            if output.is_error {
                Err(ClawError::Tool(output.text_projection()))
            } else {
                Ok(output.text_projection())
            }
        }

        async fn execute_output(&self, arguments: Value) -> Result<ToolOutput> {
            self.execute_for_owner(arguments, None).await
        }

        async fn execute_output_with_context(
            &self,
            arguments: Value,
            context: &ToolExecutionContext,
        ) -> Result<ToolOutput> {
            self.execute_for_owner(arguments, Some(context)).await
        }

        fn classify(&self, arguments: &Value) -> ToolRisk {
            match arguments.get("action").and_then(Value::as_str) {
                Some("observe" | "stop") => ToolRisk::Low,
                Some("move") => ToolRisk::High,
                _ => ToolRisk::Critical,
            }
        }

        fn category(&self) -> &str {
            "robot"
        }

        fn policy_hint(&self) -> ToolPolicyHint {
            ToolPolicyHint::Device
        }

        fn required_capabilities(&self) -> Vec<&'static str> {
            // Catalog the union for host capability assembly; concrete policy
            // checks still use `required_capabilities_for` below.
            vec!["device-read", MOTION_CAPABILITY]
        }

        fn required_capabilities_for(&self, arguments: &Value) -> Vec<&'static str> {
            match arguments.get("action").and_then(Value::as_str) {
                Some("observe") => vec!["device-read"],
                _ => vec![MOTION_CAPABILITY],
            }
        }

        fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
            match arguments.get("action").and_then(Value::as_str) {
                Some("observe") => ToolSemantics {
                    read_only: true,
                    idempotent: false,
                    destructive: false,
                    external_side_effect: false,
                    safety_action: false,
                },
                Some("stop") => ToolSemantics {
                    read_only: false,
                    idempotent: true,
                    destructive: false,
                    external_side_effect: true,
                    safety_action: true,
                },
                // `move` and unknown actions stay at the effectful,
                // non-idempotent default: the acknowledgment only queues an
                // intent, so a replay decision belongs to an operator.
                _ => ToolSemantics::default(),
            }
        }

        fn semantics(&self) -> ToolSemantics {
            ToolSemantics::default()
        }

        fn recovery_capabilities_for(&self, arguments: &Value) -> ToolRecoveryCapabilities {
            let completion = match arguments.get("action").and_then(Value::as_str) {
                // Move returns success only after matching the fake write and a fresh state;
                // it establishes executor completion, never a physical target.
                Some("observe" | "stop" | "move") => ToolCompletionEvidence::ExecutionFinished,
                _ => ToolCompletionEvidence::Unknown,
            };
            ToolRecoveryCapabilities {
                // Each invocation owns its connection and, for move, the
                // hold until the intent deadline; returning ends all local
                // work and closing the socket stops the intent daemon-side.
                local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                completion,
                ..ToolRecoveryCapabilities::default()
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::{AuditLogger, PolicyGate, ToolRegistry};
        use claw_api::microduck::MOTION_DEADLINE_HORIZON_MS;
        use claw_api::{Action, ActionKind, ExecutionRequest, ExecutionState};
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        use super::*;

        fn request(arguments: Value) -> ExecutionRequest {
            ExecutionRequest::new(
                "trace",
                "microduck motion test",
                Action::new(
                    "action",
                    ActionKind::Custom(MOTION_TOOL.into()),
                    MOTION_TOOL,
                    arguments,
                ),
            )
        }

        fn tool(socket: &std::path::Path) -> MicroduckMotionTool {
            MicroduckMotionTool::new(socket.to_path_buf())
        }

        fn move_arguments() -> Value {
            json!({"action": "move", "vx": 0.01, "vy": 0.0, "vyaw": 0.0})
        }

        /// Assert that the listener stays silent: a refused request must not
        /// open a socket connection.
        async fn expect_no_connection(listener: &UnixListener) {
            assert!(
                tokio::time::timeout(Duration::from_millis(25), listener.accept())
                    .await
                    .is_err()
            );
        }

        /// Read one JSON-RPC request, assert its method, answer with the
        /// given result, and return the request parameters.
        async fn reply(
            stream: &mut BufReader<tokio::net::UnixStream>,
            method: &str,
            result: Value,
        ) -> Value {
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            request["params"].clone()
        }

        /// Read until the peer closes the connection.
        async fn expect_close(stream: &mut BufReader<tokio::net::UnixStream>) {
            let mut line = String::new();
            assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
        }

        #[tokio::test]
        async fn registry_descriptor_denies_motion_without_capability_and_keeps_socket_silent() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let registry = ToolRegistry::with_tools(vec![Arc::new(tool(&socket))]);
            let descriptors = registry.descriptors();
            assert_eq!(descriptors.len(), 1);
            let descriptor = &descriptors[0];
            assert_eq!(descriptor.name, MOTION_TOOL);
            assert_eq!(
                descriptor.required_capabilities,
                ["device-read", MOTION_CAPABILITY]
            );
            assert!(!descriptor.semantics.read_only);
            assert!(descriptor.semantics.external_side_effect);

            let no_capabilities =
                PolicyGate::default().with_capabilities(std::iter::empty::<&str>());
            let denied = registry
                .dispatch(&request(move_arguments()), &no_capabilities)
                .await;
            assert_eq!(denied.state, ExecutionState::Denied);
            expect_no_connection(&listener).await;

            let read_only = PolicyGate::default().with_capabilities(["device-read"]);
            let denied = registry
                .dispatch(&request(move_arguments()), &read_only)
                .await;
            assert_eq!(denied.state, ExecutionState::Denied);
            expect_no_connection(&listener).await;
        }

        #[tokio::test]
        async fn audit_log_contains_the_tool_name_for_refused_dispatch() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let log_path = directory.path().join("audit.jsonl");
            let logger = Arc::new(AuditLogger::new(log_path.clone()).unwrap());
            let registry =
                ToolRegistry::with_tools(vec![Arc::new(tool(&socket))]).with_audit_logger(logger);
            let no_capabilities =
                PolicyGate::default().with_capabilities(std::iter::empty::<&str>());
            let denied = registry
                .dispatch(&request(move_arguments()), &no_capabilities)
                .await;
            assert_eq!(denied.state, ExecutionState::Denied);
            let contents = std::fs::read_to_string(log_path).unwrap();
            assert!(
                contents.contains(MOTION_TOOL),
                "audit log must contain the tool name: {contents}"
            );
        }

        #[tokio::test]
        async fn invalid_motion_arguments_fail_before_any_connection() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let motion = tool(&socket);
            for arguments in [
                json!({"action": "move", "vx": 0.3, "vy": 0.0, "vyaw": 0.0}),
                json!({"action": "move", "vx": f64::NAN, "vy": 0.0, "vyaw": 0.0}),
                json!({"action": "move", "vy": 0.0, "vyaw": 0.0}),
                json!({"action": "dance"}),
                json!({}),
            ] {
                let outcome = motion.execute(arguments).await;
                assert!(outcome.is_err());
            }
            expect_no_connection(&listener).await;
        }

        #[tokio::test]
        async fn missing_socket_fails_instead_of_fabricating_success() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("absent-robotd.sock");
            let motion = tool(&socket);
            let outcome = motion.execute(move_arguments()).await;
            assert!(
                matches!(outcome, Err(ClawError::Io(_))),
                "a missing socket must surface as I/O failure: {outcome:?}"
            );
        }

        #[tokio::test]
        async fn observe_reports_the_daemon_frame_and_closes_the_connection() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({
                        "session": "fake",
                        "observation": 7,
                        "captured_ms": 1_000,
                        "state": {
                            "move": {"requested": [0.2, 0.0, 0.0], "applied": [0.1, 0.0, 0.0], "limited_by": ["speed"]},
                            "loop": {"hz": 50.0, "missed": 2},
                            "velocities": [0.3]
                        }
                    }),
                )
                .await;
                expect_close(&mut stream).await;
            });
            let registry = ToolRegistry::with_tools(vec![Arc::new(tool(&socket))]);
            let read_only = PolicyGate::default().with_capabilities(["device-read"]);
            let result = registry
                .dispatch(&request(json!({"action": "observe"})), &read_only)
                .await;
            assert_eq!(result.state, ExecutionState::Succeeded);
            let output = result.output.structured_value().unwrap();
            assert_eq!(output["session"], "fake");
            assert_eq!(output["observation"], 7);
            assert_eq!(output["captured_ms"], 1_000);
            assert_eq!(output["state"]["move"]["requested"], json!([0.2, 0.0, 0.0]));
            assert_eq!(output["state"]["move"]["limited_by"], json!(["speed"]));
            assert_eq!(output["state"]["loop"]["hz"], 50.0);
            assert_eq!(output["state"]["velocities"], json!([0.3]));
            fake.await.unwrap();
        }

        #[tokio::test]
        async fn move_follows_official_order_and_holds_until_the_intent_deadline() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let moves = Arc::new(AtomicUsize::new(0));
            let fake_moves = Arc::clone(&moves);
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 7, "captured_ms": 1_000}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 1_500}),
                )
                .await;
                let params = reply(
                    &mut stream,
                    "agent.move",
                    json!({"action_id": "microduck_move", "accepted": true}),
                )
                .await;
                assert_eq!(params["session"], "fake");
                assert_eq!(params["lease"], "fake-lease");
                assert_eq!(params["observation"], 7);
                assert_eq!(params["sequence"], 1);
                assert_eq!(params["action_id"], "microduck_move");
                assert_eq!(params["deadline_ms"], 1_000 + MOTION_DEADLINE_HORIZON_MS);
                // The tool narrows to the daemon's f32 twist units, so the
                // wire value of 0.01 is its f32 rounding.
                assert_eq!(params["vx"], 0.01_f32);
                assert_eq!(params["vy"], 0.0_f32);
                assert_eq!(params["vyaw"], 0.0_f32);
                fake_moves.fetch_add(1, Ordering::SeqCst);
                let move_replied_at = Instant::now();
                reply(&mut stream, "agent.applied", json!({"applied": {
                    "session":"fake", "lease":"fake-lease", "action_id":"microduck_move", "sequence":1,
                    "observation":7, "applied_ms":1_005,
                }})).await;
                reply(&mut stream, "agent.observe", json!({"session":"fake", "observation":8, "captured_ms":1_010,
                    "state":{"move":{"requested":[0.01,0,0],"applied":[0.01,0,0],"limited_by":[]},"velocities":[0.1]}
                })).await;
                expect_close(&mut stream).await;
                assert!(
                    move_replied_at.elapsed() >= Duration::from_millis(MOTION_DEADLINE_HORIZON_MS),
                    "the connection must be held until the intent deadline has passed"
                );
            });
            let motion = tool(&socket);
            let output: Value =
                serde_json::from_str(&motion.execute(move_arguments()).await.unwrap()).unwrap();
            fake.await.unwrap();
            assert_eq!(moves.load(Ordering::SeqCst), 1);
            assert_eq!(output["request_status"], "accepted");
            assert_eq!(
                output["application_status"],
                "write_and_fresh_state_observed"
            );
            assert_eq!(output["write_record"]["action_id"], "microduck_move");
            assert_eq!(output["post_observation"]["observation"], 8);
            assert_eq!(output["physical_target"], "unknown");
            assert!(!output.to_string().contains("fake-lease"));
            assert_eq!(
                output["intent_deadline_ms"],
                1_000 + MOTION_DEADLINE_HORIZON_MS
            );
            assert_eq!(output["session"], "fake");
            assert_eq!(output["observation"], 7);
            assert_eq!(output["action_id"], "microduck_move");
            assert!(
                output["stopping"]
                    .as_str()
                    .unwrap()
                    .contains("does not prove physical motion")
            );
        }

        #[tokio::test]
        async fn stop_reports_only_the_cleared_velocity_intent() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 3, "captured_ms": 2_000}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 2_500}),
                )
                .await;
                let params = reply(
                    &mut stream,
                    "agent.stop",
                    json!({"action_id": "microduck_stop", "accepted": true}),
                )
                .await;
                assert_eq!(params["session"], "fake");
                assert_eq!(params["lease"], "fake-lease");
                assert_eq!(params["sequence"], 1);
                assert_eq!(params["action_id"], "microduck_stop");
                assert_eq!(params["deadline_ms"], 2_000 + MOTION_DEADLINE_HORIZON_MS);
                assert!(params.get("observation").is_none());
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session":"fake","observation":4,"captured_ms":2_005,
                        "state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}
                    }),
                )
                .await;
                expect_close(&mut stream).await;
            });
            let motion = tool(&socket);
            let output: Value =
                serde_json::from_str(&motion.execute(json!({"action": "stop"})).await.unwrap())
                    .unwrap();
            fake.await.unwrap();
            assert_eq!(output["request_status"], "accepted");
            assert_eq!(output["application_status"], "velocity_intent_cleared");
            assert_eq!(output["safe_state"], "unconfirmed");
            assert_eq!(
                output["feedback_status"],
                "intent_clear_and_fresh_state_observed"
            );
            assert!(
                output["stopping"]
                    .as_str()
                    .unwrap()
                    .contains("does not prove physical stopping")
            );
        }

        #[tokio::test]
        async fn mismatched_write_or_stale_state_never_completes_or_resends_the_move() {
            for fault in [
                "action",
                "session",
                "lease",
                "sequence",
                "observation",
                "write_time",
                "old_state",
                "old_state_session",
                "missing_state",
                "different_intent",
            ] {
                let directory = tempfile::tempdir().unwrap();
                let socket = directory.path().join("robotd.sock");
                let listener = UnixListener::bind(&socket).unwrap();
                let fake = tokio::spawn(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(stream);
                    reply(
                        &mut stream,
                        "agent.observe",
                        json!({"session":"fake","observation":7,"captured_ms":1_000}),
                    )
                    .await;
                    reply(
                        &mut stream,
                        "agent.acquire",
                        json!({"session":"fake","lease":"private-lease","expires_ms":1_500}),
                    )
                    .await;
                    reply(
                        &mut stream,
                        "agent.move",
                        json!({"action_id":"microduck_move","accepted":true}),
                    )
                    .await;
                    let mut record = json!({"session":"fake","lease":"private-lease","action_id":"microduck_move","sequence":1,"observation":7,"applied_ms":1_005});
                    match fault {
                        "action" => record["action_id"] = json!("another-action"),
                        "session" => record["session"] = json!("another-session"),
                        "lease" => record["lease"] = json!("another-lease"),
                        "sequence" => record["sequence"] = json!(2),
                        "observation" => record["observation"] = json!(6),
                        "write_time" => record["applied_ms"] = json!(999),
                        _ => {}
                    }
                    let bad_record = matches!(
                        fault,
                        "action" | "session" | "lease" | "sequence" | "observation" | "write_time"
                    );
                    for _ in 0..if bad_record { 3 } else { 1 } {
                        reply(&mut stream, "agent.applied", json!({"applied":record})).await;
                    }
                    if !bad_record {
                        let mut after = json!({"session":"fake","observation":8,"captured_ms":1_010,"state":{"move":{"requested":[0.01,0,0],"applied":[0.01,0,0]}}});
                        match fault {
                            "old_state" => after["observation"] = json!(7),
                            "old_state_session" => after["session"] = json!("another-session"),
                            "missing_state" => after["state"] = Value::Null,
                            "different_intent" => {
                                after["state"]["move"]["requested"] = json!([0.25, 0, 0])
                            }
                            _ => unreachable!(),
                        }
                        reply(&mut stream, "agent.observe", after).await;
                    }
                    expect_close(&mut stream).await;
                    assert!(
                        tokio::time::timeout(Duration::from_millis(25), listener.accept())
                            .await
                            .is_err()
                    );
                });
                let result = tool(&socket)
                    .execute_output(move_arguments())
                    .await
                    .unwrap();
                assert!(result.is_error, "{fault}");
                let [claw_api::ToolContent::Json { value }] = result.content.as_slice() else {
                    panic!("missing structured feedback");
                };
                assert_eq!(value["request_status"], "accepted");
                assert_eq!(value["application_status"], "unconfirmed");
                assert_eq!(value["physical_target"], "unknown");
                assert!(!result.text_projection().contains("private-lease"));
                fake.await.unwrap();
            }
        }

        #[tokio::test]
        async fn lost_move_acknowledgment_is_an_error_and_never_reports_success() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let moves = Arc::new(AtomicUsize::new(0));
            let fake_moves = Arc::clone(&moves);
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 1, "captured_ms": 10}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 500}),
                )
                .await;
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap()["method"],
                    "agent.move"
                );
                fake_moves.fetch_add(1, Ordering::SeqCst);
                // Drop without replying: the action result is uncertain.
            });
            let motion = tool(&socket);
            let outcome = motion.execute(move_arguments()).await;
            fake.await.unwrap();
            assert_eq!(moves.load(Ordering::SeqCst), 1);
            let error = outcome.unwrap_err();
            assert!(
                error.to_string().contains("uncertain"),
                "a lost acknowledgment must surface as uncertain: {error}"
            );
        }

        #[tokio::test]
        async fn move_over_velocity_refused_before_socket() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let motion = tool(&socket);
            for arguments in [
                json!({"action": "move", "vx": 0.2501, "vy": 0.0, "vyaw": 0.0}),
                json!({"action": "move", "vx": -0.3, "vy": 0.0, "vyaw": 0.0}),
                json!({"action": "move", "vx": 0.0, "vy": 0.4, "vyaw": 0.0}),
                json!({"action": "move", "vx": 0.0, "vy": 0.0, "vyaw": 1.0}),
            ] {
                let printed = format!("{arguments}");
                let error =
                    motion.execute(arguments).await.err().unwrap_or_else(|| {
                        panic!("an over-cap velocity must be refused: {printed}")
                    });
                match error {
                    ClawError::Tool(message) => {
                        assert!(
                            message.contains("velocity cap 0.25"),
                            "the refusal must name the daemon velocity cap: {message}"
                        );
                    }
                    other => panic!("expected ClawError::Tool, got: {other:?}"),
                }
            }
            expect_no_connection(&listener).await;
        }

        #[tokio::test]
        async fn move_uncertain_surfaces_not_retryable() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 5, "captured_ms": 900}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 1_150}),
                )
                .await;
                // Acknowledge with an identifier that does not match the sent
                // action: the acknowledgment is not trustworthy, so the result
                // of the already-sent intent is uncertain.
                reply(
                    &mut stream,
                    "agent.move",
                    json!({"action_id": "someone-else", "accepted": true}),
                )
                .await;
                expect_close(&mut stream).await;
            });
            let motion = tool(&socket);
            let error = motion.execute(move_arguments()).await.unwrap_err();
            fake.await.unwrap();
            assert!(
                error
                    .to_string()
                    .contains("must not be retried automatically"),
                "an untrustworthy acknowledgment must surface as non-retryable uncertainty: {error}"
            );
        }

        #[tokio::test]
        async fn move_output_claims_only_queue_acceptance() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 9, "captured_ms": 4_000}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 4_250}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.move",
                    json!({"action_id": "microduck_move", "accepted": true}),
                )
                .await;
                for _ in 0..3 {
                    reply(&mut stream, "agent.applied", json!({"applied":null})).await;
                }
                expect_close(&mut stream).await;
            });
            let motion = tool(&socket);
            let result = motion.execute_output(move_arguments()).await.unwrap();
            assert!(result.is_error);
            let [claw_api::ToolContent::Json { value: output }] = result.content.as_slice() else {
                panic!("expected structured move result");
            };
            fake.await.unwrap();
            assert_eq!(output["request_status"], "accepted");
            assert_eq!(output["application_status"], "unconfirmed");
            assert_eq!(output["ok"], false);
            let stopping = output["stopping"].as_str().unwrap_or_else(|| {
                panic!("move output must carry the stopping statement: {output}")
            });
            assert!(
                stopping.contains("queue acceptance does not prove physical motion"),
                "{stopping}"
            );
            for key in output.as_object().unwrap().keys() {
                assert!(
                    !matches!(
                        key.as_str(),
                        "applied" | "displacement" | "distance" | "position" | "odometry" | "pose"
                    ),
                    "move output must not carry a displacement claim, found key '{key}'"
                );
            }
        }

        #[tokio::test]
        async fn stop_ack_reports_unconfirmed_safe_state() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 6, "captured_ms": 3_000}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 3_250}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.stop",
                    json!({"action_id": "microduck_stop", "accepted": true}),
                )
                .await;
                for sequence in 7..10 {
                    reply(
                        &mut stream,
                        "agent.observe",
                        json!({"session":"fake","observation":sequence,"captured_ms":3_010}),
                    )
                    .await;
                }
                expect_close(&mut stream).await;
            });
            let motion = tool(&socket);
            let output: Value =
                serde_json::from_str(&motion.execute(json!({"action": "stop"})).await.unwrap())
                    .unwrap();
            fake.await.unwrap();
            assert_eq!(output["request_status"], "accepted");
            assert_eq!(output["application_status"], "velocity_intent_cleared");
            assert_eq!(output["safe_state"], "unconfirmed");
            assert_eq!(output["feedback_status"], "unconfirmed");
            assert_eq!(
                output["safe_state_confirmation_source"],
                "daemon_ack_clears_velocity_intent_only"
            );
            assert!(
                output["stopping"]
                    .as_str()
                    .unwrap()
                    .contains("does not prove physical stopping")
            );
        }

        #[tokio::test]
        async fn cancelled_move_closes_connection() {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("robotd.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let (moved_tx, moved_rx) = tokio::sync::oneshot::channel::<()>();
            let fake = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                reply(
                    &mut stream,
                    "agent.observe",
                    json!({"session": "fake", "observation": 2, "captured_ms": 100}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.acquire",
                    json!({"session": "fake", "lease": "fake-lease", "expires_ms": 350}),
                )
                .await;
                reply(
                    &mut stream,
                    "agent.move",
                    json!({"action_id": "microduck_move", "accepted": true}),
                )
                .await;
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let pending: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(pending["method"], "agent.applied");
                moved_tx.send(()).unwrap();
                // The intent is queued and this connection holds it. A
                // cancelled tool future must drop the connection, which is
                // the daemon-visible revoke path.
                let hold_started = Instant::now();
                expect_close(&mut stream).await;
                assert!(
                    hold_started.elapsed()
                        < Duration::from_millis(MOTION_DEADLINE_HORIZON_MS + MOTION_HOLD_MARGIN_MS),
                    "an aborted move must close the connection before the hold expires"
                );
            });
            let motion = tool(&socket);
            let handle = tokio::spawn(async move { motion.execute(move_arguments()).await });
            moved_rx.await.unwrap();
            // The peer observed the follow-up read, so ACK consumption is proven.
            handle.abort();
            let outcome = handle.await;
            let cancelled = matches!(outcome, Err(ref join_error) if join_error.is_cancelled());
            assert!(
                cancelled,
                "the move future must have been cancelled: {outcome:?}"
            );
            fake.await.unwrap();
        }
        struct FixedMotionScope {
            owner: Arc<()>,
            other_owner: Arc<()>,
            move_budget: claw_api::TaskBudget,
            stop_budget: claw_api::TaskBudget,
        }

        #[async_trait]
        impl MotionScopeResolver for FixedMotionScope {
            async fn resolve_motion_scope(
                &self,
                context: &ToolExecutionContext,
                arguments: &Value,
            ) -> Result<MotionScope> {
                let owner: Arc<dyn Send + Sync> = if context.trace_id == "other-owner" {
                    self.other_owner.clone()
                } else {
                    self.owner.clone()
                };
                let budget = if arguments["action"] == "move" {
                    self.move_budget.clone()
                } else {
                    self.stop_budget.clone()
                };
                Ok(MotionScope::new(
                    owner,
                    context.snapshot_fingerprint.clone().unwrap(),
                    budget,
                ))
            }
        }

        struct MovingFixture {
            _directory: tempfile::TempDir,
            listener: UnixListener,
            stream: BufReader<UnixStream>,
            tool: Arc<MicroduckMotionTool>,
            resolver: Arc<FixedMotionScope>,
            movement: tokio::task::JoinHandle<Result<ToolOutput>>,
        }

        impl Drop for MovingFixture {
            fn drop(&mut self) {
                self.movement.abort();
            }
        }

        fn motion_context(trace: &str, action: &str, snapshot: &str) -> ToolExecutionContext {
            ToolExecutionContext::new(trace, action)
                .with_run_id(Some(format!("graph:{action}")))
                .with_snapshot_fingerprint(Some(snapshot.into()))
        }

        async fn moving_fixture() -> MovingFixture {
            moving_fixture_with_feedback(true).await
        }

        async fn moving_fixture_with_feedback(complete_feedback: bool) -> MovingFixture {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("agent.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let tool = Arc::new(tool(&socket));
            let new_budget = || {
                claw_api::TaskBudget::new(claw_api::ResourceLimits::default(), Instant::now())
                    .unwrap()
            };
            let resolver = Arc::new(FixedMotionScope {
                owner: Arc::new(()),
                other_owner: Arc::new(()),
                move_budget: new_budget(),
                stop_budget: new_budget(),
            });
            tool.bind_scope_resolver(resolver.clone()).unwrap();
            let motion_tool = tool.clone();
            let movement = tokio::spawn(async move {
                motion_tool
                    .execute_output_with_context(
                        move_arguments(),
                        &motion_context("move-owner", "original-move", "snapshot"),
                    )
                    .await
            });
            let (stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut stream = BufReader::new(stream);
            reply(
                &mut stream,
                "agent.observe",
                json!({"session":"boot","observation":4,"captured_ms":1000}),
            )
            .await;
            reply(
                &mut stream,
                "agent.acquire",
                json!({"session":"boot","lease":"original-lease","expires_ms":2000}),
            )
            .await;
            let action = reply(
                &mut stream,
                "agent.move",
                json!({"action_id":"original-move","accepted":true}),
            )
            .await;
            assert_eq!(action["sequence"], 1);
            if complete_feedback {
                reply(&mut stream, "agent.applied", json!({"applied":{"session":"boot","lease":"original-lease","action_id":"original-move","sequence":1,"observation":4,"applied_ms":1010}})).await;
                reply(&mut stream, "agent.observe", json!({"session":"boot","observation":5,"captured_ms":1020,"state":{"move":{"requested":[0.01,0,0],"applied":[0.01,0,0]}}})).await;
            } else {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let pending: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(pending["method"], "agent.applied");
            }
            MovingFixture {
                _directory: directory,
                listener,
                stream,
                tool,
                resolver,
                movement,
            }
        }

        async fn finish_motion(fixture: &mut MovingFixture) -> Result<ToolOutput> {
            match tokio::time::timeout(Duration::from_secs(2), &mut fixture.movement).await {
                Ok(result) => result.unwrap(),
                Err(error) => {
                    fixture.movement.abort();
                    let _ = (&mut fixture.movement).await;
                    panic!("motion failed to drain: {error}");
                }
            }
        }

        async fn cancel_motion(fixture: &mut MovingFixture) {
            fixture.movement.abort();
            assert!((&mut fixture.movement).await.unwrap_err().is_cancelled());
        }

        async fn assert_held_socket_silent(fixture: &mut MovingFixture) {
            let mut line = String::new();
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(25),
                    fixture.stream.read_line(&mut line)
                )
                .await
                .is_err()
            );
            expect_no_connection(&fixture.listener).await;
        }

        async fn expect_revocation(stream: &mut BufReader<UnixStream>) {
            let mut line = String::new();
            match stream.read_line(&mut line).await {
                Ok(0) => {}
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                other => panic!("original motion socket did not close: {other:?}, {line:?}"),
            }
        }

        #[tokio::test]
        async fn stop_uses_original_connection_and_next_sequence() {
            let mut fixture = moving_fixture().await;
            let context = motion_context("authorized-stop", "new-stop", "snapshot");
            let tool = fixture.tool.clone();
            let stopping = tool.execute_output_with_context(json!({"action":"stop"}), &context);
            let daemon = async {
                reply(
                    &mut fixture.stream,
                    "agent.observe",
                    json!({"session":"boot","observation":6,"captured_ms":1030}),
                )
                .await;
                let params = reply(
                    &mut fixture.stream,
                    "agent.stop",
                    json!({"action_id":"new-stop","accepted":true}),
                )
                .await;
                assert_eq!(params["sequence"], 2);
                assert_eq!(params["lease"], "original-lease");
                assert_eq!(params["session"], "boot");
                reply(&mut fixture.stream, "agent.observe", json!({"session":"boot","observation":7,"captured_ms":1040,"state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}})).await;
            };
            let (result, ()) = tokio::join!(stopping, daemon);
            let output = result.unwrap();
            let result = output.structured_value().unwrap();
            assert_eq!(result["controlled_action_id"], "original-move");
            assert_eq!(result["control_source"], "original_connection");
            assert_eq!(
                result["feedback_status"],
                "intent_clear_and_fresh_state_observed"
            );
            assert_eq!(result["safe_state"], "unconfirmed");
            assert!(!finish_motion(&mut fixture).await.unwrap().is_error);
            tokio::time::timeout(
                Duration::from_secs(2),
                expect_revocation(&mut fixture.stream),
            )
            .await
            .unwrap();
            expect_no_connection(&fixture.listener).await;
        }

        fn reserve_stop(fixture: &MovingFixture, context: ToolExecutionContext) -> StopHandoff {
            fixture
                .tool
                .reserve_stop_handoff(
                    MotionScope::new(
                        fixture.resolver.owner.clone(),
                        "snapshot".into(),
                        fixture.resolver.stop_budget.clone(),
                    ),
                    context,
                )
                .unwrap()
                .unwrap()
        }

        #[tokio::test]
        async fn reserved_stop_survives_natural_holder_expiry_without_early_io() {
            let mut fixture = moving_fixture().await;
            let context = motion_context("authorized-stop", "prepared-stop", "snapshot");
            let _handoff = reserve_stop(&fixture, context.clone());
            assert!(!finish_motion(&mut fixture).await.unwrap().is_error);
            assert_held_socket_silent(&mut fixture).await;
            let tool = fixture.tool.clone();
            let stopping = tool.execute_output_with_context(json!({"action":"stop"}), &context);
            let daemon = async {
                reply(
                    &mut fixture.stream,
                    "agent.observe",
                    json!({"session":"boot","observation":6,"captured_ms":1400}),
                )
                .await;
                let params = reply(
                    &mut fixture.stream,
                    "agent.stop",
                    json!({"action_id":"prepared-stop","accepted":true}),
                )
                .await;
                assert_eq!(params["session"], "boot");
                assert_eq!(params["lease"], "original-lease");
                assert_eq!(params["sequence"], 2);
                reply(&mut fixture.stream, "agent.observe", json!({"session":"boot","observation":7,"captured_ms":1410,"state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}})).await;
                expect_revocation(&mut fixture.stream).await;
            };
            let (result, ()) = tokio::join!(stopping, daemon);
            let output = result.unwrap();
            assert_eq!(
                output.structured_value().unwrap()["controlled_action_id"],
                "original-move"
            );
            expect_no_connection(&fixture.listener).await;
            assert!(
                tool.execute_output_with_context(json!({"action":"stop"}), &context)
                    .await
                    .is_err()
            );
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn dropped_stop_reservation_or_aborted_move_never_reconnects() {
            for abort_move in [false, true] {
                let mut fixture = moving_fixture().await;
                let context = motion_context("authorized-stop", "released-stop", "snapshot");
                let handoff = reserve_stop(&fixture, context.clone());
                if abort_move {
                    cancel_motion(&mut fixture).await;
                } else {
                    // A daemon reply alone does not prove the move consumed its feedback.
                    let live = fixture.tool.active_connection().unwrap().unwrap();
                    let feedback_finished = live.connection.lock().await;
                    drop(feedback_finished);
                    drop(handoff);
                    finish_motion(&mut fixture).await.unwrap();
                }
                tokio::time::timeout(
                    Duration::from_secs(1),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
                assert!(
                    fixture
                        .tool
                        .execute_output_with_context(json!({"action":"stop"}), &context)
                        .await
                        .is_err()
                );
                expect_no_connection(&fixture.listener).await;
            }
        }

        #[tokio::test]
        async fn stop_handoff_deadline_closes_socket_while_preparation_waits() {
            let mut fixture = moving_fixture().await;
            let context = motion_context("authorized-stop", "expired-handoff", "snapshot");
            let handoff = reserve_stop(&fixture, context.clone());
            let deadline = handoff.reservation.deadline;
            let monitor = handoff.monitor();
            let preparation = async {
                finish_motion(&mut fixture).await.unwrap();
                assert_held_socket_silent(&mut fixture).await;
                tokio::time::timeout(
                    Duration::from_secs(3),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
            };
            monitor.run(preparation, None).await;
            assert!(Instant::now() >= deadline);
            assert!(
                fixture
                    .tool
                    .execute_output_with_context(json!({"action":"stop"}), &context)
                    .await
                    .is_err()
            );
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn stop_handoff_cancellation_closes_socket_before_prepared_dispatch() {
            let mut fixture = moving_fixture().await;
            let context = motion_context("authorized-stop", "cancelled-handoff", "snapshot");
            let handoff = reserve_stop(&fixture, context.clone());
            finish_motion(&mut fixture).await.unwrap();
            let (cancel, cancelled) = tokio::sync::watch::channel(false);
            let preparation = async {
                cancel.send_replace(true);
                tokio::time::timeout(
                    Duration::from_secs(1),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
            };
            handoff.monitor().run(preparation, Some(cancelled)).await;
            assert!(
                fixture
                    .tool
                    .execute_output_with_context(json!({"action":"stop"}), &context)
                    .await
                    .is_err()
            );
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn stop_handoff_cancellation_drops_move_feedback_rpc_holding_the_socket() {
            let mut fixture = moving_fixture_with_feedback(false).await;
            let context = motion_context("authorized-stop", "cancel-feedback-stop", "snapshot");
            let handoff = reserve_stop(&fixture, context.clone());
            let (cancel, cancelled) = tokio::sync::watch::channel(false);
            let preparation = async {
                cancel.send_replace(true);
                tokio::time::timeout(
                    Duration::from_secs(1),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
                assert!(finish_motion(&mut fixture).await.is_err());
            };
            handoff.monitor().run(preparation, Some(cancelled)).await;
            assert!(
                fixture
                    .tool
                    .execute_output_with_context(json!({"action":"stop"}), &context)
                    .await
                    .is_err()
            );
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn stop_handoff_rejects_changed_trace_action_run_or_snapshot_before_io() {
            let mut fixture = moving_fixture().await;
            let context = motion_context("authorized-stop", "identity-stop", "snapshot");
            let handoff = reserve_stop(&fixture, context.clone());
            for changed in [
                motion_context("other-trace", "identity-stop", "snapshot"),
                motion_context("authorized-stop", "other-action", "snapshot"),
                context.clone().with_run_id(Some("other-graph".into())),
                motion_context("authorized-stop", "identity-stop", "changed"),
            ] {
                assert!(
                    fixture
                        .tool
                        .execute_output_with_context(json!({"action":"stop"}), &changed)
                        .await
                        .is_err()
                );
                assert_held_socket_silent(&mut fixture).await;
            }
            assert!(
                !handoff
                    .reservation
                    .consumed
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            drop(handoff);
            finish_motion(&mut fixture).await.unwrap();
        }

        #[tokio::test]
        async fn stop_other_owner_or_snapshot_cannot_borrow_the_connection() {
            let mut fixture = moving_fixture().await;
            for context in [
                motion_context("other-owner", "other-stop", "snapshot"),
                motion_context("authorized-stop", "other-snapshot", "changed"),
            ] {
                assert!(matches!(
                    fixture
                        .tool
                        .execute_output_with_context(json!({"action":"stop"}), &context)
                        .await,
                    Err(ClawError::PermissionDenied(_))
                ));
                assert_held_socket_silent(&mut fixture).await;
            }
            cancel_motion(&mut fixture).await;
            tokio::time::timeout(
                Duration::from_secs(2),
                expect_revocation(&mut fixture.stream),
            )
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn cancelled_original_budget_blocks_stop_before_socket_io() {
            let mut fixture = moving_fixture().await;
            fixture.resolver.move_budget.cancel();
            let result = fixture
                .tool
                .execute_output_with_context(
                    json!({"action":"stop"}),
                    &motion_context("authorized-stop", "cancelled-stop", "snapshot"),
                )
                .await;
            assert!(matches!(result, Err(ClawError::ResourceLimit(_))));
            assert_held_socket_silent(&mut fixture).await;
            cancel_motion(&mut fixture).await;
            tokio::time::timeout(
                Duration::from_secs(2),
                expect_revocation(&mut fixture.stream),
            )
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn lost_stop_ack_retires_original_connection_without_resending() {
            let mut fixture = moving_fixture().await;
            let tool = fixture.tool.clone();
            let context = motion_context("authorized-stop", "lost-stop", "snapshot");
            let stopping = tool.execute_output_with_context(json!({"action":"stop"}), &context);
            let daemon = async {
                reply(
                    &mut fixture.stream,
                    "agent.observe",
                    json!({"session":"boot","observation":6,"captured_ms":1030}),
                )
                .await;
                let mut line = String::new();
                fixture.stream.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "agent.stop");
                assert_eq!(request["params"]["sequence"], 2);
                // Keep the socket open without an ACK: the original SDK timeout
                // must close it, with no second stop or acquire frame.
                tokio::time::timeout(
                    Duration::from_secs(2),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
            };
            let (result, ()) = tokio::join!(stopping, daemon);
            assert!(result.is_err());
            finish_motion(&mut fixture).await.unwrap();
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn cancelling_original_future_interrupts_waiting_stop_and_closes_socket() {
            let mut fixture = moving_fixture().await;
            let tool = fixture.tool.clone();
            let stopping = tokio::spawn(async move {
                tool.execute_output_with_context(
                    json!({"action":"stop"}),
                    &motion_context("authorized-stop", "cancel-stop", "snapshot"),
                )
                .await
            });
            reply(
                &mut fixture.stream,
                "agent.observe",
                json!({"session":"boot","observation":6,"captured_ms":1030}),
            )
            .await;
            let mut line = String::new();
            fixture.stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.stop");
            cancel_motion(&mut fixture).await;
            assert!(
                tokio::time::timeout(Duration::from_secs(2), stopping)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_err()
            );
            tokio::time::timeout(
                Duration::from_secs(2),
                expect_revocation(&mut fixture.stream),
            )
            .await
            .unwrap();
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn cancelling_stop_future_closes_original_rpc_without_replay() {
            for after_stop_frame in [false, true] {
                let mut fixture = moving_fixture().await;
                let tool = fixture.tool.clone();
                let mut stopping = tokio::spawn(async move {
                    tool.execute_output_with_context(
                        json!({"action":"stop"}),
                        &motion_context("authorized-stop", "cancelled-stop", "snapshot"),
                    )
                    .await
                });
                let mut line = String::new();
                fixture.stream.read_line(&mut line).await.unwrap();
                let observation: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(observation["method"], "agent.observe");
                if after_stop_frame {
                    fixture.stream.get_mut().write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":observation["id"],"result":{"session":"boot","observation":6,"captured_ms":1030}})).as_bytes()).await.unwrap();
                    line.clear();
                    fixture.stream.read_line(&mut line).await.unwrap();
                    let stop: Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(stop["method"], "agent.stop");
                    assert_eq!(stop["params"]["sequence"], 2);
                }
                stopping.abort();
                assert!((&mut stopping).await.unwrap_err().is_cancelled());
                tokio::time::timeout(
                    Duration::from_secs(2),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
                assert!(
                    fixture
                        .tool
                        .execute_output_with_context(
                            json!({"action":"stop"}),
                            &motion_context("authorized-stop", "cancelled-stop", "snapshot")
                        )
                        .await
                        .is_err()
                );
                expect_no_connection(&fixture.listener).await;
                finish_motion(&mut fixture).await.unwrap();
            }
        }

        #[tokio::test]
        async fn stale_motion_cleanup_cannot_remove_a_new_holder() {
            let mut fixture = moving_fixture().await;
            let old = fixture.tool.active_connection().unwrap().unwrap();
            let delayed = MotionLifetime {
                location: &fixture.tool.active,
                connection: old,
                transferred: false,
            };
            fixture.movement.abort();
            assert!((&mut fixture.movement).await.unwrap_err().is_cancelled());
            tokio::time::timeout(
                Duration::from_secs(2),
                expect_revocation(&mut fixture.stream),
            )
            .await
            .unwrap();
            let (client, _) = tokio::join!(
                AgentClient::connect(&fixture.tool.socket, Duration::from_secs(1)),
                fixture.listener.accept()
            );
            let (owned, _) = tokio::sync::watch::channel(true);
            let (stopped, _) = tokio::sync::watch::channel(false);
            let new = Arc::new(LiveMotion {
                scope: Some(MotionScope::new(
                    fixture.resolver.owner.clone(),
                    "snapshot".into(),
                    fixture.resolver.stop_budget.clone(),
                )),
                action_id: "new-move".into(),
                lease: Lease {
                    session: "new-session".into(),
                    lease: "new-lease".into(),
                    expires_ms: 2000,
                },
                intent_ends_at: Instant::now() + Duration::from_millis(250),
                connection: tokio::sync::Mutex::new(MotionConnection {
                    client: Some(client.unwrap()),
                    next_sequence: 2,
                }),
                owned,
                stopped,
                stop_handoff: std::sync::Mutex::new(None),
            });
            let _new_owner = fixture.tool.publish_connection(new.clone()).unwrap();
            drop(delayed);
            assert!(Arc::ptr_eq(
                &fixture.tool.active_connection().unwrap().unwrap(),
                &new
            ));
            assert!(*new.owned.borrow());
        }

        #[tokio::test]
        async fn stop_cannot_extend_the_original_intent_deadline() {
            let mut fixture = moving_fixture().await;
            tokio::time::sleep(Duration::from_millis(251)).await;
            let result = fixture
                .tool
                .execute_output_with_context(
                    json!({"action":"stop"}),
                    &motion_context("authorized-stop", "expired-stop", "snapshot"),
                )
                .await;
            assert!(matches!(result, Err(ClawError::Tool(_))), "{result:?}");
            cancel_motion(&mut fixture).await;
            tokio::time::timeout(
                Duration::from_secs(2),
                expect_revocation(&mut fixture.stream),
            )
            .await
            .unwrap();
            expect_no_connection(&fixture.listener).await;
        }

        #[tokio::test]
        async fn changed_daemon_session_revokes_the_original_connection_before_stop() {
            let mut fixture = moving_fixture().await;
            let tool = fixture.tool.clone();
            let context = motion_context("authorized-stop", "changed-session-stop", "snapshot");
            let stopping = tool.execute_output_with_context(json!({"action":"stop"}), &context);
            let daemon = async {
                reply(
                    &mut fixture.stream,
                    "agent.observe",
                    json!({"session":"restarted","observation":6,"captured_ms":1030}),
                )
                .await;
                tokio::time::timeout(
                    Duration::from_secs(2),
                    expect_revocation(&mut fixture.stream),
                )
                .await
                .unwrap();
            };
            let (result, ()) = tokio::join!(stopping, daemon);
            assert!(matches!(result, Err(ClawError::Tool(_))), "{result:?}");
            finish_motion(&mut fixture).await.unwrap();
            expect_no_connection(&fixture.listener).await;
        }
    }
}
