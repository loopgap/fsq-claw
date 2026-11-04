use std::sync::Arc;

use claw_api::{Tool, ToolExecutionContext, ToolPolicyHint, ToolRisk};
use claw_device_bridge::{
    Device, DeviceMessage, RobotAck, RobotAckStage, RobotCommandEnvelope, RobotController,
    RobotControllerOptions, RobotDeviceCapabilities, RobotLimits, RobotProtocolMode,
    RobotTelemetry, SafetyEnvelope, mock::MockDevice,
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

#[tokio::test]
async fn v2_tool_binds_envelope_to_trusted_context_and_terminal_ack() {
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
                telemetry: Default::default(),
            })
            .unwrap(),
        ))
        .await;
    let controller = Arc::new(RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
            ..RobotControllerOptions::default()
        },
    ));
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("claw").await.unwrap();
    device
        .push_response(DeviceMessage::rx(
            serde_json::to_vec(&RobotAck {
                protocol_version: 2,
                command_id: "action-v2".to_string(),
                device_session_id: "session-1".to_string(),
                sequence: 1,
                stage: RobotAckStage::Applied,
                error_code: None,
            })
            .unwrap(),
        ))
        .await;

    let tool = RobotTool::new(controller, "claw");
    let context = ToolExecutionContext::new("claw", "action-v2")
        .with_snapshot_fingerprint(Some("snapshot-trusted".to_string()))
        .with_action_fingerprint("action-trusted");
    let output = tool
        .execute_output_with_context(
            json!({
                "action": "motion",
                "linear_mm_s": 10,
                "angular_mdeg_s": 0,
                "duration_ms": 100
            }),
            &context,
        )
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output.text_projection()).unwrap();
    assert_eq!(output["application_status"], "applied");
    assert_eq!(output["ack_stage"], "applied");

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
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let telemetry = RobotTelemetry {
        sequence: 0,
        mode: claw_device_bridge::RobotMode::Active,
        emergency_stop: false,
        battery_percent: Some(65),
        faults: Vec::new(),
    };
    device
        .push_response(claw_device_bridge::DeviceMessage::rx(
            serde_json::to_vec(&telemetry).unwrap(),
        ))
        .await;
    let tool = RobotTool::new(Arc::new(RobotController::new(device)), "claw");

    let observed: RobotTelemetry =
        serde_json::from_str(&tool.execute(json!({"action": "observe"})).await.unwrap()).unwrap();

    assert_eq!(observed, telemetry);
    assert_eq!(tool.classify(&json!({"action": "observe"})), ToolRisk::Low);
}

#[tokio::test]
async fn robot_safety_output_distinguishes_transport_application_from_safe_state() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    let tool = RobotTool::new(controller, "claw");

    let stop: serde_json::Value =
        serde_json::from_str(&tool.execute(json!({"action": "stop"})).await.unwrap()).unwrap();

    assert_eq!(stop["request_status"], "request_sent");
    assert_eq!(stop["request_transport"], "host_write_succeeded");
    assert_eq!(stop["application_status"], "unconfirmed");
    assert_eq!(stop["safe_state"], "unconfirmed");
    assert_eq!(stop["safe_state_confirmed"], false);
    assert_eq!(
        stop["safe_state_confirmation_source"],
        "device_ack_unavailable"
    );
}

#[tokio::test]
async fn robot_emergency_stop_reports_unconfirmed_device_safe_state() {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    let tool = RobotTool::new(controller, "claw");

    let emergency_stop: serde_json::Value = serde_json::from_str(
        &tool
            .execute(json!({"action": "emergency_stop"}))
            .await
            .unwrap(),
    )
    .unwrap();

    assert_eq!(emergency_stop["request_status"], "request_sent");
    assert_eq!(emergency_stop["request_transport"], "host_write_succeeded");
    assert_eq!(emergency_stop["application_status"], "unconfirmed");
    assert_eq!(emergency_stop["safe_state"], "unconfirmed");
    assert_eq!(emergency_stop["safe_state_confirmed"], false);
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
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    let controller = Arc::new(RobotController::new(Arc::new(device)));
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    let tool = RobotTool::new(controller, "claw");

    let acquire: serde_json::Value =
        serde_json::from_str(&tool.execute(json!({"action": "acquire"})).await.unwrap()).unwrap();
    assert_eq!(acquire["post_action_state"]["lease_active"], true);

    let stop: serde_json::Value =
        serde_json::from_str(&tool.execute(json!({"action": "stop"})).await.unwrap()).unwrap();
    let state = &stop["post_action_state"];
    assert_eq!(state["connected"], true);
    assert_eq!(state["telemetry_fresh"], true);
    assert_eq!(state["telemetry"]["mode"], "idle");
    // The dump must not weaken the fail-safe reporting the snapshot sits next to.
    assert_eq!(stop["safe_state"], "unconfirmed");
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
