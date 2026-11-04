use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::{
    Action, ActionKind, ExecutionEvent, ExecutionRequest, ExecutionState, PolicyDecision, Result,
    RobotAssuranceMode, RobotOperatingState, RobotProtocolMode, Tool, ToolLimits, ToolSemantics,
};
use claw_config::{RobotConfig, RobotTransportConfig};
use claw_device_bridge::{
    Device, DeviceMessage, RobotAck, RobotAckStage, RobotCommand, RobotController,
    RobotDeviceCapabilities, RobotError, RobotLimits, RobotTelemetry, RobotTelemetryCapabilities,
    SafetyEnvelope, mock::MockDevice,
};
use claw_runtime::{
    CheckpointStore, ExecutionKernel, GraphCommand, GraphOutcome, HeartbeatManager, Interrupt,
    MemoryCheckpointStore, RobotBrain, RobotRuntime, RuntimeProfile, ToolActionPhase,
};
use claw_tools::{PolicyGate, PolicyMode, RobotTool};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

fn robot_policy() -> PolicyGate {
    PolicyGate::default().with_capabilities(["device-read", "device-write"])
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
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "claw"))],
        robot_policy(),
    );

    let result = kernel
        .dispatch(ExecutionRequest::new(
            "trace",
            "stop robot",
            Action::new(
                "estop",
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                json!({"action": "emergency_stop"}),
            ),
        ))
        .await;

    assert_eq!(result.state, ExecutionState::Succeeded);
}

#[tokio::test]
async fn read_only_mode_preserves_observation_and_fail_safe_stop() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let controller = Arc::new(RobotController::new(device.clone()));
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "claw"))],
        robot_policy().with_mode(PolicyMode::ReadOnly),
    );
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
    assert_eq!(
        kernel
            .dispatch(request("emergency-stop", "emergency_stop"))
            .await
            .state,
        ExecutionState::Succeeded
    );
    assert_eq!(device.sent_messages().await.len(), 1);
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
    let config = RobotConfig {
        transport: RobotTransportConfig::Tcp {
            addr: "127.0.0.1:9".parse().unwrap(),
        },
        owner: "claw".to_string(),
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
    let config = RobotConfig {
        transport: RobotTransportConfig::Tcp { addr },
        owner: "claw".to_string(),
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

    let runtime = RobotRuntime::connect(&config).await.unwrap();
    assert_eq!(runtime.tool().name(), "robot_control");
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
async fn confirmed_motion_then_emergency_stop_is_end_to_end_safe() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let controller = Arc::new(RobotController::new(device.clone()));
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "claw"))],
        robot_policy(),
    );

    let request = |id: &str, arguments: serde_json::Value| {
        ExecutionRequest::new(
            "trace",
            "control robot",
            Action::new(
                id,
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                arguments,
            ),
        )
    };

    let acquire = kernel
        .dispatch_confirmed(request("acquire", json!({"action": "acquire"})))
        .await;
    assert_eq!(acquire.state, ExecutionState::Succeeded);

    let motion = kernel
        .dispatch_confirmed(
            request(
                "motion",
                json!({"action": "motion", "linear_mm_s": 100, "angular_mdeg_s": 0, "duration_ms": 250}),
            ),
        )
        .await;
    assert_eq!(motion.state, ExecutionState::Succeeded);

    let emergency_stop = kernel
        .dispatch(request("estop", json!({"action": "emergency_stop"})))
        .await;
    assert_eq!(emergency_stop.state, ExecutionState::Succeeded);

    let rejected_motion = kernel
        .dispatch_confirmed(request(
            "motion-after-estop",
            json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1}),
        ))
        .await;
    assert_eq!(rejected_motion.state, ExecutionState::Failed);

    let sent = device.sent_messages().await;
    let commands: Vec<RobotCommand> = sent
        .iter()
        .map(|message| serde_json::from_slice(&message.payload).unwrap())
        .collect();
    assert_eq!(
        commands,
        vec![
            RobotCommand::motion(100, 0, 250),
            RobotCommand::EmergencyStop,
        ]
    );
}

#[tokio::test]
async fn robot_lease_is_scoped_to_trusted_execution_trace() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let controller = Arc::new(RobotController::new(device.clone()));
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    let kernel = ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller, "direct-call-fallback"))],
        robot_policy(),
    );
    let request = |trace: &str, id: &str, arguments: serde_json::Value| {
        ExecutionRequest::new(
            trace,
            "trace-scoped robot lease",
            Action::new(
                id,
                ActionKind::Custom("robot_control".to_string()),
                "robot_control",
                arguments,
            ),
        )
    };

    assert_eq!(
        kernel
            .dispatch_confirmed(request("trace-a", "acquire", json!({"action": "acquire"})))
            .await
            .state,
        ExecutionState::Succeeded
    );
    let wrong_trace = kernel
        .dispatch_confirmed(request(
            "trace-b",
            "wrong-owner-motion",
            json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 100}),
        ))
        .await;
    assert_eq!(wrong_trace.state, ExecutionState::Failed);
    assert!(
        wrong_trace
            .error
            .as_deref()
            .is_some_and(|error| error.contains("lease"))
    );
    assert_eq!(
        kernel
            .dispatch_confirmed(request(
                "trace-a",
                "owner-motion",
                json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 100}),
            ))
            .await
            .state,
        ExecutionState::Succeeded
    );
    assert_eq!(device.sent_messages().await.len(), 1);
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
    let controller = Arc::new(RobotController::guarded(
        device.clone(),
        RobotLimits::default(),
        SafetyEnvelope::default(),
    ));
    controller.negotiate_capabilities().await.unwrap();

    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::new(RobotTool::new(controller.clone(), "claw"))],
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
    assert_eq!(action_record.tool_name, "robot_control");
    let checkpoint = store
        .load(&run_id)
        .await
        .unwrap()
        .expect("graph checkpoint");
    assert_eq!(checkpoint.sequence, 2);
    assert_eq!(checkpoint.current_node, claw_runtime::NodeId::ExecuteTool);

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

    let diagnostics = controller.diagnostics().await;
    assert_eq!(
        diagnostics.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    assert_eq!(diagnostics.command_attempts, 1);
    assert_eq!(diagnostics.last_ack_stage, None);
    // One write is the capability handshake and one is the V2 stop envelope;
    // replaying the run only returns the durable uncertainty boundary.
    assert_eq!(device.sent_messages().await.len(), 2);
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

    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    device
        .push_response(DeviceMessage::rx(
            serde_json::to_vec(&RobotDeviceCapabilities {
                protocol_version: 2,
                device_id: "robot".to_string(),
                firmware_version: Some("stress-fw".to_string()),
                session_id: "stress-session".to_string(),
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
    let controller = Arc::new(RobotController::guarded(
        device.clone(),
        RobotLimits::default(),
        SafetyEnvelope::default(),
    ));
    controller.negotiate_capabilities().await.unwrap();
    // Keep the mock transport's sent-frame buffer bounded while retaining the
    // exact physical-write count for the stress metric.
    device.clear_sent().await;

    let normal_active = Arc::new(AtomicUsize::new(0));
    let normal_peak = Arc::new(AtomicUsize::new(0));
    let normal_release = Arc::new(Semaphore::new(0));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![
            Arc::new(RobotTool::new(controller, "claw")),
            Arc::new(StressNormalTool {
                active: Arc::clone(&normal_active),
                peak: Arc::clone(&normal_peak),
                release: Arc::clone(&normal_release),
            }),
        ],
        robot_policy(),
    ));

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
        let sequence = u64::try_from(iteration + 1).expect("bounded stress sequence");
        device
            .push_response(DeviceMessage::rx(
                serde_json::to_vec(&RobotAck {
                    protocol_version: 2,
                    command_id: action_id.clone(),
                    device_session_id: "stress-session".to_string(),
                    sequence,
                    stage: RobotAckStage::SafeState,
                    error_code: None,
                })
                .unwrap(),
            ))
            .await;
        let safety_kernel = Arc::clone(&kernel);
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
            let result = safety_kernel
                .dispatch(
                    ExecutionRequest::new(
                        format!("safety-trace-{iteration}"),
                        "robot simulation protective stop",
                        Action::new(
                            action_id,
                            ActionKind::Custom("robot_control".to_string()),
                            "robot_control",
                            json!({"action": "stop"}),
                        ),
                    )
                    .with_snapshot_fingerprint("stress-snapshot"),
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
        match safety_result.state {
            ExecutionState::Succeeded => applied += 1,
            ExecutionState::TimedOut => timeouts += 1,
            ExecutionState::Denied | ExecutionState::Failed => rejected += 1,
            _ => rejected += 1,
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
            physical_calls += device.sent_messages().await.len();
            device.clear_sent().await;
        }
    }

    physical_calls += device.sent_messages().await.len();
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
