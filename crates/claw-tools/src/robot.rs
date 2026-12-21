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
