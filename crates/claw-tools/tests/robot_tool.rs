use std::sync::Arc;

use claw_api::{Tool, ToolExecutionContext, ToolPolicyHint, ToolRisk};
use claw_device_bridge::{
    Device, DeviceMessage, RobotAck, RobotAckStage, RobotCommandEnvelope, RobotController,
    RobotControllerOptions, RobotDeviceCapabilities, RobotGuardedTelemetry, RobotLimits,
    RobotOperatingState, RobotProtocolMode, RobotTelemetry, RobotTelemetryCapabilities,
    SafetyEnvelope, mock::MockDevice,
};
use claw_tools::RobotTool;
use serde_json::json;

async fn robot_tool() -> RobotTool {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    RobotTool::new(Arc::new(RobotController::new(Arc::new(device))), "claw")
}

/// Schema inspection needs no live device, so it stays synchronous.
fn offline_robot_tool() -> RobotTool {
    RobotTool::new(
        Arc::new(RobotController::new(Arc::new(MockDevice::new("robot")))),
        "claw",
    )
}

#[tokio::test]
async fn v2_direct_dispatch_fails_closed_without_trusted_lease_context() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = RobotController::with_options(
        Arc::new(device),
        RobotLimits::default(),
        RobotControllerOptions {
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&RobotLimits::default()),
            ..RobotControllerOptions::default()
        },
    );
    let tool = RobotTool::new(Arc::new(controller), "claw");
    let error = tool
        .execute(json!({"action": "stop"}))
        .await
        .expect_err("V2 direct compatibility dispatch must not fabricate a lease");
    assert!(
        error
            .to_string()
            .contains("trusted runtime snapshot fingerprint")
    );
}

#[tokio::test]
async fn v2_context_dispatch_requires_registry_action_fingerprint() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = RobotController::with_options(
        Arc::new(device),
        RobotLimits::default(),
        RobotControllerOptions {
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&RobotLimits::default()),
            ..RobotControllerOptions::default()
        },
    );
    let tool = RobotTool::new(Arc::new(controller), "claw");
    let context = ToolExecutionContext::new("claw", "action-1")
        .with_snapshot_fingerprint(Some("snapshot-1".to_string()));
    let error = tool
        .execute_output_with_context(json!({"action": "stop"}), &context)
        .await
        .expect_err("V2 dispatch must require the registry-computed action hash");
    assert!(error.to_string().contains("trusted action fingerprint"));
}

async fn guarded_controller() -> (Arc<MockDevice>, Arc<RobotController>) {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let limits = RobotLimits::default();
    device
        .push_response(DeviceMessage::rx(
            serde_json::to_vec(&RobotDeviceCapabilities {
                protocol_version: 2,
                device_id: "robot".to_string(),
                firmware_version: Some("firmware-1".to_string()),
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
    let envelope = SafetyEnvelope {
        max_acceleration_mm_s2: Some(500),
        max_deceleration_mm_s2: Some(700),
        max_jerk_mm_s3: Some(1_200),
        min_clearance_mm: Some(100),
        safety_margin_mm: Some(10),
        max_telemetry_age_ms: Some(500),
        max_device_timestamp_age_ms: Some(500),
        ..SafetyEnvelope::from_limits(&limits)
    };
    let controller = Arc::new(RobotController::guarded(device.clone(), limits, envelope));
    controller.negotiate_capabilities().await.unwrap();
    (device, controller)
}

fn guarded_telemetry(telemetry: RobotTelemetry) -> RobotGuardedTelemetry {
    RobotGuardedTelemetry {
        telemetry,
        actual_linear_mm_s: 0,
        actual_angular_mdeg_s: 0,
        device_timestamp_ms: 1,
        clearance_mm: 200,
        device_session_id: "session-1".to_string(),
    }
}

async fn queue_ack(device: &MockDevice, stage: RobotAckStage) {
    device
        .push_response(DeviceMessage::rx(
            serde_json::to_vec(&RobotAck {
                protocol_version: 2,
                command_id: "action-v2".to_string(),
                device_session_id: "session-1".to_string(),
                sequence: 1,
                stage,
                error_code: None,
            })
            .unwrap(),
        ))
        .await;
}

fn trusted_context() -> ToolExecutionContext {
    ToolExecutionContext::new("claw", "action-v2")
        .with_snapshot_fingerprint(Some("snapshot-trusted".to_string()))
        .with_action_fingerprint("action-trusted")
}

#[tokio::test]
async fn v2_tool_binds_envelope_to_trusted_context_and_terminal_ack() {
    let (device, controller) = guarded_controller().await;
    controller
        .record_guarded_telemetry(guarded_telemetry(RobotTelemetry::nominal()))
        .await
        .unwrap();
    controller.acquire_lease("claw").await.unwrap();
    queue_ack(&device, RobotAckStage::Applied).await;
    let tool = RobotTool::new(controller, "claw");
    let output = tool
        .execute_output_with_context(
            json!({
                "action": "motion",
                "linear_mm_s": 10,
                "angular_mdeg_s": 0,
                "duration_ms": 100
            }),
            &trusted_context(),
        )
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output.text_projection()).unwrap();
    assert_eq!(output["application_status"], "applied");
    assert_eq!(output["ack_stage"], "applied");
    assert_eq!(output["post_action_state"]["lease_active"], true);

    let sent = device.sent_messages().await;
    assert_eq!(sent.len(), 2);
    let envelope: RobotCommandEnvelope = serde_json::from_slice(&sent[1].payload).unwrap();
    assert_eq!(envelope.command_id, "action-v2");
    assert_eq!(envelope.device_session_id, "session-1");
    assert_eq!(envelope.lease_epoch, 1);
    assert_eq!(envelope.sequence, 1);
    assert_eq!(envelope.action_fingerprint, "action-trusted");
    assert_eq!(envelope.snapshot_fingerprint, "snapshot-trusted");
}

#[tokio::test]
async fn robot_tool_uses_device_policy_and_risk_classes() {
    let tool = robot_tool().await;

    assert_eq!(tool.policy_hint(), ToolPolicyHint::Device);
    assert!(!tool.requires_confirmation());
    assert_eq!(tool.classify(&json!({"action": "status"})), ToolRisk::Low);
    assert_eq!(tool.classify(&json!({"action": "stop"})), ToolRisk::Low);
    assert_eq!(
        tool.classify(
            &json!({"action": "motion", "linear_mm_s": 1, "angular_mdeg_s": 0, "duration_ms": 1})
        ),
        ToolRisk::High
    );
    assert!(
        tool.execute(json!({"action": "raw", "payload": "danger"}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn robot_status_reports_live_safety_state() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("claw").await.unwrap();
    let tool = RobotTool::new(controller, "claw");

    let status: serde_json::Value =
        serde_json::from_str(&tool.execute(json!({"action": "status"})).await.unwrap()).unwrap();

    assert_eq!(status["connected"], true);
    assert_eq!(status["telemetry_fresh"], true);
    assert_eq!(status["emergency_stopped"], false);
    assert_eq!(status["lease_active"], true);
    assert_eq!(status["telemetry"]["mode"], "idle");
}

#[tokio::test]
async fn robot_observe_reads_telemetry_from_device() {
    let (device, controller) = guarded_controller().await;
    let tool = RobotTool::new(controller, "claw");
    let telemetry = RobotTelemetry {
        sequence: 0,
        mode: claw_device_bridge::RobotMode::Active,
        emergency_stop: false,
        battery_percent: Some(65),
        faults: Vec::new(),
    };
    device
        .push_response(DeviceMessage::rx(serde_json::to_vec(&telemetry).unwrap()))
        .await;
    let error = tool
        .execute(json!({"action": "observe"}))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("guarded telemetry is missing or incomplete")
    );
    device
        .push_response(DeviceMessage::rx(
            serde_json::to_vec(&guarded_telemetry(telemetry.clone())).unwrap(),
        ))
        .await;

    let observed: RobotTelemetry =
        serde_json::from_str(&tool.execute(json!({"action": "observe"})).await.unwrap()).unwrap();

    assert_eq!(observed, telemetry);
    assert_eq!(tool.classify(&json!({"action": "observe"})), ToolRisk::Low);
}

#[tokio::test]
async fn robot_safety_output_distinguishes_transport_application_from_safe_state() {
    for action in ["stop", "emergency_stop"] {
        let (device, controller) = guarded_controller().await;
        queue_ack(&device, RobotAckStage::Applied).await;
        let tool = RobotTool::new(controller.clone(), "claw");
        let error = tool
            .execute_output_with_context(json!({"action": action}), &trusted_context())
            .await
            .expect_err("an Applied ACK cannot prove a safe stop");
        assert!(
            error
                .to_string()
                .contains("Applied does not prove SafeState")
        );
        let status = controller.status().await;
        assert!(status.stop_pending);
        assert_eq!(
            status.operating_state,
            RobotOperatingState::RecoveryRequired
        );
        assert_eq!(device.sent_messages().await.len(), 2);
    }
}

#[tokio::test]
async fn robot_emergency_stop_reports_unconfirmed_device_safe_state() {
    let (device, controller) = guarded_controller().await;
    let tool = RobotTool::new(controller.clone(), "claw");
    tool.execute_output_with_context(json!({"action": "emergency_stop"}), &trusted_context())
        .await
        .expect_err("a successful host write without an ACK cannot confirm a safe stop");
    let status = controller.status().await;
    assert!(status.emergency_stopped);
    assert!(status.stop_pending);
    assert_eq!(
        status.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    assert_eq!(device.sent_messages().await.len(), 2);
}

#[tokio::test]
async fn robot_tool_exposes_action_specific_safety_semantics() {
    let tool = robot_tool().await;

    assert!(!tool.semantics().safety_action);
    assert!(
        !tool
            .semantics_for(&json!({"action": "status"}))
            .safety_action
    );
    assert!(tool.semantics_for(&json!({"action": "stop"})).safety_action);
}

/// A read-only action must not also claim an external side effect: every
/// consumer pairs `external_side_effect` with `!read_only`, and a future
/// consumer reading only the side-effect flag would otherwise be misled.
#[tokio::test]
async fn robot_read_actions_declare_no_external_side_effect() {
    let tool = robot_tool().await;

    for action in ["status", "observe"] {
        let semantics = tool.semantics_for(&json!({"action": action}));
        assert!(semantics.read_only, "{action} must stay read-only");
        assert!(
            !semantics.external_side_effect,
            "{action} only reads controller state and decoded frames"
        );
    }

    for action in ["motion", "stop", "emergency_stop", "acquire"] {
        assert!(
            tool.semantics_for(&json!({"action": action}))
                .external_side_effect,
            "{action} changes the device and must stay effectful"
        );
    }
}

/// Every state-changing action ends with a bounded controller snapshot so the
/// next model turn does not depend on remembering to poll `status`/`observe`.
#[tokio::test]
async fn every_state_changing_action_ends_with_a_bounded_state_dump() {
    for action in ["stop", "emergency_stop"] {
        let (device, controller) = guarded_controller().await;
        controller
            .record_guarded_telemetry(guarded_telemetry(RobotTelemetry::nominal()))
            .await
            .unwrap();
        let tool = RobotTool::new(controller, "claw");
        let acquire: serde_json::Value =
            serde_json::from_str(&tool.execute(json!({"action": "acquire"})).await.unwrap())
                .unwrap();
        assert_eq!(acquire["post_action_state"]["lease_active"], true);

        queue_ack(&device, RobotAckStage::SafeState).await;
        let output = tool
            .execute_output_with_context(json!({"action": action}), &trusted_context())
            .await
            .unwrap();
        let stop: serde_json::Value = serde_json::from_str(&output.text_projection()).unwrap();
        assert_eq!(stop["request_status"], "request_sent");
        assert_eq!(stop["request_transport"], "host_write_succeeded");
        assert_eq!(stop["application_status"], "safe_state");
        assert_eq!(stop["ack_stage"], "safe_state");
        assert_eq!(stop["safe_state"], "confirmed");
        assert_eq!(stop["safe_state_confirmed"], true);
        assert_eq!(stop["safe_state_confirmation_source"], "device_ack");
        let state = &stop["post_action_state"];
        assert_eq!(state["connected"], true);
        assert_eq!(state["telemetry_fresh"], true);
        assert_eq!(state["telemetry"]["mode"], "idle");
        assert_eq!(state["lease_active"], false);
        assert_eq!(state["stop_pending"], false);
        assert_eq!(state["emergency_stopped"], action == "emergency_stop");
    }
}

/// The action enum is persisted inside checkpoints and `ToolActionRecord`
/// arguments, so it must keep its historical names while the schema starts
/// documenting which action needs which parameters.
#[test]
fn robot_schema_documents_action_requirements_without_renaming_actions() {
    let parameters = offline_robot_tool().parameters();
    let action = &parameters["properties"]["action"];

    assert_eq!(
        action["enum"],
        json!([
            "status",
            "observe",
            "acquire",
            "motion",
            "stop",
            "emergency_stop"
        ])
    );
    let description = action["description"]
        .as_str()
        .expect("action must carry a description the model can read");
    for required in ["linear_mm_s", "angular_mdeg_s", "duration_ms"] {
        assert!(
            description.contains(required),
            "action description omits the {required} requirement of motion"
        );
    }
    assert_eq!(parameters["required"], json!(["action"]));
}
