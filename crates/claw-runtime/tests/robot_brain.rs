use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::budget::{ResourceLimits, TaskBudget};
use claw_api::{
    Action, ActionKind, ExecutionEvent, ExecutionRequest, ExecutionState, PolicyDecision, Result,
    RobotAssuranceMode, RobotOperatingState, RobotProtocolMode, Tool, ToolLimits,
    ToolLocalWorkLifetime, ToolSemantics,
};
use claw_config::{RobotConfig, RobotTransportConfig};
use claw_device_bridge::{
    Device, DeviceError, DeviceInfo, DeviceMessage, RobotAck, RobotAckStage, RobotCommand,
    RobotCommandEnvelope, RobotController, RobotControllerOptions, RobotDeviceCapabilities,
    RobotError, RobotLimits, RobotTelemetry, RobotTelemetryCapabilities, SafetyEnvelope,
    mock::MockDevice,
};
use claw_runtime::{
    CheckpointStore, ExecutionKernel, GraphCommand, GraphOutcome, GraphRunner, HeartbeatManager,
    Interrupt, MemoryCheckpointStore, RobotBrain, RobotRuntime, RuntimeProfile, ToolActionPhase,
};
use claw_tools::{PolicyGate, PolicyMode, RobotTool};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Semaphore};

fn robot_policy() -> PolicyGate {
    PolicyGate::default().with_capabilities(["device-read", "device-write"])
}

#[derive(Default)]
struct SimulatedRobotState {
    moving: bool,
    stopped: bool,
    commands: Vec<RobotCommand>,
    responses: VecDeque<DeviceMessage>,
}

struct SimulatedRobot {
    connected: AtomicBool,
    state: Mutex<SimulatedRobotState>,
    store: Arc<MemoryCheckpointStore>,
    ack_fault: AtomicUsize,
    hold_write: AtomicBool,
    write_started: Semaphore,
    write_release: Semaphore,
}

impl SimulatedRobot {
    fn new(store: Arc<MemoryCheckpointStore>) -> Self {
        Self {
            connected: AtomicBool::new(true),
            state: Mutex::new(SimulatedRobotState::default()),
            store,
            ack_fault: AtomicUsize::new(0),
            hold_write: AtomicBool::new(false),
            write_started: Semaphore::new(0),
            write_release: Semaphore::new(0),
        }
    }

    async fn controller(self: &Arc<Self>) -> Arc<RobotController> {
        self.controller_with_completion(true).await
    }

    async fn controller_with_completion(
        self: &Arc<Self>,
        stop_complete: bool,
    ) -> Arc<RobotController> {
        let device: Arc<dyn Device> = self.clone();
        let controller = Arc::new(RobotController::with_host_verified_backend(
            device,
            RobotLimits::default(),
            RobotControllerOptions {
                protocol_mode: RobotProtocolMode::V2,
                ..RobotControllerOptions::default()
            },
            stop_complete,
        ));
        controller.negotiate_capabilities().await.unwrap();
        controller
            .record_telemetry(RobotTelemetry::nominal())
            .await
            .unwrap();
        controller
    }

    async fn commands(&self) -> Vec<RobotCommand> {
        self.state.lock().await.commands.clone()
    }

    async fn set_moving(&self) {
        let mut state = self.state.lock().await;
        state.moving = true;
        state.stopped = false;
    }
}

#[async_trait]
impl Device for SimulatedRobot {
    async fn connect(&mut self) -> std::result::Result<(), DeviceError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&self) -> std::result::Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: "simulated-robot".to_string(),
            transport: "simulation".to_string(),
            connected: self.is_connected(),
            metadata: json!({}),
        }
    }

    fn local_work_lifetime(&self) -> ToolLocalWorkLifetime {
        ToolLocalWorkLifetime::FutureOwnsWork
    }

    async fn write(
        &self,
        message: &DeviceMessage,
        timeout: Duration,
    ) -> std::result::Result<(), DeviceError> {
        if !self.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        let value: serde_json::Value = serde_json::from_slice(&message.payload)
            .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
        if value.get("type").and_then(serde_json::Value::as_str) == Some("capabilities_request") {
            let capabilities = RobotDeviceCapabilities {
                protocol_version: 2,
                device_id: "untrusted-device-report".to_string(),
                firmware_version: None,
                session_id: "simulation-session".to_string(),
                supports_ack: true,
                supports_deduplication: true,
                supports_sequence_rejection: true,
                supports_deadline: true,
                supports_protective_stop_ack: true,
                telemetry: RobotTelemetryCapabilities::default(),
            };
            let payload = serde_json::to_vec(&capabilities)
                .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
            self.state
                .lock()
                .await
                .responses
                .push_back(DeviceMessage::rx(payload));
            return Ok(());
        }
        let envelope: RobotCommandEnvelope = serde_json::from_value(value)
            .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
        let prepared = self
            .store
            .load_action(&envelope.command_id, &envelope.command_id)
            .await
            .map_err(|error| DeviceError::WriteFailed(error.to_string()))?;
        if !prepared.is_some_and(|record| record.phase == ToolActionPhase::Prepared) {
            return Err(DeviceError::WriteFailed(
                "missing Prepared action".to_string(),
            ));
        }
        if self.hold_write.load(Ordering::Acquire) {
            self.write_started.add_permits(1);
            tokio::time::timeout(timeout, self.write_release.acquire())
                .await
                .map_err(|_| DeviceError::TimedOut(timeout))?
                .map_err(|error| DeviceError::WriteFailed(error.to_string()))?
                .forget();
        }
        let mut state = self.state.lock().await;
        let stage = match &envelope.payload {
            RobotCommand::Motion { .. } => {
                state.moving = true;
                state.stopped = false;
                RobotAckStage::Applied
            }
            RobotCommand::Stop | RobotCommand::EmergencyStop => {
                state.moving = false;
                state.stopped = true;
                RobotAckStage::SafeState
            }
        };
        state.commands.push(envelope.payload);
        let mut ack = RobotAck {
            protocol_version: 2,
            command_id: envelope.command_id,
            device_session_id: envelope.device_session_id,
            sequence: envelope.sequence,
            stage,
            error_code: None,
        };
        match self.ack_fault.load(Ordering::Acquire) {
            1 => return Ok(()),
            2 => ack.command_id.push_str("-wrong"),
            3 => ack.sequence += 1,
            _ => {}
        }
        let payload = serde_json::to_vec(&ack)
            .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
        state.responses.push_back(DeviceMessage::rx(payload));
        Ok(())
    }

    async fn read(&self, _timeout: Duration) -> std::result::Result<DeviceMessage, DeviceError> {
        if !self.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        self.state
            .lock()
            .await
            .responses
            .pop_front()
            .ok_or_else(|| DeviceError::ReadFailed("no simulated response".to_string()))
    }
}

struct RobotAlias(RobotTool);

#[async_trait]
impl Tool for RobotAlias {
    fn name(&self) -> &str {
        "robot_control_alias"
    }

    fn description(&self) -> &str {
        self.0.description()
    }

    fn parameters(&self) -> serde_json::Value {
        self.0.parameters()
    }

    fn classify(&self, arguments: &serde_json::Value) -> claw_api::ToolRisk {
        self.0.classify(arguments)
    }

    fn policy_hint(&self) -> claw_api::ToolPolicyHint {
        self.0.policy_hint()
    }

    fn required_capabilities_for(&self, arguments: &serde_json::Value) -> Vec<&'static str> {
        self.0.required_capabilities_for(arguments)
    }

    fn semantics_for(&self, arguments: &serde_json::Value) -> ToolSemantics {
        self.0.semantics_for(arguments)
    }

    fn physical_resource(&self) -> Option<&str> {
        self.0.physical_resource()
    }

    fn recovery_capabilities_for(
        &self,
        arguments: &serde_json::Value,
    ) -> claw_api::ToolRecoveryCapabilities {
        self.0.recovery_capabilities_for(arguments)
    }

    async fn execute(&self, arguments: serde_json::Value) -> Result<String> {
        self.0.execute(arguments).await
    }

    async fn execute_output_with_context(
        &self,
        arguments: serde_json::Value,
        context: &claw_api::ToolExecutionContext,
    ) -> Result<claw_api::ToolOutput> {
        self.0.execute_output_with_context(arguments, context).await
    }
}

async fn simulated_runner(
    policy: PolicyGate,
) -> (Arc<SimulatedRobot>, Arc<ExecutionKernel>, GraphRunner) {
    let store = Arc::new(MemoryCheckpointStore::default());
    let device = Arc::new(SimulatedRobot::new(store.clone()));
    let controller = device.controller().await;
    let tool =
        RobotTool::with_host_binding(controller, "claw", "host-robot-1".to_string()).unwrap();
    let kernel = Arc::new(ExecutionKernel::with_tools(vec![Arc::new(tool)], policy));
    let runner = GraphRunner::new(kernel.clone(), store);
    (device, kernel, runner)
}

async fn robot_action(
    runner: &GraphRunner,
    thread_id: &str,
    action_id: &str,
    arguments: serde_json::Value,
    approve: bool,
) -> GraphOutcome {
    let outcome = runner
        .command(GraphCommand::StartWithSnapshot {
            run_id: action_id.to_string(),
            thread_id: thread_id.to_string(),
            goal: "simulate robot action".to_string(),
            action: Action::new(
                action_id,
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                arguments,
            ),
            snapshot_fingerprint: "simulation-snapshot".to_string(),
        })
        .await;
    if approve
        && matches!(
            outcome,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        )
    {
        runner
            .command(GraphCommand::Resume {
                run_id: action_id.to_string(),
                approved: true,
            })
            .await
    } else {
        outcome
    }
}

struct StressNormalTool {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    release: Arc<Semaphore>,
}

impl StressNormalTool {
    fn record_peak(&self, active: usize) {
        let mut observed = self.peak.load(Ordering::Acquire);
        while active > observed {
            match self.peak.compare_exchange_weak(
                observed,
                active,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) => observed = current,
            }
        }
    }
}

#[async_trait]
impl Tool for StressNormalTool {
    fn name(&self) -> &'static str {
        "robot_normal_simulation"
    }

    fn description(&self) -> &'static str {
        "bounded ordinary robot work used by software-only stress tests"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits {
            max_concurrency: 4,
            ..ToolLimits::default()
        }
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> Result<String> {
        let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.record_peak(active);
        let result = self
            .release
            .acquire()
            .await
            .map(|permit| {
                // Treat each permit as an explicit release token for the
                // orchestrator.  Forgetting it prevents the test harness from
                // returning the token before the next bounded cycle.
                permit.forget();
                "normal-applied".to_string()
            })
            .map_err(|_| claw_api::ClawError::ResourceLimit("stress release closed".into()));
        self.active.fetch_sub(1, Ordering::AcqRel);
        result
    }
}

#[tokio::test]
async fn stale_telemetry_stops_robot_and_reports_unhealthy() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let controller = Arc::new(RobotController::with_limits(
        device.clone(),
        RobotLimits {
            telemetry_timeout: Duration::ZERO,
            ..RobotLimits::default()
        },
    ));
    let brain = RobotBrain::new(controller);

    let health = brain.check_health().await;

    assert!(!health.healthy);
    assert_eq!(health.name, "robot");
    assert_eq!(device.sent_messages().await.len(), 1);
}

#[tokio::test]
async fn stale_telemetry_remains_unhealthy_after_stop_is_sent() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::with_limits(
        Arc::new(device),
        RobotLimits {
            telemetry_timeout: Duration::ZERO,
            ..RobotLimits::default()
        },
    ));
    let brain = RobotBrain::new(controller);

    assert!(!brain.check_health().await.healthy);
    assert!(!brain.check_health().await.healthy);
}

#[tokio::test]
async fn kernel_allows_status_but_requires_confirmation_for_motion() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "claw"))],
        robot_policy(),
    );

    let status = kernel
        .dispatch(ExecutionRequest::new(
            "trace",
            "inspect robot",
            Action::new(
                "status",
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                json!({"action": "status"}),
            ),
        ))
        .await;
    assert_eq!(status.state, ExecutionState::Succeeded);

    let motion = kernel
        .dispatch(ExecutionRequest::new(
            "trace",
            "move robot",
            Action::new(
                "motion",
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1}),
            ),
        ))
        .await;
    assert_eq!(motion.state, ExecutionState::Denied);
    assert!(motion.error.unwrap_or_default().contains("confirmation"));
}

#[tokio::test]
async fn kernel_preflight_uses_argument_specific_robot_risk() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "claw"))],
        robot_policy(),
    );

    assert_eq!(
        kernel.policy_decision("robot_control", &json!({"action": "status"})),
        PolicyDecision::Allow
    );
    assert!(matches!(
        kernel.policy_decision(
            "robot_control",
            &json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1})
        ),
        PolicyDecision::Confirm { .. }
    ));
}

#[tokio::test]
async fn profile_kernel_keeps_default_tools_when_robot_is_added() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));

    let kernel = ExecutionKernel::for_profile_with_tools(
        RuntimeProfile::PcAgent,
        robot_policy(),
        vec![Arc::new(RobotTool::new(controller, "claw"))],
    );
    let names: Vec<_> = kernel
        .tool_catalog()
        .into_iter()
        .map(|tool| tool.name)
        .collect();

    assert!(names.iter().any(|name| name == "file"));
    assert!(names.iter().any(|name| name == "robot_control"));
}

#[tokio::test]
async fn kernel_allows_emergency_stop_without_confirmation() {
    let (device, _kernel, runner) = simulated_runner(robot_policy()).await;
    device.set_moving().await;
    let result = robot_action(
        &runner,
        "trace",
        "estop",
        json!({"action": "emergency_stop"}),
        false,
    )
    .await;
    assert!(matches!(result, GraphOutcome::Completed(_)));
    assert_eq!(device.commands().await, vec![RobotCommand::EmergencyStop]);
    let state = device.state.lock().await;
    assert!(!state.moving && state.stopped);
}

#[tokio::test]
async fn read_only_mode_preserves_observation_and_fail_safe_stop() {
    let (device, kernel, runner) =
        simulated_runner(robot_policy().with_mode(PolicyMode::ReadOnly)).await;
    let request = |id: &str, action: &str| {
        ExecutionRequest::new(
            "trace",
            "read-only robot safety",
            Action::new(
                id,
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                json!({"action": action}),
            ),
        )
    };

    assert_eq!(
        kernel.dispatch(request("status", "status")).await.state,
        ExecutionState::Succeeded
    );
    device.set_moving().await;
    assert!(matches!(
        robot_action(
            &runner,
            "trace",
            "emergency-stop",
            json!({"action": "emergency_stop"}),
            false
        )
        .await,
        GraphOutcome::Completed(_)
    ));
    assert_eq!(device.commands().await, vec![RobotCommand::EmergencyStop]);
    let state = device.state.lock().await;
    assert!(!state.moving && state.stopped);
}

#[tokio::test]
async fn attach_registers_health_and_returns_agent_tool() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let brain = RobotBrain::new(Arc::new(RobotController::new(Arc::new(device))));
    let heartbeat = HeartbeatManager::default();

    let tool = brain.attach(&heartbeat, "claw").await;

    assert_eq!(tool.name(), "robot_control");
    let report = heartbeat.check().await;
    assert_eq!(report.components.len(), 1);
    assert_eq!(report.components[0].name, "robot");
}

#[tokio::test]
async fn background_loop_ingests_telemetry_without_tool_polling() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let telemetry = RobotTelemetry {
        sequence: 1,
        ..RobotTelemetry::nominal()
    };
    device
        .push_response(claw_device_bridge::DeviceMessage::rx(
            serde_json::to_vec(&telemetry).unwrap(),
        ))
        .await;
    let controller = Arc::new(RobotController::new(device));
    let brain = RobotBrain::new(Arc::clone(&controller));

    brain.start().await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while !controller.telemetry_is_fresh().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("background telemetry was not ingested");
    brain.stop().await.unwrap();

    assert_eq!(controller.status().await.telemetry, Some(telemetry));
}

#[tokio::test]
async fn stopping_brain_sends_a_safe_stop_command() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let brain = RobotBrain::new(Arc::new(RobotController::new(device.clone())));

    brain.start().await;
    brain.stop().await.unwrap();

    let sent = device.sent_messages().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        serde_json::from_slice::<RobotCommand>(&sent[0].payload).unwrap(),
        RobotCommand::Stop
    );
}

#[tokio::test]
async fn config_connection_rejects_zero_physical_limits_before_io() {
    let mut config = RobotConfig {
        transport: RobotTransportConfig::Tcp {
            addr: "127.0.0.1:9".parse().unwrap(),
        },
        owner: "claw".to_string(),
        robot_id: None,
        max_linear_mm_s: 0,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 1_000,
        command_timeout_ms: 1_000,
        assurance_mode: RobotAssuranceMode::Legacy,
        protocol_mode: RobotProtocolMode::Auto,
        max_acceleration_mm_s2: None,
        max_deceleration_mm_s2: None,
        max_jerk_mm_s3: None,
        min_clearance_mm: None,
        safety_margin_mm: None,
        max_telemetry_age_ms: None,
        max_device_timestamp_age_ms: None,
    };

    assert!(matches!(
        RobotBrain::connect(&config).await,
        Err(RobotError::InvalidConfig(_))
    ));
    config.max_linear_mm_s = 1_000;
    config.robot_id = Some(" ".to_string());
    assert!(matches!(
        RobotBrain::connect(&config).await,
        Err(RobotError::InvalidConfig(message)) if message.contains("identity")
    ));
}

#[tokio::test]
async fn configured_tcp_runtime_ingests_telemetry_and_stops_on_shutdown() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let telemetry = RobotTelemetry {
        sequence: 7,
        battery_percent: Some(80),
        ..RobotTelemetry::nominal()
    };
    let telemetry_frame = serde_json::to_vec(&telemetry).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream
            .write_all(&(telemetry_frame.len() as u32).to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&telemetry_frame).await.unwrap();

        let mut commands = Vec::new();
        loop {
            let mut length = [0_u8; 4];
            if stream.read_exact(&mut length).await.is_err() {
                break;
            }
            let mut payload = vec![0_u8; u32::from_be_bytes(length) as usize];
            stream.read_exact(&mut payload).await.unwrap();
            commands.push(serde_json::from_slice::<RobotCommand>(&payload).unwrap());
        }
        commands
    });
    let mut config = RobotConfig {
        transport: RobotTransportConfig::Tcp { addr },
        owner: "claw".to_string(),
        robot_id: None,
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 1_000,
        command_timeout_ms: 1_000,
        assurance_mode: RobotAssuranceMode::Legacy,
        protocol_mode: RobotProtocolMode::Auto,
        max_acceleration_mm_s2: None,
        max_deceleration_mm_s2: None,
        max_jerk_mm_s3: None,
        min_clearance_mm: None,
        safety_margin_mm: None,
        max_telemetry_age_ms: None,
        max_device_timestamp_age_ms: None,
    };

    config.robot_id = Some("host-robot-1".to_string());
    let runtime = RobotRuntime::connect(&config).await.unwrap();
    assert_eq!(runtime.tool().name(), "robot_control");
    assert_eq!(runtime.tool().physical_resource(), Some("host-robot-1"));
    tokio::time::timeout(Duration::from_secs(1), async {
        while runtime.status().await.telemetry.as_ref() != Some(&telemetry) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("configured runtime did not ingest telemetry");
    runtime.shutdown().await.unwrap();
    drop(runtime);

    let commands = server.await.unwrap();
    assert!(!commands.is_empty());
    assert!(
        commands
            .iter()
            .all(|command| *command == RobotCommand::Stop)
    );
}

#[tokio::test]
async fn confirmed_motion_is_isolated_and_a_separate_estop_latches() {
    let (device, kernel, runner) = simulated_runner(robot_policy()).await;
    assert!(matches!(
        robot_action(
            &runner,
            "trace",
            "acquire",
            json!({"action": "acquire"}),
            true
        )
        .await,
        GraphOutcome::Completed(_)
    ));
    let arguments =
        json!({"action": "motion", "linear_mm_s": 100, "angular_mdeg_s": 0, "duration_ms": 250});
    assert!(matches!(
        robot_action(&runner, "trace", "motion", arguments, false).await,
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
    ));
    assert!(device.commands().await.is_empty());
    let motion = runner
        .command(GraphCommand::Resume {
            run_id: "motion".to_string(),
            approved: true,
        })
        .await;
    assert!(matches!(
        motion,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    assert_eq!(
        device.commands().await,
        vec![RobotCommand::motion(100, 0, 250)]
    );
    assert!(device.state.lock().await.moving);
    assert_eq!(kernel.recovery_status().isolated_physical_resources, 1);
    let original_motion = serde_json::to_value(
        device
            .store
            .load_action("motion", "motion")
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let estop = robot_action(
        &runner,
        "trace",
        "estop",
        json!({"action": "emergency_stop"}),
        false,
    )
    .await;
    let GraphOutcome::Completed(result) = estop else {
        panic!("trusted stop must use its independent lane: {estop:?}");
    };
    assert_eq!(result.state, ExecutionState::Succeeded);
    let output: serde_json::Value = serde_json::from_str(&result.output.text_projection()).unwrap();
    assert_eq!(output["safe_state_confirmed"], true);
    assert_eq!(output["safe_state_confirmation_source"], "device_ack");
    assert_eq!(
        device.commands().await,
        vec![
            RobotCommand::motion(100, 0, 250),
            RobotCommand::EmergencyStop
        ]
    );
    assert_eq!(kernel.recovery_status().isolated_physical_resources, 1);
    assert_eq!(
        serde_json::to_value(
            device
                .store
                .load_action("motion", "motion")
                .await
                .unwrap()
                .unwrap()
        )
        .unwrap(),
        original_motion
    );
    assert!(matches!(
        runner
            .command(GraphCommand::Resume {
                run_id: "motion".into(),
                approved: true
            })
            .await,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    assert_eq!(device.commands().await.len(), 2);

    let (stopped_device, _, stopped_runner) = simulated_runner(robot_policy()).await;
    stopped_device.set_moving().await;
    assert!(matches!(
        robot_action(
            &stopped_runner,
            "trace",
            "independent-estop",
            json!({"action": "emergency_stop"}),
            false
        )
        .await,
        GraphOutcome::Completed(_)
    ));
    assert!(matches!(
        robot_action(
            &stopped_runner,
            "trace",
            "motion-after-estop",
            json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1}),
            true
        )
        .await,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    assert_eq!(
        stopped_device.commands().await,
        vec![RobotCommand::EmergencyStop]
    );
    let state = stopped_device.state.lock().await;
    assert!(!state.moving && state.stopped);
}

#[tokio::test]
async fn robot_lease_is_scoped_to_trusted_execution_trace() {
    let arguments =
        json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 100});
    for (trace, action_id, expected_writes) in [
        ("trace-b", "wrong-owner-motion", 0),
        ("trace-a", "owner-motion", 1),
    ] {
        let (device, _, runner) = simulated_runner(robot_policy()).await;
        assert!(matches!(
            robot_action(
                &runner,
                "trace-a",
                "acquire",
                json!({"action": "acquire"}),
                true
            )
            .await,
            GraphOutcome::Completed(_)
        ));
        assert!(matches!(
            robot_action(&runner, trace, action_id, arguments.clone(), true).await,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ));
        assert_eq!(device.commands().await.len(), expected_writes);
        let record = device
            .store
            .load_action(action_id, action_id)
            .await
            .unwrap()
            .unwrap();
        if trace == "trace-b" {
            assert!(
                record
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("lease"))
            );
        } else {
            assert!(device.state.lock().await.moving);
        }
    }
}

#[tokio::test]
async fn confirmed_hard_deny_never_emits_authorized_or_started() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "claw"))],
        robot_policy().with_mode(PolicyMode::ReadOnly),
    );
    let mut events = kernel.subscribe();

    let result = kernel
        .dispatch_confirmed(
            ExecutionRequest::new(
                "trace",
                "move robot",
                Action::new(
                    "motion",
                    ActionKind::Custom("robot_control".to_string()),
                    "robot_control",
                    json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1}),
                ),
            ),
        )
        .await;

    assert_eq!(result.state, ExecutionState::Denied);
    let mut saw_failed = false;
    while let Ok(event) = events.try_recv() {
        match event {
            ExecutionEvent::Authorized { .. } | ExecutionEvent::Started { .. } => {
                panic!("hard-denied request emitted an execution event")
            }
            ExecutionEvent::Failed { .. } => saw_failed = true,
            _ => {}
        }
    }
    assert!(saw_failed);
}

#[tokio::test]
async fn robot_actions_require_identity_and_cannot_bypass_graph() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let controller = Arc::new(RobotController::with_host_verified_backend(
        device.clone(),
        RobotLimits::default(),
        RobotControllerOptions::default(),
        false,
    ));
    let too_long = "a".repeat(129);
    for id in ["", " ", "robot\n", too_long.as_str()] {
        assert!(RobotTool::with_host_binding(controller.clone(), "claw", id.to_string()).is_err());
    }
    let unbound = Arc::new(RobotTool::new(controller.clone(), "claw"));
    assert!(unbound.physical_resource().is_none());
    let kernel = Arc::new(ExecutionKernel::with_tools(vec![unbound], robot_policy()));
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = GraphRunner::new(kernel.clone(), store.clone());
    for action in ["stop", "emergency_stop", "acquire", "motion"] {
        let arguments =
            json!({"action": action, "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1});
        let request = ExecutionRequest::new(
            "trace",
            "identity check",
            Action::new(
                action,
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                arguments.clone(),
            ),
        );
        assert_ne!(
            kernel.dispatch_confirmed(request).await.state,
            ExecutionState::Succeeded
        );
        assert!(matches!(
            robot_action(&runner, "trace", action, arguments, true).await,
            GraphOutcome::Failed(_)
        ));
        let record = store.load_action(action, action).await.unwrap().unwrap();
        assert_eq!(record.phase, ToolActionPhase::FailedBeforeEffect);
        assert!(record.output.is_none());
        assert!(
            record
                .error
                .unwrap()
                .message
                .contains("physical resource identity")
        );
    }
    assert!(device.sent_messages().await.is_empty());

    let bound = Arc::new(
        RobotTool::with_host_binding(controller, "claw", "host-robot-1".to_string()).unwrap(),
    );
    assert_eq!(bound.physical_resource(), Some("host-robot-1"));
    let kernel = Arc::new(ExecutionKernel::with_tools(vec![bound], robot_policy()));
    let request = ExecutionRequest::new(
        "trace",
        "direct stop",
        Action::new(
            "direct",
            ActionKind::Custom("robot_control".to_string()),
            "robot_control",
            json!({"action": "stop"}),
        ),
    );
    assert_ne!(
        kernel.dispatch_confirmed(request).await.state,
        ExecutionState::Succeeded
    );
    assert!(device.sent_messages().await.is_empty());
    let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
    for _ in 0..2 {
        assert!(matches!(
            robot_action(
                &runner,
                "trace",
                "legacy-stop",
                json!({"action": "stop"}),
                false
            )
            .await,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ));
    }
    assert_eq!(device.sent_messages().await.len(), 1);
}

#[tokio::test]
async fn unknown_device_work_lifetime_rejects_before_prepared_or_write() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let controller = Arc::new(RobotController::new(device.clone()));
    let tool =
        RobotTool::with_host_binding(controller, "claw", "host-robot-1".to_string()).unwrap();
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::new(tool)],
        robot_policy(),
    ));
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = GraphRunner::new(kernel, store.clone());
    assert!(matches!(
        robot_action(&runner, "trace", "unknown-lifetime", json!({"action": "stop"}), false).await,
        GraphOutcome::Failed(ref error) if error.contains("local work lifetime is unknown")
    ));
    let record = store
        .load_action("unknown-lifetime", "unknown-lifetime")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.phase, ToolActionPhase::FailedBeforeEffect);
    assert!(record.output.is_none());
    assert!(
        record
            .error
            .unwrap()
            .message
            .contains("local work lifetime is unknown")
    );
    assert!(device.sent_messages().await.is_empty());
}

#[tokio::test]
async fn invalid_or_missing_stop_ack_stays_uncertain_without_resending() {
    for (fault, action_id) in [(1, "missing-ack"), (2, "wrong-id"), (3, "wrong-sequence")] {
        let (device, _, runner) = simulated_runner(robot_policy()).await;
        device.set_moving().await;
        device.ack_fault.store(fault, Ordering::Release);
        for _ in 0..2 {
            assert!(matches!(
                robot_action(
                    &runner,
                    "trace",
                    action_id,
                    json!({"action": "stop"}),
                    false
                )
                .await,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ));
        }
        let action = device
            .store
            .load_action(action_id, action_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(action.action_id, action_id);
        assert_eq!(action.phase, ToolActionPhase::Uncertain);
        assert_eq!(device.commands().await, vec![RobotCommand::Stop]);
        let state = device.state.lock().await;
        assert!(!state.moving && state.stopped);
    }
}

#[tokio::test]
async fn unverified_safe_state_ack_does_not_prove_completion() {
    let store = Arc::new(MemoryCheckpointStore::default());
    let device = Arc::new(SimulatedRobot::new(store.clone()));
    let controller = device.controller_with_completion(false).await;
    let tool =
        RobotTool::with_host_binding(controller, "claw", "host-robot-1".to_string()).unwrap();
    assert_eq!(
        tool.recovery_capabilities_for(&json!({"action": "stop"}))
            .completion,
        claw_api::ToolCompletionEvidence::Unknown
    );
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::new(tool)],
        robot_policy(),
    ));
    let runner = GraphRunner::new(kernel, store);
    device.set_moving().await;
    assert!(matches!(
        robot_action(
            &runner,
            "trace",
            "unverified-stop",
            json!({"action": "stop"}),
            false
        )
        .await,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    assert_eq!(device.commands().await, vec![RobotCommand::Stop]);
    let state = device.state.lock().await;
    assert!(!state.moving && state.stopped);
}

#[tokio::test]
async fn timed_out_robot_write_retains_its_work_and_resource() {
    let store = Arc::new(MemoryCheckpointStore::default());
    let device = Arc::new(SimulatedRobot::new(store.clone()));
    let controller = device.controller_with_completion(false).await;
    let alias = RobotAlias(
        RobotTool::with_host_binding(controller.clone(), "claw", "host-robot-1".to_string())
            .unwrap(),
    );
    let tool =
        RobotTool::with_host_binding(controller, "claw", "host-robot-1".to_string()).unwrap();
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::new(tool), Arc::new(alias)],
        robot_policy(),
    ));
    let runner = GraphRunner::new(kernel.clone(), store.clone());
    device.hold_write.store(true, Ordering::Release);
    let mut limits = ResourceLimits::default();
    limits.run.max_duration_ms = 500;
    limits.recovery_reserved_ms = 100;
    let budget = TaskBudget::new(limits, Instant::now()).unwrap();
    let worker = tokio::spawn({
        let runner = runner.clone();
        let budget = budget.clone();
        async move {
            runner
                .command_with_budget(
                    GraphCommand::StartWithSnapshot {
                        run_id: "blocked-stop".to_string(),
                        thread_id: "trace".to_string(),
                        goal: "blocked simulated stop".to_string(),
                        action: Action::new(
                            "blocked-stop",
                            ActionKind::Custom("robot_control".to_string()),
                            "robot_control",
                            json!({"action": "stop"}),
                        ),
                        snapshot_fingerprint: "simulation-snapshot".to_string(),
                    },
                    budget,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), device.write_started.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let alias_action = GraphCommand::StartWithSnapshot {
        run_id: "alias-acquire".to_string(),
        thread_id: "other".to_string(),
        goal: "shared physical resource".to_string(),
        action: Action::new(
            "alias-acquire",
            ActionKind::Custom("robot_control_alias".to_string()),
            "robot_control_alias",
            json!({"action": "acquire"}),
        ),
        snapshot_fingerprint: "simulation-snapshot".to_string(),
    };
    let alias_outcome = runner.command(alias_action).await;
    let alias_outcome = if matches!(
        alias_outcome,
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
    ) {
        runner
            .command(GraphCommand::Resume {
                run_id: "alias-acquire".to_string(),
                approved: true,
            })
            .await
    } else {
        alias_outcome
    };
    assert!(
        matches!(alias_outcome, GraphOutcome::Failed(ref error) if error.contains("physical resource")),
        "same-device alias must remain blocked by the pending stop: {alias_outcome:?}",
    );
    assert!(matches!(
        robot_action(
            &runner,
            "other",
            "concurrent-stop",
            json!({"action": "stop"}),
            false
        )
        .await,
        GraphOutcome::Failed(_)
    ));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap(),
        GraphOutcome::Interrupted(_)
    ));
    assert!(budget.snapshot().active_work > 0);
    assert!(device.commands().await.is_empty());
    device.write_release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(2), async {
        while budget.snapshot().active_work != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(device.commands().await, vec![RobotCommand::Stop]);
    assert_eq!(kernel.recovery_status().isolated_physical_resources, 1);
    assert!(matches!(
        robot_action(
            &runner,
            "other",
            "later-stop",
            json!({"action": "stop"}),
            false
        )
        .await,
        GraphOutcome::Failed(_)
    ));
    assert_eq!(device.commands().await.len(), 1);
}

#[tokio::test]
async fn v2_stop_without_safe_state_ack_reaches_uncertain_graph_boundary() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    device
        .push_response(DeviceMessage::rx(
            serde_json::to_vec(&RobotDeviceCapabilities {
                protocol_version: 2,
                device_id: "robot".to_string(),
                firmware_version: Some("test-fw".to_string()),
                session_id: "session-1".to_string(),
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
            })
            .unwrap(),
        ))
        .await;
    let controller = Arc::new(RobotController::with_host_verified_backend(
        device.clone(),
        RobotLimits::default(),
        RobotControllerOptions::guarded(SafetyEnvelope::default()),
        false,
    ));
    controller.negotiate_capabilities().await.unwrap();

    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::new(
            RobotTool::with_host_binding(controller.clone(), "claw", "host-robot-1".to_string())
                .unwrap(),
        )],
        robot_policy(),
    ));
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = claw_runtime::GraphRunner::new(kernel, store.clone());
    let run_id = "v2-stop-without-ack".to_string();
    let action = Action::new(
        "stop-action",
        ActionKind::Custom("robot_control".to_string()),
        "robot_control",
        json!({"action": "stop"}),
    );

    // No ACK is queued after the capability response.  The controller has
    // already crossed the transport boundary, so the canonical graph must
    // preserve the action as Uncertain instead of retrying it.
    let outcome = runner
        .command(GraphCommand::StartWithSnapshot {
            run_id: run_id.clone(),
            thread_id: "robot-safety".to_string(),
            goal: "verify unconfirmed safety stop".to_string(),
            action: action.clone(),
            snapshot_fingerprint: "snapshot-test".to_string(),
        })
        .await;
    assert!(matches!(
        outcome,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));

    let action_record = store
        .load_action(&run_id, "stop-action")
        .await
        .unwrap()
        .expect("uncertain action checkpoint");
    assert_eq!(action_record.phase, ToolActionPhase::Uncertain);
    assert_eq!(action_record.run_id, run_id);
    assert_eq!(action_record.action_id, "stop-action");
    assert_eq!(action_record.tool_name, "robot_control");
    let checkpoint = store
        .load(&run_id)
        .await
        .unwrap()
        .expect("graph checkpoint");
    assert!(checkpoint.sequence >= 2);
    assert_eq!(checkpoint.current_node, claw_runtime::NodeId::ExecuteTool);
    assert_eq!(checkpoint.run_id, run_id);
    assert_eq!(checkpoint.state.action.id, "stop-action");
    assert_eq!(
        checkpoint.state.snapshot_fingerprint.as_deref(),
        Some("snapshot-test")
    );

    let sent_before_replay = device.sent_messages().await;
    assert_eq!(sent_before_replay.len(), 2);
    let handshake: serde_json::Value =
        serde_json::from_slice(&sent_before_replay[0].payload).unwrap();
    assert_eq!(handshake["type"], "capabilities_request");
    assert_eq!(handshake["protocol_version"], 2);
    let envelope: RobotCommandEnvelope =
        serde_json::from_slice(&sent_before_replay[1].payload).unwrap();
    assert_eq!(envelope.command_id, "stop-action");
    assert_eq!(envelope.device_session_id, "session-1");
    assert_eq!(envelope.sequence, 1);
    assert_eq!(envelope.payload, RobotCommand::Stop);
    assert_eq!(envelope.snapshot_fingerprint, "snapshot-test");

    let replay = runner
        .command(GraphCommand::StartWithSnapshot {
            run_id: run_id.clone(),
            thread_id: "robot-safety".to_string(),
            goal: "verify unconfirmed safety stop".to_string(),
            action,
            snapshot_fingerprint: "snapshot-test".to_string(),
        })
        .await;
    assert!(matches!(
        replay,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    let replay_checkpoint = store.load(&run_id).await.unwrap().unwrap();
    assert_eq!(replay_checkpoint.sequence, checkpoint.sequence);
    assert_eq!(replay_checkpoint.current_node, checkpoint.current_node);
    let replay_record = store
        .load_action(&run_id, "stop-action")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replay_record.phase, ToolActionPhase::Uncertain);
    assert_eq!(replay_record.idempotency_key, action_record.idempotency_key);

    let diagnostics = controller.diagnostics().await;
    assert_eq!(
        diagnostics.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    assert_eq!(diagnostics.command_attempts, 1);
    assert_eq!(diagnostics.last_ack_stage, None);
    assert_eq!(
        serde_json::to_value(device.sent_messages().await).unwrap(),
        serde_json::to_value(sent_before_replay).unwrap()
    );
}

fn stress_env_usize(name: &str, default: usize, maximum: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map(|value| value.clamp(1, maximum))
        .unwrap_or(default)
}

fn percentile(sorted_samples: &[f64], percentile: f64) -> f64 {
    if sorted_samples.is_empty() {
        return 0.0;
    }
    let rank = (sorted_samples.len() as f64 * percentile).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted_samples.len() - 1);
    sorted_samples[index]
}

#[tokio::test]
async fn robot_simulation_stress() {
    let iterations = stress_env_usize("FSQ_ROBOT_SIMULATION_ITERATIONS", 100, 10_000);
    let concurrency = stress_env_usize("FSQ_ROBOT_SIMULATION_CONCURRENCY", 10, 256);
    let normal_width = concurrency.min(4);

    let store = Arc::new(MemoryCheckpointStore::default());
    let device = Arc::new(SimulatedRobot::new(store.clone()));
    let controller = device.controller().await;

    let normal_active = Arc::new(AtomicUsize::new(0));
    let normal_peak = Arc::new(AtomicUsize::new(0));
    let normal_release = Arc::new(Semaphore::new(0));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![
            Arc::new(
                RobotTool::with_host_binding(controller, "claw", "host-robot-1".to_string())
                    .unwrap(),
            ),
            Arc::new(StressNormalTool {
                active: Arc::clone(&normal_active),
                peak: Arc::clone(&normal_peak),
                release: Arc::clone(&normal_release),
            }),
        ],
        robot_policy(),
    ));
    let runner = Arc::new(GraphRunner::new(Arc::clone(&kernel), store));

    let safety_active = Arc::new(AtomicUsize::new(0));
    let safety_peak = Arc::new(AtomicUsize::new(0));
    let mut latencies = Vec::with_capacity(iterations);
    let mut commands = 0_usize;
    let mut applied = 0_usize;
    let mut rejected = 0_usize;
    let mut timeouts = 0_usize;
    let mut safety_starvation = 0_usize;
    let mut physical_calls = 0_usize;

    for iteration in 0..iterations {
        let mut ordinary = Vec::with_capacity(normal_width);
        for worker in 0..concurrency {
            let kernel = Arc::clone(&kernel);
            ordinary.push(tokio::spawn(async move {
                kernel
                    .dispatch(ExecutionRequest::new(
                        format!("normal-trace-{iteration}-{worker}"),
                        "robot simulation normal work",
                        Action::new(
                            format!("normal-action-{iteration}-{worker}"),
                            ActionKind::Custom("robot_normal_simulation".to_string()),
                            "robot_normal_simulation",
                            json!({"action": "observe"}),
                        ),
                    ))
                    .await
            }));
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while normal_active.load(Ordering::Acquire) < normal_width {
                // The counter is the synchronization source.  Yielding avoids
                // losing a notify between the condition check and waiter
                // registration while still keeping the bounded wait cheap.
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("ordinary lane did not reach its bounded peak");

        let action_id = format!("stop-action-{iteration}");
        device.set_moving().await;
        let safety_runner = Arc::clone(&runner);
        let safety_active_for_task = Arc::clone(&safety_active);
        let safety_peak_for_task = Arc::clone(&safety_peak);
        let started_at = Instant::now();
        let safety = tokio::spawn(async move {
            let active = safety_active_for_task.fetch_add(1, Ordering::AcqRel) + 1;
            let mut observed = safety_peak_for_task.load(Ordering::Acquire);
            while active > observed {
                match safety_peak_for_task.compare_exchange_weak(
                    observed,
                    active,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(current) => observed = current,
                }
            }
            let result = robot_action(
                &safety_runner,
                &format!("safety-trace-{iteration}"),
                &action_id,
                json!({"action": "stop"}),
                false,
            )
            .await;
            safety_active_for_task.fetch_sub(1, Ordering::AcqRel);
            result
        });
        let safety_result = tokio::time::timeout(Duration::from_secs(1), safety)
            .await
            .expect("safety action was starved by ordinary work")
            .expect("safety task panicked");
        latencies.push(started_at.elapsed().as_secs_f64() * 1_000.0);
        commands += 1;
        match safety_result {
            GraphOutcome::Completed(_) => applied += 1,
            _ => rejected += 1,
        }
        {
            let state = device.state.lock().await;
            assert!(!state.moving && state.stopped);
        }
        if normal_active.load(Ordering::Acquire) < normal_width {
            safety_starvation += 1;
        }

        // Release one explicit token per submitted ordinary command.  The
        // kernel's four ordinary permits still bound active execution, while
        // the requested worker count exercises the waiting path as well.
        normal_release.add_permits(concurrency);
        for task in ordinary {
            commands += 1;
            let result = task.await.expect("ordinary simulation task");
            match result.state {
                ExecutionState::Succeeded => applied += 1,
                ExecutionState::TimedOut => timeouts += 1,
                ExecutionState::Denied | ExecutionState::Failed => rejected += 1,
                _ => rejected += 1,
            }
        }
        if (iteration + 1) % 256 == 0 {
            let mut state = device.state.lock().await;
            physical_calls += state.commands.len();
            state.commands.clear();
        }
    }

    physical_calls += device.commands().await.len();
    let mut sorted_latencies = latencies;
    sorted_latencies.sort_by(f64::total_cmp);
    let permit_leaks = usize::from(
        normal_active.load(Ordering::Acquire) != 0 || safety_active.load(Ordering::Acquire) != 0,
    );
    let unexpected_errors = usize::from(
        rejected != 0
            || timeouts != 0
            || physical_calls != iterations
            || normal_peak.load(Ordering::Acquire) > 4
            || safety_peak.load(Ordering::Acquire) > 1,
    );

    assert_eq!(normal_peak.load(Ordering::Acquire), normal_width);
    assert_eq!(safety_peak.load(Ordering::Acquire), 1);
    assert_eq!(physical_calls, iterations);
    assert_eq!(permit_leaks, 0);
    assert_eq!(safety_starvation, 0);
    assert_eq!(unexpected_errors, 0);

    if matches!(
        std::env::var("FSQ_ROBOT_SIMULATION_METRICS").as_deref(),
        Ok("1")
    ) {
        println!(
            "robot_simulation_metrics iterations={} concurrency={} commands={} applied={} rejected={} timeouts={} normal_peak={} safety_peak={} physical_calls={} latency_samples={} simulation_host_latency_p50_ms={:.3} simulation_host_latency_p95_ms={:.3} simulation_host_latency_p99_ms={:.3} unexpected_errors={} permit_leaks={} safety_starvation={}",
            iterations,
            concurrency,
            commands,
            applied,
            rejected,
            timeouts,
            normal_peak.load(Ordering::Acquire),
            safety_peak.load(Ordering::Acquire),
            physical_calls,
            sorted_latencies.len(),
            percentile(&sorted_latencies, 0.50),
            percentile(&sorted_latencies, 0.95),
            percentile(&sorted_latencies, 0.99),
            unexpected_errors,
            permit_leaks,
            safety_starvation,
        );
    }
}
