//! Runtime integration for the robot control watchdog.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use claw_api::{
    RobotAckStage as ApiRobotAckStage, RobotAssuranceMode, RobotCapabilities, RobotDiagnostics,
    RobotOperatingState, RobotProtocolMode, Tool,
};
use claw_config::{RobotConfig, RobotTransportConfig};
use claw_device_bridge::tcp::{TcpDevice, TcpDeviceConfig};
use claw_device_bridge::{
    Device, RobotAckStage as DeviceRobotAckStage, RobotCommand, RobotController,
    RobotControllerOptions, RobotDeviceCapabilities, RobotError, RobotLimits, RobotStatus,
    SafetyEnvelope,
};
use claw_tools::RobotTool;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

use crate::{ComponentHealth, HeartbeatConfig, HeartbeatManager};

const SHUTDOWN_STOP_ATTEMPTS: usize = 3;
const SHUTDOWN_RETRY_DELAY: Duration = Duration::from_millis(10);

type SafetyStopFuture = Pin<Box<dyn Future<Output = Result<(), RobotError>> + Send>>;
type SafetyStopDispatcher = Arc<dyn Fn(String) -> SafetyStopFuture + Send + Sync>;

/// Owns the configured robot connection, telemetry loop, watchdog, and agent tool.
pub struct RobotRuntime {
    brain: Arc<RobotBrain>,
    heartbeat: Arc<HeartbeatManager>,
    tool: Arc<dyn Tool>,
}

impl RobotRuntime {
    pub async fn connect(config: &RobotConfig) -> Result<Self, RobotError> {
        let brain = Arc::new(RobotBrain::connect(config).await?);
        let heartbeat = Arc::new(HeartbeatManager::new(HeartbeatConfig {
            interval: Duration::from_millis((config.telemetry_timeout_ms / 2).max(1)),
            check_timeout: Duration::from_millis(config.command_timeout_ms),
            failure_threshold: 1,
        }));
        let tool = if let Some(robot_id) = &config.robot_id {
            let tool = RobotTool::with_host_binding(
                Arc::clone(&brain.controller),
                config.owner.clone(),
                robot_id.clone(),
            )
            .map_err(|error| RobotError::InvalidConfig(error.to_string()))?;
            brain.register(&heartbeat).await;
            Arc::new(tool) as Arc<dyn Tool>
        } else {
            brain.attach(&heartbeat, config.owner.clone()).await
        };
        brain.start().await;
        heartbeat.start().await;
        Ok(Self {
            brain,
            heartbeat,
            tool,
        })
    }

    #[must_use]
    pub fn tool(&self) -> Arc<dyn Tool> {
        Arc::clone(&self.tool)
    }

    pub async fn status(&self) -> RobotStatus {
        self.brain.status().await
    }

    /// Return a bounded, presentation-neutral robot diagnostics projection.
    pub async fn diagnostics(&self) -> RobotDiagnostics {
        self.brain.diagnostics().await
    }

    pub async fn shutdown(&self) -> Result<(), RobotError> {
        if self.brain.requires_trusted_stop_context() {
            return Err(RobotError::Shutdown(
                "guarded/V2 robot shutdown requires a trusted runtime snapshot and safety dispatcher"
                    .to_string(),
            ));
        }
        self.heartbeat.stop().await;
        self.brain.stop().await
    }

    /// Stop the watchdog and close a robot connection after a V2 SafeState ACK
    /// has already been proved by the runtime execution path.
    pub(crate) async fn shutdown_after_safe_stop(&self) -> Result<(), RobotError> {
        self.heartbeat.stop().await;
        self.brain.close_after_safe_stop().await
    }

    pub(crate) fn requires_trusted_stop_context(&self) -> bool {
        self.brain.requires_trusted_stop_context()
    }

    pub(crate) fn set_safety_stop_dispatcher<F, Fut>(&self, dispatcher: F)
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), RobotError>> + Send + 'static,
    {
        self.brain.set_safety_stop_dispatcher(dispatcher);
    }

    pub(crate) fn set_safety_snapshot_fingerprint(&self, fingerprint: &str) {
        self.brain.set_safety_snapshot_fingerprint(fingerprint);
    }
}

/// Connects the robot safety watchdog to the runtime heartbeat.
pub struct RobotBrain {
    controller: Arc<RobotController>,
    telemetry_task: Mutex<Option<JoinHandle<()>>>,
    shutdown_tx: watch::Sender<bool>,
    safety_snapshot_fingerprint: Arc<StdMutex<Option<String>>>,
    safety_stop_dispatcher: Arc<StdMutex<Option<SafetyStopDispatcher>>>,
}

impl RobotBrain {
    /// Connect a configured transport and construct the safety controller.
    pub async fn connect(config: &RobotConfig) -> Result<Self, RobotError> {
        Self::validate_config(config)?;
        if config.assurance_mode == RobotAssuranceMode::Guarded
            && config.protocol_mode == RobotProtocolMode::V1
        {
            return Err(RobotError::InvalidConfig(
                "guarded robot assurance requires protocol V2".to_string(),
            ));
        }
        let RobotTransportConfig::Tcp { addr } = config.transport;
        let mut device = TcpDevice::new(TcpDeviceConfig {
            addr,
            name: "robot".to_string(),
        });
        device.connect().await?;
        let device: Arc<dyn Device> = Arc::new(device);
        let limits = RobotLimits {
            max_linear_mm_s: config.max_linear_mm_s,
            max_angular_mdeg_s: config.max_angular_mdeg_s,
            max_motion_duration: Duration::from_millis(config.max_motion_duration_ms),
            lease_duration: Duration::from_millis(config.lease_duration_ms),
            telemetry_timeout: Duration::from_millis(config.telemetry_timeout_ms),
            command_timeout: Duration::from_millis(config.command_timeout_ms),
        };
        // Keep the legacy envelope defaults for omitted fields, then overlay
        // only the explicitly configured Guarded proofs.  This preserves the
        // old V1/Legacy behavior while ensuring a Guarded action cannot infer
        // acceleration, jerk, clearance, or telemetry-age guarantees.
        let mut safety_envelope = SafetyEnvelope::from_limits(&limits);
        safety_envelope.max_acceleration_mm_s2 = config.max_acceleration_mm_s2;
        safety_envelope.max_deceleration_mm_s2 = config.max_deceleration_mm_s2;
        safety_envelope.max_jerk_mm_s3 = config.max_jerk_mm_s3;
        safety_envelope.min_clearance_mm = config.min_clearance_mm;
        safety_envelope.safety_margin_mm = config.safety_margin_mm;
        safety_envelope.max_telemetry_age_ms = config.max_telemetry_age_ms;
        safety_envelope.max_device_timestamp_age_ms = config.max_device_timestamp_age_ms;
        let controller = Arc::new(RobotController::with_host_verified_backend(
            device,
            limits,
            RobotControllerOptions {
                assurance_mode: config.assurance_mode,
                protocol_mode: config.protocol_mode,
                safety_envelope,
            },
            false,
        ));
        if config.assurance_mode == RobotAssuranceMode::Guarded
            || config.protocol_mode == RobotProtocolMode::V2
        {
            let device_capabilities = match controller.negotiate_capabilities().await {
                Ok(capabilities) => capabilities,
                Err(error) => {
                    let _ = controller.disconnect().await;
                    return Err(RobotError::UnsupportedCapability(format!(
                        "robot capability handshake failed: {error}"
                    )));
                }
            };
            let capabilities = Self::map_capabilities(&device_capabilities);
            if !capabilities.supports_protocol(config.protocol_mode)
                || (config.assurance_mode.requires_guarded_capabilities()
                    && !capabilities.supports_guarded())
            {
                let _ = controller.disconnect().await;
                return Err(RobotError::UnsupportedCapability(
                    "requested robot assurance/protocol is not supported by the device".to_string(),
                ));
            }
        }
        Ok(Self::new(controller))
    }

    #[must_use]
    pub fn new(controller: Arc<RobotController>) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            controller,
            telemetry_task: Mutex::new(None),
            shutdown_tx,
            safety_snapshot_fingerprint: Arc::new(StdMutex::new(None)),
            safety_stop_dispatcher: Arc::new(StdMutex::new(None)),
        }
    }

    pub(crate) fn requires_trusted_stop_context(&self) -> bool {
        self.controller.assurance_mode() == RobotAssuranceMode::Guarded
            || self.controller.protocol_mode() == RobotProtocolMode::V2
    }

    pub(crate) fn set_safety_stop_dispatcher<F, Fut>(&self, dispatcher: F)
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), RobotError>> + Send + 'static,
    {
        let dispatcher: SafetyStopDispatcher =
            Arc::new(move |snapshot| Box::pin(dispatcher(snapshot)));
        if let Ok(mut slot) = self.safety_stop_dispatcher.lock() {
            *slot = Some(dispatcher);
        }
    }

    pub(crate) fn set_safety_snapshot_fingerprint(&self, fingerprint: &str) {
        if let Ok(mut slot) = self.safety_snapshot_fingerprint.lock() {
            *slot = (!fingerprint.trim().is_empty()).then(|| fingerprint.to_string());
        }
    }

    fn safety_context(&self) -> (Option<String>, Option<SafetyStopDispatcher>) {
        let snapshot = self
            .safety_snapshot_fingerprint
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        let dispatcher = self
            .safety_stop_dispatcher
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        (snapshot, dispatcher)
    }

    /// Start continuous telemetry ingestion. Safe to call more than once.
    pub async fn start(&self) {
        let mut task = self.telemetry_task.lock().await;
        if task.is_some() {
            return;
        }
        let controller = Arc::clone(&self.controller);
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        *task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = controller.poll_telemetry() => {
                        if result.is_err() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        }));
    }

    /// Stop telemetry ingestion and wait for the background task to exit.
    pub async fn stop(&self) -> Result<(), RobotError> {
        if self.requires_trusted_stop_context() {
            return Err(RobotError::Shutdown(
                "guarded/V2 robot stop requires a trusted runtime snapshot and safety dispatcher"
                    .to_string(),
            ));
        }
        self.stop_telemetry_task().await;
        self.stop_with_retry().await?;
        self.controller.disconnect().await
    }

    async fn stop_telemetry_task(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.telemetry_task.lock().await.take() {
            let _ = task.await;
        }
    }

    pub(crate) async fn close_after_safe_stop(&self) -> Result<(), RobotError> {
        self.stop_telemetry_task().await;
        self.controller.disconnect().await
    }

    pub async fn check_health(&self) -> ComponentHealth {
        let (snapshot, dispatcher) = self.safety_context();
        Self::check_controller_with_context(Arc::clone(&self.controller), snapshot, dispatcher)
            .await
    }

    pub async fn status(&self) -> RobotStatus {
        self.controller.status().await
    }

    /// Return a bounded diagnostics projection without exposing raw telemetry
    /// frames or transport internals to presentation adapters.
    pub async fn diagnostics(&self) -> RobotDiagnostics {
        let status = self.controller.status().await;
        let capabilities = self
            .controller
            .capabilities()
            .await
            .as_ref()
            .map(Self::map_capabilities)
            .unwrap_or_else(RobotCapabilities::legacy);
        let controller_diagnostics = self.controller.diagnostics().await;
        let mut diagnostics = Self::diagnostics_for_status(&status, capabilities);
        diagnostics.last_command_sequence = controller_diagnostics.last_command_sequence;
        diagnostics.command_attempts = controller_diagnostics.command_attempts;
        diagnostics.duplicate_commands_rejected =
            controller_diagnostics.duplicate_commands_rejected;
        diagnostics.protocol_rejections = controller_diagnostics.protocol_rejections;
        diagnostics.last_ack_stage = controller_diagnostics
            .last_ack_stage
            .map(Self::map_ack_stage);
        diagnostics
    }

    pub(crate) fn validate_config(config: &RobotConfig) -> Result<(), RobotError> {
        if let Some(robot_id) = &config.robot_id {
            RobotTool::validate_host_robot_id(robot_id)
                .map_err(|error| RobotError::InvalidConfig(error.to_string()))?;
        }
        if config.owner.trim().is_empty()
            || config.max_linear_mm_s <= 0
            || config.max_angular_mdeg_s <= 0
            || config.max_motion_duration_ms == 0
            || config.lease_duration_ms == 0
            || config.telemetry_timeout_ms == 0
            || config.command_timeout_ms == 0
        {
            return Err(RobotError::InvalidConfig(
                "owner, limits, and timeouts must be non-zero".to_string(),
            ));
        }
        if config.assurance_mode == RobotAssuranceMode::Guarded {
            let required = [
                ("max_acceleration_mm_s2", config.max_acceleration_mm_s2),
                ("max_deceleration_mm_s2", config.max_deceleration_mm_s2),
                ("max_jerk_mm_s3", config.max_jerk_mm_s3),
                ("min_clearance_mm", config.min_clearance_mm),
                ("safety_margin_mm", config.safety_margin_mm),
                ("max_telemetry_age_ms", config.max_telemetry_age_ms),
                (
                    "max_device_timestamp_age_ms",
                    config.max_device_timestamp_age_ms,
                ),
            ];
            let missing = required
                .iter()
                .filter_map(|(name, value)| value.is_none().then_some(*name))
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                return Err(RobotError::InvalidConfig(format!(
                    "guarded robot requires explicit safety envelope fields: {}",
                    missing.join(", ")
                )));
            }

            let invalid_zero = required
                .iter()
                .filter_map(|(name, value)| (*value == Some(0)).then_some(*name))
                .collect::<Vec<_>>();
            if !invalid_zero.is_empty() {
                return Err(RobotError::InvalidConfig(format!(
                    "guarded safety envelope fields must be positive: {}",
                    invalid_zero.join(", ")
                )));
            }

            if config
                .max_telemetry_age_ms
                .is_some_and(|age| u64::from(age) > config.telemetry_timeout_ms)
                || config
                    .max_device_timestamp_age_ms
                    .is_some_and(|age| u64::from(age) > config.telemetry_timeout_ms)
            {
                return Err(RobotError::InvalidConfig(
                    "guarded telemetry age limits cannot exceed telemetry_timeout_ms".to_string(),
                ));
            }
            if config
                .min_clearance_mm
                .zip(config.safety_margin_mm)
                .and_then(|(clearance, margin)| clearance.checked_add(margin))
                .is_none()
            {
                return Err(RobotError::InvalidConfig(
                    "guarded clearance and safety margin overflow the bounded envelope".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn diagnostics_for_status(
        status: &RobotStatus,
        capabilities: RobotCapabilities,
    ) -> RobotDiagnostics {
        let last_protective_stop_reason = if status.emergency_stopped {
            Some("emergency_stop_latched".to_string())
        } else if status.safety_stop_latched {
            Some("safety_stop_latched".to_string())
        } else if status.stop_pending {
            Some("stop_pending".to_string())
        } else {
            None
        };
        RobotDiagnostics {
            assurance_mode: status.assurance_mode,
            protocol_mode: status.protocol_mode,
            operating_state: status.operating_state,
            connected: status.connected,
            telemetry_fresh: status.telemetry_fresh,
            lease_active: status.lease_active,
            telemetry_sequence: status
                .telemetry
                .as_ref()
                .map(|telemetry| telemetry.sequence),
            capabilities: capabilities.clone(),
            capabilities_ready: status.capabilities_ready,
            last_command_sequence: None,
            command_attempts: 0,
            duplicate_commands_rejected: 0,
            protocol_rejections: 0,
            last_ack_stage: None,
            device_id: (!capabilities.device_id.is_empty()).then(|| capabilities.device_id.clone()),
            firmware_version: capabilities.firmware_version.clone(),
            device_session_id: (!capabilities.session_id.is_empty())
                .then(|| capabilities.session_id.clone()),
            last_protective_stop_reason,
        }
    }

    fn map_capabilities(capabilities: &RobotDeviceCapabilities) -> RobotCapabilities {
        RobotCapabilities {
            protocol_version: capabilities.protocol_version,
            device_id: capabilities.device_id.clone(),
            firmware_version: capabilities.firmware_version.clone(),
            session_id: capabilities.session_id.clone(),
            supports_ack: capabilities.supports_ack,
            supports_deduplication: capabilities.supports_deduplication,
            supports_sequence_rejection: capabilities.supports_sequence_rejection,
            supports_deadline: capabilities.supports_deadline,
            supports_protective_stop_ack: capabilities.supports_protective_stop_ack,
            telemetry: claw_api::RobotTelemetryCapabilities {
                actual_velocity: capabilities.telemetry.actual_velocity,
                device_timestamp: capabilities.telemetry.device_timestamp,
                clearance: capabilities.telemetry.clearance,
            },
            safety_rated_emergency_stop: false,
        }
    }

    fn map_ack_stage(stage: DeviceRobotAckStage) -> ApiRobotAckStage {
        match stage {
            DeviceRobotAckStage::Received => ApiRobotAckStage::Received,
            DeviceRobotAckStage::Accepted => ApiRobotAckStage::Accepted,
            DeviceRobotAckStage::Applied => ApiRobotAckStage::Applied,
            DeviceRobotAckStage::SafeState => ApiRobotAckStage::SafeState,
            DeviceRobotAckStage::Rejected => ApiRobotAckStage::Rejected,
        }
    }

    pub async fn register(&self, heartbeat: &HeartbeatManager) {
        let controller = Arc::clone(&self.controller);
        let snapshot_context = Arc::clone(&self.safety_snapshot_fingerprint);
        let stop_dispatcher = Arc::clone(&self.safety_stop_dispatcher);
        heartbeat
            .register_check("robot", move || {
                let controller = Arc::clone(&controller);
                let snapshot_context = Arc::clone(&snapshot_context);
                let stop_dispatcher = Arc::clone(&stop_dispatcher);
                async move {
                    let snapshot = snapshot_context.lock().ok().and_then(|slot| slot.clone());
                    let dispatcher = stop_dispatcher.lock().ok().and_then(|slot| slot.clone());
                    Self::check_controller_with_context(controller, snapshot, dispatcher).await
                }
            })
            .await;
    }

    pub async fn attach(
        &self,
        heartbeat: &HeartbeatManager,
        owner: impl Into<String>,
    ) -> Arc<dyn Tool> {
        self.register(heartbeat).await;
        Arc::new(RobotTool::new(Arc::clone(&self.controller), owner))
    }

    async fn check_controller_with_context(
        controller: Arc<RobotController>,
        snapshot_fingerprint: Option<String>,
        stop_dispatcher: Option<SafetyStopDispatcher>,
    ) -> ComponentHealth {
        match controller.enforce_watchdog().await {
            Ok(stop_sent) => {
                let status = controller.status().await;
                Self::health_from_status(&status, stop_sent)
            }
            Err(RobotError::GuardedRequiresV2)
                if controller.assurance_mode() == RobotAssuranceMode::Guarded
                    || controller.protocol_mode() == RobotProtocolMode::V2 =>
            {
                let Some(snapshot_fingerprint) = snapshot_fingerprint else {
                    return ComponentHealth {
                        name: "robot".to_string(),
                        healthy: false,
                        message: Some(
                            "guarded watchdog stop requires a trusted runtime snapshot fingerprint"
                                .to_string(),
                        ),
                        latency_ms: 0,
                    };
                };
                let Some(dispatcher) = stop_dispatcher else {
                    return ComponentHealth {
                        name: "robot".to_string(),
                        healthy: false,
                        message: Some(
                            "guarded watchdog stop has no runtime safety dispatcher".to_string(),
                        ),
                        latency_ms: 0,
                    };
                };
                match dispatcher(snapshot_fingerprint).await {
                    Ok(()) => {
                        let status = controller.status().await;
                        Self::health_from_status(&status, true)
                    }
                    Err(error) => ComponentHealth {
                        name: "robot".to_string(),
                        healthy: false,
                        message: Some(format!("guarded watchdog stop failed: {error}")),
                        latency_ms: 0,
                    },
                }
            }
            Err(error) => ComponentHealth {
                name: "robot".to_string(),
                healthy: false,
                message: Some(error.to_string()),
                latency_ms: 0,
            },
        }
    }

    fn health_from_status(status: &RobotStatus, stop_sent: bool) -> ComponentHealth {
        let healthy = status.connected
            && status.telemetry_fresh
            && !status.emergency_stopped
            && !status.safety_stop_latched
            && !status.stop_pending
            && status.operating_state != RobotOperatingState::RecoveryRequired;
        ComponentHealth {
            name: "robot".to_string(),
            healthy,
            message: if healthy {
                None
            } else if !status.connected {
                Some("robot transport is disconnected".to_string())
            } else if status.stop_pending {
                Some("robot safety stop is pending delivery".to_string())
            } else if status.emergency_stopped {
                Some("robot emergency stop is latched".to_string())
            } else if status.safety_stop_latched && stop_sent {
                Some("robot safety deadline reached; stop command sent".to_string())
            } else if status.safety_stop_latched {
                Some("robot safety stop remains latched".to_string())
            } else if status.operating_state == RobotOperatingState::RecoveryRequired {
                Some("robot recovery is required; operator inspection is required".to_string())
            } else {
                Some("robot telemetry is stale".to_string())
            },
            latency_ms: 0,
        }
    }

    async fn stop_with_retry(&self) -> Result<(), RobotError> {
        let mut last_error = None;
        for attempt in 1..=SHUTDOWN_STOP_ATTEMPTS {
            match self.controller.execute("runtime", RobotCommand::Stop).await {
                Ok(()) => return Ok(()),
                Err(error) if attempt == SHUTDOWN_STOP_ATTEMPTS => return Err(error),
                Err(error) => {
                    last_error = Some(error);
                    tokio::time::sleep(SHUTDOWN_RETRY_DELAY).await;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            RobotError::Shutdown("safe stop attempts were not executed".to_string())
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::RobotOperatingState;

    fn status() -> RobotStatus {
        RobotStatus {
            connected: true,
            telemetry_fresh: true,
            emergency_stopped: false,
            safety_stop_latched: false,
            stop_pending: false,
            lease_active: false,
            telemetry: Some(claw_device_bridge::RobotTelemetry::nominal()),
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::Auto,
            operating_state: claw_api::RobotOperatingState::Ready,
            capabilities_ready: false,
        }
    }

    #[test]
    fn legacy_controller_status_maps_to_ready_diagnostics() {
        let status = status();
        let diagnostics = RobotBrain::diagnostics_for_status(&status, RobotCapabilities::legacy());
        assert_eq!(diagnostics.operating_state, RobotOperatingState::Ready);
        assert_eq!(diagnostics.assurance_mode, RobotAssuranceMode::Legacy);
        assert_eq!(diagnostics.capabilities.protocol_version, 1);
        assert!(!diagnostics.capabilities.supports_guarded());
    }

    #[test]
    fn stop_latch_requires_operator_in_diagnostics() {
        let mut status = status();
        status.safety_stop_latched = true;
        status.operating_state = RobotOperatingState::ProtectiveStopped;
        let diagnostics = RobotBrain::diagnostics_for_status(&status, RobotCapabilities::legacy());
        assert_eq!(
            diagnostics.operating_state,
            RobotOperatingState::ProtectiveStopped
        );
        assert!(diagnostics.operating_state.requires_operator());
        assert_eq!(
            diagnostics.last_protective_stop_reason.as_deref(),
            Some("safety_stop_latched")
        );
    }

    fn guarded_config() -> RobotConfig {
        RobotConfig {
            transport: RobotTransportConfig::Tcp {
                addr: "127.0.0.1:9000".parse().unwrap(),
            },
            owner: "claw".to_string(),
            robot_id: None,
            max_linear_mm_s: 1_000,
            max_angular_mdeg_s: 180_000,
            max_motion_duration_ms: 10_000,
            lease_duration_ms: 5_000,
            telemetry_timeout_ms: 1_000,
            command_timeout_ms: 1_000,
            assurance_mode: RobotAssuranceMode::Guarded,
            protocol_mode: RobotProtocolMode::V2,
            max_acceleration_mm_s2: Some(500),
            max_deceleration_mm_s2: Some(700),
            max_jerk_mm_s3: Some(1_200),
            min_clearance_mm: Some(600),
            safety_margin_mm: Some(100),
            max_telemetry_age_ms: Some(200),
            max_device_timestamp_age_ms: Some(200),
        }
    }

    #[test]
    fn guarded_config_rejects_missing_explicit_envelope_before_connecting() {
        let mut config = guarded_config();
        config.max_jerk_mm_s3 = None;

        assert!(matches!(
            RobotBrain::validate_config(&config),
            Err(RobotError::InvalidConfig(message))
                if message.contains("max_jerk_mm_s3")
        ));
    }

    #[test]
    fn guarded_config_rejects_age_wider_than_host_telemetry_timeout() {
        let mut config = guarded_config();
        config.max_device_timestamp_age_ms = Some(1_001);

        assert!(matches!(
            RobotBrain::validate_config(&config),
            Err(RobotError::InvalidConfig(message))
                if message.contains("telemetry_timeout_ms")
        ));
    }
}
