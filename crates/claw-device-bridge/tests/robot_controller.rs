use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claw_device_bridge::robot::{
    RobotAck, RobotAckStage, RobotAssuranceMode, RobotCommand, RobotCommandEnvelope,
    RobotController, RobotControllerOptions, RobotDeviceCapabilities, RobotError,
    RobotGuardedTelemetry, RobotLimits, RobotOperatingState, RobotProtocolMode, RobotTelemetry,
    RobotTelemetryCapabilities, RobotV2CommandContext, SafetyEnvelope,
};
use claw_device_bridge::{Device, mock::MockDevice};
use claw_device_bridge::{DeviceError, DeviceInfo, DeviceMessage};
use tokio::sync::{Mutex, Notify};

struct BlockingDevice {
    writes: Mutex<Vec<RobotCommand>>,
    write_count: AtomicUsize,
    first_started: Notify,
    second_started: Notify,
    release_first: Notify,
    connected: AtomicBool,
}

struct FailOnceDevice {
    writes: Mutex<Vec<RobotCommand>>,
    attempts: AtomicUsize,
    connected: AtomicBool,
}

struct ProtocolDevice {
    writes: Mutex<Vec<DeviceMessage>>,
    responses: Mutex<VecDeque<DeviceMessage>>,
    connected: AtomicBool,
    timeout_after_reads: Option<usize>,
    read_count: AtomicUsize,
}

#[derive(Clone, Copy)]
enum StopReply {
    Matching,
    WrongCommand,
    Missing,
}

struct StatefulStopDevice {
    reply: StopReply,
    connected: AtomicBool,
    safe_state: AtomicBool,
    stop_attempts: AtomicUsize,
    stop_started: Notify,
    release_stop: Notify,
    responses: Mutex<VecDeque<DeviceMessage>>,
}

impl StatefulStopDevice {
    fn new(reply: StopReply) -> Self {
        Self {
            reply,
            connected: AtomicBool::new(true),
            safe_state: AtomicBool::new(false),
            stop_attempts: AtomicUsize::new(0),
            stop_started: Notify::new(),
            release_stop: Notify::new(),
            responses: Mutex::new(VecDeque::new()),
        }
    }
}

#[async_trait]
impl Device for StatefulStopDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn local_work_lifetime(&self) -> claw_api::ToolLocalWorkLifetime {
        claw_api::ToolLocalWorkLifetime::FutureOwnsWork
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: "stateful-stop".to_string(),
            transport: "test".to_string(),
            connected: self.is_connected(),
            metadata: serde_json::Value::Null,
        }
    }

    async fn write(&self, message: &DeviceMessage, timeout: Duration) -> Result<(), DeviceError> {
        if !self.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        let value: serde_json::Value = serde_json::from_slice(&message.payload)
            .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
        if value.get("type").and_then(serde_json::Value::as_str) == Some("capabilities_request") {
            self.responses
                .lock()
                .await
                .push_back(capabilities_message());
            return Ok(());
        }
        let envelope: RobotCommandEnvelope = serde_json::from_value(value)
            .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
        if !matches!(
            &envelope.payload,
            RobotCommand::Stop | RobotCommand::EmergencyStop
        ) {
            return Err(DeviceError::InvalidMessage("expected stop".to_string()));
        }
        self.stop_attempts.fetch_add(1, Ordering::SeqCst);
        self.stop_started.notify_one();
        tokio::time::timeout(timeout, self.release_stop.notified())
            .await
            .map_err(|_| DeviceError::TimedOut(timeout))?;
        self.safe_state.store(true, Ordering::SeqCst);
        if !matches!(self.reply, StopReply::Missing) {
            let command_id = if matches!(self.reply, StopReply::WrongCommand) {
                "wrong-command".to_string()
            } else {
                envelope.command_id
            };
            let ack = RobotAck {
                protocol_version: 2,
                command_id,
                device_session_id: envelope.device_session_id,
                sequence: envelope.sequence,
                stage: RobotAckStage::SafeState,
                error_code: None,
            };
            let payload = serde_json::to_vec(&ack)
                .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?;
            self.responses
                .lock()
                .await
                .push_back(DeviceMessage::rx(payload));
        }
        Ok(())
    }

    async fn read(&self, timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        if !self.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        if let Some(response) = self.responses.lock().await.pop_front() {
            return Ok(response);
        }
        tokio::time::sleep(timeout).await;
        Err(DeviceError::TimedOut(timeout))
    }
}

impl ProtocolDevice {
    fn new(responses: Vec<DeviceMessage>) -> Self {
        Self {
            writes: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into()),
            connected: AtomicBool::new(true),
            timeout_after_reads: None,
            read_count: AtomicUsize::new(0),
        }
    }

    fn with_timeout_after(responses: Vec<DeviceMessage>, read_count: usize) -> Self {
        Self {
            timeout_after_reads: Some(read_count),
            ..Self::new(responses)
        }
    }

    async fn writes(&self) -> Vec<DeviceMessage> {
        self.writes.lock().await.clone()
    }
}

#[async_trait]
impl Device for ProtocolDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: "protocol".to_string(),
            transport: "test".to_string(),
            connected: self.is_connected(),
            metadata: serde_json::Value::Null,
        }
    }

    async fn write(&self, message: &DeviceMessage, _timeout: Duration) -> Result<(), DeviceError> {
        if !self.is_connected() {
            return Err(DeviceError::NotConnected);
        }
        self.writes.lock().await.push(message.clone());
        Ok(())
    }

    async fn read(&self, timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        let read_count = self.read_count.fetch_add(1, Ordering::SeqCst);
        if self
            .timeout_after_reads
            .is_some_and(|timeout_after| read_count >= timeout_after)
        {
            tokio::time::sleep(timeout).await;
            return Err(DeviceError::TimedOut(timeout));
        }
        self.responses
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| DeviceError::ReadFailed("no queued response".to_string()))
    }
}

fn device_capabilities() -> RobotDeviceCapabilities {
    RobotDeviceCapabilities {
        protocol_version: 2,
        device_id: "robot-1".to_string(),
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
    }
}

fn capabilities_message() -> DeviceMessage {
    capabilities_message_with_session("session-1")
}

fn capabilities_message_with_session(session_id: &str) -> DeviceMessage {
    let mut capabilities = device_capabilities();
    capabilities.session_id = session_id.to_string();
    DeviceMessage::rx(
        serde_json::to_vec(&serde_json::json!({
            "capabilities": capabilities,
        }))
        .unwrap(),
    )
}

fn guarded_telemetry_message(
    device_session_id: &str,
    sequence: u64,
    device_timestamp_ms: u64,
) -> DeviceMessage {
    let mut telemetry = RobotTelemetry::nominal();
    telemetry.sequence = sequence;
    DeviceMessage::rx(
        serde_json::to_vec(&RobotGuardedTelemetry {
            telemetry,
            actual_linear_mm_s: 0,
            actual_angular_mdeg_s: 0,
            device_timestamp_ms,
            clearance_mm: 200,
            device_session_id: device_session_id.to_string(),
        })
        .unwrap(),
    )
}

fn guarded_envelope(limits: &RobotLimits) -> SafetyEnvelope {
    SafetyEnvelope {
        max_acceleration_mm_s2: Some(500),
        max_deceleration_mm_s2: Some(700),
        max_jerk_mm_s3: Some(1_200),
        min_clearance_mm: Some(100),
        safety_margin_mm: Some(10),
        max_telemetry_age_ms: Some(500),
        max_device_timestamp_age_ms: Some(500),
        ..SafetyEnvelope::from_limits(limits)
    }
}

fn ack_message(command_id: &str, sequence: u64, stage: RobotAckStage) -> DeviceMessage {
    DeviceMessage::rx(
        serde_json::to_vec(&RobotAck {
            protocol_version: 2,
            command_id: command_id.to_string(),
            device_session_id: "session-1".to_string(),
            sequence,
            stage,
            error_code: None,
        })
        .unwrap(),
    )
}

fn rejected_ack_message(command_id: &str, sequence: u64) -> DeviceMessage {
    DeviceMessage::rx(
        serde_json::to_vec(&RobotAck {
            protocol_version: 2,
            command_id: command_id.to_string(),
            device_session_id: "session-1".to_string(),
            sequence,
            stage: RobotAckStage::Rejected,
            error_code: Some("device_rejected".to_string()),
        })
        .unwrap(),
    )
}

fn rejected_ack_without_error_message(command_id: &str, sequence: u64) -> DeviceMessage {
    DeviceMessage::rx(
        serde_json::to_vec(&serde_json::json!({
            "protocol_version": 2,
            "command_id": command_id,
            "device_session_id": "session-1",
            "sequence": sequence,
            "stage": "rejected",
        }))
        .unwrap(),
    )
}

fn ack_message_with_session(
    command_id: &str,
    device_session_id: &str,
    sequence: u64,
    stage: RobotAckStage,
) -> DeviceMessage {
    DeviceMessage::rx(
        serde_json::to_vec(&serde_json::json!({
            "protocol_version": 2,
            "command_id": command_id,
            "device_session_id": device_session_id,
            "sequence": sequence,
            "stage": stage,
        }))
        .unwrap(),
    )
}

impl FailOnceDevice {
    fn new() -> Self {
        Self {
            writes: Mutex::new(Vec::new()),
            attempts: AtomicUsize::new(0),
            connected: AtomicBool::new(true),
        }
    }
}

#[async_trait]
impl Device for FailOnceDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: "fail-once".to_string(),
            transport: "test".to_string(),
            connected: self.is_connected(),
            metadata: serde_json::Value::Null,
        }
    }

    async fn write(&self, message: &DeviceMessage, _timeout: Duration) -> Result<(), DeviceError> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(DeviceError::WriteFailed(
                "injected first failure".to_string(),
            ));
        }
        self.writes.lock().await.push(
            serde_json::from_slice(&message.payload)
                .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?,
        );
        Ok(())
    }

    async fn read(&self, _timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        Err(DeviceError::ReadFailed("unused".to_string()))
    }
}

impl BlockingDevice {
    fn new() -> Self {
        Self {
            writes: Mutex::new(Vec::new()),
            write_count: AtomicUsize::new(0),
            first_started: Notify::new(),
            second_started: Notify::new(),
            release_first: Notify::new(),
            connected: AtomicBool::new(true),
        }
    }
}

#[async_trait]
impl Device for BlockingDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        self.connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: "blocking".to_string(),
            transport: "test".to_string(),
            connected: self.is_connected(),
            metadata: serde_json::Value::Null,
        }
    }

    async fn write(&self, message: &DeviceMessage, _timeout: Duration) -> Result<(), DeviceError> {
        let index = self.write_count.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            self.first_started.notify_one();
            self.release_first.notified().await;
        } else if index == 1 {
            self.second_started.notify_one();
        }
        self.writes.lock().await.push(
            serde_json::from_slice(&message.payload)
                .map_err(|error| DeviceError::InvalidMessage(error.to_string()))?,
        );
        Ok(())
    }

    async fn read(&self, _timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        Err(DeviceError::ReadFailed("unused".to_string()))
    }
}

async fn connected_mock() -> Arc<MockDevice> {
    let mut device = MockDevice::new("robot");
    device.connect().await.unwrap();
    Arc::new(device)
}

#[test]
fn controller_requires_a_host_verified_backend_for_recovery_claims() {
    use claw_api::ToolLocalWorkLifetime::{FutureOwnsWork, Unknown};

    let device = Arc::new(StatefulStopDevice::new(StopReply::Matching));
    let limits = RobotLimits::default();
    let v2 = RobotControllerOptions {
        protocol_mode: RobotProtocolMode::V2,
        safety_envelope: SafetyEnvelope::from_limits(&limits),
        ..RobotControllerOptions::default()
    };
    let old = [
        RobotController::new(device.clone()),
        RobotController::with_limits(device.clone(), limits.clone()),
        RobotController::with_options(device.clone(), limits.clone(), v2.clone()),
        RobotController::guarded(
            device.clone(),
            limits.clone(),
            SafetyEnvelope::from_limits(&limits),
        ),
    ];
    for controller in old {
        assert_eq!(controller.local_work_lifetime(), Unknown);
        assert!(!controller.safe_stop_ack_proves_completion());
    }
    let verified = RobotController::with_host_verified_backend(
        device.clone(),
        limits.clone(),
        v2.clone(),
        true,
    );
    assert_eq!(verified.local_work_lifetime(), FutureOwnsWork);
    assert!(verified.safe_stop_ack_proves_completion());
    let no_stop_proof = RobotController::with_host_verified_backend(
        device.clone(),
        limits.clone(),
        v2.clone(),
        false,
    );
    assert_eq!(no_stop_proof.local_work_lifetime(), FutureOwnsWork);
    assert!(!no_stop_proof.safe_stop_ack_proves_completion());

    let mut v1 = v2.clone();
    v1.protocol_mode = RobotProtocolMode::V1;
    let legacy = RobotController::with_host_verified_backend(device, limits.clone(), v1, true);
    assert_eq!(legacy.local_work_lifetime(), FutureOwnsWork);
    assert!(!legacy.safe_stop_ack_proves_completion());

    let unknown = Arc::new(ProtocolDevice::new(Vec::new()));
    assert_eq!(unknown.local_work_lifetime(), Unknown);
    let unverified = RobotController::with_host_verified_backend(unknown, limits, v2, true);
    assert_eq!(unverified.local_work_lifetime(), Unknown);
    assert!(!unverified.safe_stop_ack_proves_completion());
}

#[tokio::test]
async fn verified_v2_stop_waits_for_state_and_rejects_missing_or_wrong_ack() {
    for reply in [
        StopReply::Matching,
        StopReply::WrongCommand,
        StopReply::Missing,
    ] {
        let device = Arc::new(StatefulStopDevice::new(reply));
        let limits = RobotLimits {
            command_timeout: Duration::from_secs(2),
            ..RobotLimits::default()
        };
        let controller = Arc::new(RobotController::with_host_verified_backend(
            device.clone(),
            limits.clone(),
            RobotControllerOptions {
                protocol_mode: RobotProtocolMode::V2,
                safety_envelope: SafetyEnvelope::from_limits(&limits),
                ..RobotControllerOptions::default()
            },
            true,
        ));
        assert!(controller.safe_stop_ack_proves_completion());
        controller.negotiate_capabilities().await.unwrap();
        let context = controller.allocate_v2_command_context().await.unwrap();
        let envelope = RobotCommandEnvelope::new(
            "stateful-stop",
            context.device_session_id,
            context.lease_epoch,
            context.sequence,
            context.max_deadline_ms,
            "stop-action",
            "stop-snapshot",
            RobotCommand::Stop,
        );
        let execution_controller = Arc::clone(&controller);
        let execution_envelope = envelope.clone();
        let mut execution = tokio::spawn(async move {
            execution_controller
                .execute_v2("safety", execution_envelope)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), device.stop_started.notified())
            .await
            .expect("stop must reach the simulated device");
        assert!(!device.safe_state.load(Ordering::SeqCst));
        assert!(device.responses.lock().await.is_empty());
        if matches!(reply, StopReply::Matching) {
            assert!(
                tokio::time::timeout(Duration::from_millis(10), &mut execution)
                    .await
                    .is_err()
            );
        }
        device.release_stop.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(10), execution)
            .await
            .expect("stop must finish after the device releases it")
            .unwrap();
        assert!(device.safe_state.load(Ordering::SeqCst));
        match reply {
            StopReply::Matching => {
                let ack = result.unwrap();
                assert_eq!(ack.command_id, envelope.command_id);
                assert_eq!(ack.device_session_id, envelope.device_session_id);
                assert_eq!(ack.sequence, envelope.sequence);
                assert_eq!(ack.stage, RobotAckStage::SafeState);
                assert!(controller.status().await.safety_stop_latched);
            }
            StopReply::WrongCommand | StopReply::Missing => {
                assert!(result.is_err());
                let status = controller.status().await;
                assert_eq!(
                    status.operating_state,
                    RobotOperatingState::RecoveryRequired
                );
                assert!(status.stop_pending);
            }
        }
        assert!(controller.execute_v2("safety", envelope).await.is_err());
        assert_eq!(device.stop_attempts.load(Ordering::SeqCst), 1);
    }
}

async fn assert_capability_frame_rejected(payload: Vec<u8>, expected_fragment: Option<&str>) {
    let device = Arc::new(ProtocolDevice::new(vec![DeviceMessage::rx(payload)]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );

    let error = controller.negotiate_capabilities().await.unwrap_err();
    assert!(matches!(error, RobotError::InvalidProtocol(_)));
    if let Some(fragment) = expected_fragment {
        assert!(
            error.to_string().contains(fragment),
            "unexpected protocol error: {error}"
        );
    }
    assert!(controller.capabilities().await.is_none());
    assert_eq!(device.writes().await.len(), 1);
}

#[tokio::test]
async fn v2_decoder_rejects_truncated_corrupt_nonfinite_and_oversized_frames() {
    assert_capability_frame_rejected(br#"{"capabilities":{"protocol_version":2"#.to_vec(), None)
        .await;
    assert_capability_frame_rejected(br#"{not-json"#.to_vec(), None).await;
    assert_capability_frame_rejected(
        br#"{"sequence":1,"mode":"idle","emergency_stop":false,"battery_percent":NaN,"faults":[]}"#
            .to_vec(),
        None,
    )
    .await;

    // The wrapper is otherwise a valid capability response. Without the
    // controller-side bound, serde would ignore the padding and accept this
    // frame even though it had already consumed an unbounded payload.
    let oversized = serde_json::to_vec(&serde_json::json!({
        "capabilities": device_capabilities(),
        "padding": "x".repeat(64 * 1024),
    }))
    .unwrap();
    assert!(oversized.len() > 64 * 1024);
    assert_capability_frame_rejected(oversized, Some("exceeds")).await;
}

#[tokio::test]
async fn motion_requires_fresh_telemetry_and_matching_lease() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::TelemetryStale)
    ));

    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    assert!(matches!(
        controller
            .execute("trace-b", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::LeaseDenied)
    ));

    controller
        .execute("trace-a", RobotCommand::motion(1, 0, 100))
        .await
        .unwrap();
}

#[tokio::test]
async fn emergency_stop_latches_before_a_later_motion() {
    let device = connected_mock().await;
    let controller = RobotController::new(device.clone());
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    controller
        .execute("trace-a", RobotCommand::EmergencyStop)
        .await
        .unwrap();

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::EmergencyStopped)
    ));
    assert_eq!(device.sent_messages().await.len(), 1);
}

#[tokio::test]
async fn stale_telemetry_watchdog_sends_stop_once() {
    let device = connected_mock().await;
    let controller = RobotController::with_limits(
        device.clone(),
        RobotLimits {
            telemetry_timeout: Duration::ZERO,
            ..RobotLimits::default()
        },
    );

    assert!(controller.enforce_watchdog().await.unwrap());
    assert!(!controller.enforce_watchdog().await.unwrap());

    let sent = device.sent_messages().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        serde_json::from_slice::<RobotCommand>(&sent[0].payload).unwrap(),
        RobotCommand::Stop
    );
}

#[tokio::test]
async fn fresh_telemetry_alone_does_not_clear_a_safety_stop() {
    let device = connected_mock().await;
    let controller = RobotController::with_limits(
        device,
        RobotLimits {
            telemetry_timeout: Duration::ZERO,
            ..RobotLimits::default()
        },
    );

    assert!(controller.enforce_watchdog().await.unwrap());
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    assert!(!controller.enforce_watchdog().await.unwrap());
    assert!(controller.status().await.safety_stop_latched);
}

#[tokio::test]
async fn watchdog_retries_a_failed_safety_write() {
    let device = Arc::new(FailOnceDevice::new());
    let controller = RobotController::with_limits(
        device.clone(),
        RobotLimits {
            telemetry_timeout: Duration::ZERO,
            ..RobotLimits::default()
        },
    );

    assert!(matches!(
        controller.enforce_watchdog().await,
        Err(RobotError::Device(DeviceError::WriteFailed(_)))
    ));
    assert!(controller.status().await.stop_pending);

    assert!(controller.enforce_watchdog().await.unwrap());
    let status = controller.status().await;
    assert!(status.safety_stop_latched);
    assert!(!status.stop_pending);
    assert_eq!(device.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(*device.writes.lock().await, vec![RobotCommand::Stop]);
}

#[tokio::test]
async fn motion_duration_is_enforced_even_with_fresh_telemetry() {
    let device = connected_mock().await;
    let controller = RobotController::with_limits(
        device.clone(),
        RobotLimits {
            telemetry_timeout: Duration::from_secs(1),
            lease_duration: Duration::from_secs(1),
            ..RobotLimits::default()
        },
    );
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    controller
        .execute("trace-a", RobotCommand::motion(1, 0, 1))
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(controller.telemetry_is_fresh().await);
    assert!(controller.enforce_watchdog().await.unwrap());

    let sent = device.sent_messages().await;
    assert_eq!(sent.len(), 2);
    assert_eq!(
        serde_json::from_slice::<RobotCommand>(&sent[1].payload).unwrap(),
        RobotCommand::Stop
    );
}

#[tokio::test]
async fn fault_telemetry_latches_motion() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);
    controller
        .record_telemetry(RobotTelemetry {
            sequence: 0,
            mode: claw_device_bridge::RobotMode::Fault,
            emergency_stop: false,
            battery_percent: None,
            faults: vec!["motor_overcurrent".to_string()],
        })
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::EmergencyStopped)
    ));
}

#[tokio::test]
async fn polling_device_updates_latest_telemetry() {
    let device = connected_mock().await;
    let telemetry = RobotTelemetry {
        sequence: 0,
        mode: claw_device_bridge::RobotMode::Active,
        emergency_stop: false,
        battery_percent: Some(73),
        faults: Vec::new(),
    };
    device
        .push_response(claw_device_bridge::DeviceMessage::rx(
            serde_json::to_vec(&telemetry).unwrap(),
        ))
        .await;
    let controller = RobotController::new(device);

    assert_eq!(controller.poll_telemetry().await.unwrap(), telemetry);
    let status = controller.status().await;
    assert!(status.telemetry_fresh);
    assert_eq!(status.telemetry, Some(telemetry));
}

#[tokio::test]
async fn stop_is_global_and_releases_control_lease() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);
    controller.acquire_lease("trace-a").await.unwrap();

    controller
        .execute("trace-b", RobotCommand::Stop)
        .await
        .unwrap();

    controller.acquire_lease("trace-b").await.unwrap();
}

#[tokio::test]
async fn extreme_motion_values_are_rejected_without_panicking() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(i32::MIN, i32::MIN, 100))
            .await,
        Err(RobotError::MotionOutOfRange)
    ));
}

#[tokio::test]
async fn emergency_stop_cannot_be_overtaken_by_an_older_motion_write() {
    let device = Arc::new(BlockingDevice::new());
    let controller = Arc::new(RobotController::new(device.clone()));
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    let motion_controller = controller.clone();
    let motion = tokio::spawn(async move {
        motion_controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await
    });
    device.first_started.notified().await;

    let stop_controller = controller.clone();
    let emergency_stop = tokio::spawn(async move {
        stop_controller
            .execute("trace-b", RobotCommand::EmergencyStop)
            .await
    });

    assert!(
        tokio::time::timeout(Duration::from_millis(50), device.second_started.notified())
            .await
            .is_err(),
        "emergency stop write raced ahead of the older motion write"
    );
    device.release_first.notify_one();
    motion.await.unwrap().unwrap();
    emergency_stop.await.unwrap().unwrap();

    assert_eq!(
        *device.writes.lock().await,
        vec![RobotCommand::motion(1, 0, 100), RobotCommand::EmergencyStop]
    );
}

#[tokio::test]
async fn motion_waiting_behind_emergency_stop_is_rechecked_and_rejected() {
    let device = Arc::new(BlockingDevice::new());
    let controller = Arc::new(RobotController::new(device.clone()));
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    let stop_controller = controller.clone();
    let emergency_stop = tokio::spawn(async move {
        stop_controller
            .execute("trace-b", RobotCommand::EmergencyStop)
            .await
    });
    device.first_started.notified().await;

    let motion_controller = controller.clone();
    let motion = tokio::spawn(async move {
        motion_controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await
    });

    device.release_first.notify_one();
    emergency_stop.await.unwrap().unwrap();
    assert!(matches!(
        motion.await.unwrap(),
        Err(RobotError::EmergencyStopped)
    ));
    assert_eq!(
        *device.writes.lock().await,
        vec![RobotCommand::EmergencyStop]
    );
}

#[tokio::test]
async fn out_of_order_telemetry_cannot_rearm_or_replace_state() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);
    let mut newer = RobotTelemetry::nominal();
    newer.sequence = 2;
    newer.battery_percent = Some(80);
    controller.record_telemetry(newer.clone()).await.unwrap();

    let mut older = RobotTelemetry::nominal();
    older.sequence = 1;
    older.battery_percent = Some(10);
    assert!(matches!(
        controller.record_telemetry(older).await,
        Err(RobotError::TelemetryOutOfOrder)
    ));

    assert_eq!(controller.status().await.telemetry, Some(newer));
}

#[tokio::test]
async fn invalid_telemetry_is_rejected_before_state_update() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);
    let mut telemetry = RobotTelemetry::nominal();
    telemetry.battery_percent = Some(101);

    assert!(matches!(
        controller.record_telemetry(telemetry).await,
        Err(RobotError::InvalidTelemetry(_))
    ));
    assert!(controller.status().await.telemetry.is_none());
}

#[tokio::test]
async fn zero_duration_motion_is_rejected() {
    let device = connected_mock().await;
    let controller = RobotController::new(device);
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 0))
            .await,
        Err(RobotError::MotionOutOfRange)
    ));
}

#[tokio::test]
async fn motion_cannot_clear_watchdog_latch_without_explicit_reset() {
    let device = connected_mock().await;
    let controller = RobotController::with_limits(
        device,
        RobotLimits {
            telemetry_timeout: Duration::from_secs(1),
            ..RobotLimits::default()
        },
    );

    assert!(controller.enforce_watchdog().await.unwrap());
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::SafetyStopLatched)
    ));
    assert!(controller.status().await.safety_stop_latched);

    controller.reset_safety_stop().await.unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    controller
        .execute("trace-a", RobotCommand::motion(1, 0, 100))
        .await
        .unwrap();
}

#[tokio::test]
async fn guarded_mode_rejects_legacy_dispatch_before_io() {
    let device = Arc::new(ProtocolDevice::new(Vec::new()));
    let controller = RobotController::guarded(
        device.clone(),
        RobotLimits::default(),
        guarded_envelope(&RobotLimits::default()),
    );

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::GuardedRequiresV2)
    ));
    assert!(device.writes().await.is_empty());
}

#[tokio::test]
async fn v2_command_requires_matching_ack_and_rejects_duplicate() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        ack_message("cmd-1", 1, RobotAckStage::Applied),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-1",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    let ack = controller
        .execute_v2("trace-a", envelope.clone())
        .await
        .unwrap();
    assert_eq!(ack.stage, RobotAckStage::Applied);
    assert!(matches!(
        controller.execute_v2("trace-a", envelope).await,
        Err(RobotError::InvalidProtocol(_))
    ));
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn rejected_v2_stop_requires_recovery_and_preserves_pending_stop() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        rejected_ack_message("stop-rejected", 1),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "stop-rejected",
        context.device_session_id,
        context.lease_epoch,
        context.sequence,
        context.max_deadline_ms,
        "stop-action",
        "stop-snapshot",
        RobotCommand::Stop,
    );

    assert!(matches!(
        controller.execute_v2("safety", envelope).await,
        Err(RobotError::CommandRejected(_))
    ));
    let status = controller.status().await;
    assert!(status.stop_pending);
    assert_eq!(
        status.operating_state,
        RobotOperatingState::RecoveryRequired
    );
}

#[tokio::test]
async fn v2_rejected_ack_without_error_is_protocol_failure() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        rejected_ack_without_error_message("stop-malformed", 1),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "stop-malformed",
        context.device_session_id,
        context.lease_epoch,
        context.sequence,
        context.max_deadline_ms,
        "stop-action",
        "stop-snapshot",
        RobotCommand::Stop,
    );

    assert!(matches!(
        controller.execute_v2("safety", envelope).await,
        Err(RobotError::InvalidProtocol(message)) if message.contains("error code")
    ));
    assert_eq!(
        controller.status().await.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn v2_ack_from_another_device_session_requires_recovery() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        ack_message_with_session("cmd-session", "session-2", 1, RobotAckStage::Applied),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-session",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    assert!(matches!(
        controller.execute_v2("trace-a", envelope).await,
        Err(RobotError::InvalidProtocol(message)) if message.contains("match")
    ));
    assert_eq!(
        controller.status().await.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn rejected_v2_emergency_stop_cannot_report_ready_or_safe_state() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        rejected_ack_message("emergency-rejected", 1),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "emergency-rejected",
        context.device_session_id,
        context.lease_epoch,
        context.sequence,
        context.max_deadline_ms,
        "emergency-action",
        "emergency-snapshot",
        RobotCommand::EmergencyStop,
    );

    assert!(matches!(
        controller.execute_v2("safety", envelope).await,
        Err(RobotError::CommandRejected(_))
    ));
    let status = controller.status().await;
    assert!(status.stop_pending);
    assert!(status.emergency_stopped);
    assert_eq!(
        status.operating_state,
        RobotOperatingState::RecoveryRequired
    );
}

#[tokio::test]
async fn v2_exchange_demultiplexes_bounded_telemetry_before_ack() {
    let mut telemetry = RobotTelemetry::nominal();
    telemetry.sequence = 2;
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        DeviceMessage::rx(serde_json::to_vec(&telemetry).unwrap()),
        ack_message("cmd-2", 1, RobotAckStage::Applied),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let mut initial = RobotTelemetry::nominal();
    initial.sequence = 1;
    controller.record_telemetry(initial).await.unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-2",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    controller.execute_v2("trace-a", envelope).await.unwrap();
    assert_eq!(controller.status().await.telemetry.unwrap().sequence, 2);
}

#[tokio::test]
async fn capability_session_change_resets_command_fencing_context() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message_with_session("session-1"),
        capabilities_message_with_session("session-2"),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );

    controller.negotiate_capabilities().await.unwrap();
    let first = controller.allocate_v2_command_context().await.unwrap();
    assert_eq!(first.device_session_id, "session-1");
    assert_eq!(first.sequence, 1);
    let mut old_session_telemetry = RobotTelemetry::nominal();
    old_session_telemetry.sequence = 10;
    controller
        .record_telemetry(old_session_telemetry)
        .await
        .unwrap();

    controller.negotiate_capabilities().await.unwrap();
    let second = controller.allocate_v2_command_context().await.unwrap();
    assert_eq!(second.device_session_id, "session-2");
    assert_eq!(second.sequence, 1);
    assert_eq!(
        controller.capabilities().await.unwrap().session_id,
        "session-2"
    );
    let mut new_session_telemetry = RobotTelemetry::nominal();
    new_session_telemetry.sequence = 1;
    controller
        .record_telemetry(new_session_telemetry)
        .await
        .expect("a new device session must start a fresh telemetry sequence");
    assert_eq!(controller.status().await.telemetry.unwrap().sequence, 1);

    let stale = RobotCommandEnvelope::new(
        "stale-session-command",
        "session-1",
        second.lease_epoch,
        second.sequence,
        second.max_deadline_ms,
        "stop-action",
        "stop-snapshot",
        RobotCommand::Stop,
    );
    assert!(matches!(
        controller.execute_v2("safety", stale).await,
        Err(RobotError::InvalidEnvelope(message)) if message.contains("session")
    ));
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn guarded_motion_requires_complete_enriched_telemetry() {
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let limits = RobotLimits::default();
    let controller = RobotController::guarded(device, limits.clone(), guarded_envelope(&limits));
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-3",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    assert!(matches!(
        controller.execute_v2("trace-a", envelope).await,
        Err(RobotError::GuardedTelemetryIncomplete)
    ));
}

#[tokio::test]
async fn guarded_poll_path_records_enriched_session_fenced_telemetry() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        guarded_telemetry_message("session-1", 1, 1),
        ack_message("cmd-poll-guarded", 1, RobotAckStage::Applied),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::guarded(device, limits.clone(), guarded_envelope(&limits));
    controller.negotiate_capabilities().await.unwrap();

    let telemetry = controller.poll_telemetry().await.unwrap();
    assert_eq!(telemetry.sequence, 1);
    controller.acquire_lease("trace-poll").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-poll-guarded",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );
    assert_eq!(
        controller
            .execute_v2("trace-poll", envelope)
            .await
            .unwrap()
            .stage,
        RobotAckStage::Applied
    );
}

#[tokio::test]
async fn guarded_capability_change_rejects_interleaved_prior_session_telemetry() {
    let device = Arc::new(ProtocolDevice::new(vec![
        guarded_telemetry_message("session-1", 7, 7),
        capabilities_message_with_session("session-2"),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::guarded(device, limits.clone(), guarded_envelope(&limits));

    assert!(matches!(
        controller.negotiate_capabilities().await,
        Err(RobotError::InvalidTelemetry(message)) if message.contains("another device session")
    ));
    assert!(matches!(
        controller.poll_telemetry().await,
        Err(RobotError::Device(DeviceError::ReadFailed(_)))
    ));
}

#[tokio::test]
async fn guarded_motion_rejects_frozen_telemetry_before_device_write() {
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let limits = RobotLimits {
        telemetry_timeout: Duration::from_millis(50),
        ..RobotLimits::default()
    };
    let mut safety_envelope = guarded_envelope(&limits);
    safety_envelope.max_telemetry_age_ms = Some(2);
    safety_envelope.max_device_timestamp_age_ms = Some(2);
    let controller = RobotController::guarded(device.clone(), limits, safety_envelope);
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_guarded_telemetry(RobotGuardedTelemetry {
            telemetry: RobotTelemetry::nominal(),
            actual_linear_mm_s: 0,
            actual_angular_mdeg_s: 0,
            device_timestamp_ms: 1,
            clearance_mm: 200,
            device_session_id: "session-1".to_string(),
        })
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(10)).await;
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-stale-telemetry",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    assert!(matches!(
        controller.execute_v2("trace-a", envelope).await,
        Err(RobotError::TelemetryStale)
    ));
    assert_eq!(device.writes().await.len(), 1);
}

#[tokio::test]
async fn guarded_motion_rejects_missing_jerk_before_device_write() {
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let limits = RobotLimits::default();
    let mut safety_envelope = guarded_envelope(&limits);
    safety_envelope.max_jerk_mm_s3 = None;
    let controller = RobotController::guarded(device.clone(), limits, safety_envelope);
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_guarded_telemetry(RobotGuardedTelemetry {
            telemetry: RobotTelemetry::nominal(),
            actual_linear_mm_s: 10,
            actual_angular_mdeg_s: 0,
            device_timestamp_ms: 1,
            clearance_mm: 200,
            device_session_id: "session-1".to_string(),
        })
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-missing-jerk",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(10, 0, 100),
    );

    assert!(matches!(
        controller.execute_v2("trace-a", envelope).await,
        Err(RobotError::InvalidConfig(message)) if message.contains("jerk")
    ));
    assert_eq!(
        device.writes().await.len(),
        1,
        "only the capability handshake may be written"
    );
}

#[tokio::test]
async fn guarded_telemetry_rejects_non_monotonic_device_timestamp() {
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let limits = RobotLimits::default();
    let controller =
        RobotController::guarded(device, limits, guarded_envelope(&RobotLimits::default()));
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_guarded_telemetry(RobotGuardedTelemetry {
            telemetry: RobotTelemetry::nominal(),
            actual_linear_mm_s: 0,
            actual_angular_mdeg_s: 0,
            device_timestamp_ms: 10,
            clearance_mm: 200,
            device_session_id: "session-1".to_string(),
        })
        .await
        .unwrap();
    let mut next = RobotTelemetry::nominal();
    next.sequence = 1;
    assert!(matches!(
        controller
            .record_guarded_telemetry(RobotGuardedTelemetry {
                telemetry: next,
                actual_linear_mm_s: 0,
                actual_angular_mdeg_s: 0,
                device_timestamp_ms: 9,
                clearance_mm: 200,
                device_session_id: "session-1".to_string(),
            })
            .await,
        Err(RobotError::InvalidTelemetry(message)) if message.contains("monotonically")
    ));
}

#[tokio::test]
async fn guarded_motion_passes_conservative_governor_and_ack() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        ack_message("cmd-4", 1, RobotAckStage::Applied),
    ]));
    let limits = RobotLimits::default();
    let controller =
        RobotController::guarded(device.clone(), limits.clone(), guarded_envelope(&limits));
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_guarded_telemetry(RobotGuardedTelemetry {
            telemetry: RobotTelemetry::nominal(),
            actual_linear_mm_s: 10,
            actual_angular_mdeg_s: 0,
            device_timestamp_ms: 1,
            clearance_mm: 200,
            device_session_id: "session-1".to_string(),
        })
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-4",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(10, 0, 100),
    );

    let ack = controller.execute_v2("trace-a", envelope).await.unwrap();
    assert_eq!(ack.stage, RobotAckStage::Applied);
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn v2_exchange_accepts_monotonic_intermediate_ack_stages() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        ack_message("cmd-intermediate", 1, RobotAckStage::Received),
        ack_message("cmd-intermediate", 1, RobotAckStage::Accepted),
        ack_message("cmd-intermediate", 1, RobotAckStage::Applied),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-intermediate",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    let ack = controller.execute_v2("trace-a", envelope).await.unwrap();
    assert_eq!(ack.stage, RobotAckStage::Applied);
}

#[tokio::test]
async fn v2_exchange_rejects_regressed_ack_and_requires_recovery() {
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        ack_message("cmd-regressed", 1, RobotAckStage::Accepted),
        ack_message("cmd-regressed", 1, RobotAckStage::Received),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-regressed",
        "session-1",
        controller.lease_epoch().await,
        1,
        500,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 100),
    );

    assert!(matches!(
        controller.execute_v2("trace-a", envelope).await,
        Err(RobotError::InvalidProtocol(_))
    ));
    assert_eq!(
        controller.status().await.operating_state,
        RobotOperatingState::RecoveryRequired
    );
}

#[tokio::test]
async fn v2_ack_loss_requires_recovery_and_preserves_stop_watchdog() {
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let limits = RobotLimits {
        max_motion_duration: Duration::from_millis(1),
        command_timeout: Duration::from_millis(10),
        ..RobotLimits::default()
    };
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    controller
        .record_telemetry(RobotTelemetry::nominal())
        .await
        .unwrap();
    controller.acquire_lease("trace-a").await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "cmd-timeout",
        "session-1",
        controller.lease_epoch().await,
        1,
        10,
        "action-fp",
        "snapshot-fp",
        RobotCommand::motion(1, 0, 1),
    );

    assert!(controller.execute_v2("trace-a", envelope).await.is_err());
    assert_eq!(
        controller.status().await.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(matches!(
        controller.enforce_watchdog().await,
        Err(RobotError::GuardedRequiresV2)
    ));
    assert!(controller.status().await.stop_pending);
}

#[tokio::test]
async fn v2_stop_ack_loss_requires_recovery_and_preserves_pending_stop() {
    let device = Arc::new(ProtocolDevice::with_timeout_after(
        vec![capabilities_message()],
        1,
    ));
    let limits = RobotLimits {
        command_timeout: Duration::from_millis(10),
        ..RobotLimits::default()
    };
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "stop-timeout",
        context.device_session_id,
        context.lease_epoch,
        context.sequence,
        context.max_deadline_ms,
        "stop-action",
        "stop-snapshot",
        RobotCommand::Stop,
    );

    assert!(matches!(
        controller.execute_v2("safety", envelope).await,
        Err(RobotError::Device(DeviceError::TimedOut(_)))
    ));
    let status = controller.status().await;
    assert!(status.stop_pending);
    assert!(!status.safety_stop_latched);
    assert_eq!(
        status.operating_state,
        RobotOperatingState::RecoveryRequired
    );
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn protocol_poll_defers_ack_instead_of_consuming_it() {
    let telemetry = RobotTelemetry::nominal();
    let device = Arc::new(ProtocolDevice::new(vec![
        ack_message("stale-command", 7, RobotAckStage::Applied),
        DeviceMessage::rx(serde_json::to_vec(&telemetry).unwrap()),
    ]));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );

    assert!(matches!(
        controller.poll_telemetry().await,
        Err(RobotError::InvalidProtocol(_))
    ));
    assert_eq!(controller.poll_telemetry().await.unwrap(), telemetry);
    assert!(device.writes().await.is_empty());
}

#[tokio::test]
async fn v2_protocol_selection_rejects_raw_v1_dispatch() {
    let device = Arc::new(ProtocolDevice::new(Vec::new()));
    let limits = RobotLimits::default();
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );

    assert!(matches!(
        controller
            .execute("trace-a", RobotCommand::motion(1, 0, 100))
            .await,
        Err(RobotError::GuardedRequiresV2)
    ));
    assert!(device.writes().await.is_empty());
}

#[tokio::test]
async fn v2_context_requires_handshake_but_not_an_active_lease() {
    let limits = RobotLimits::default();
    let no_handshake = Arc::new(ProtocolDevice::new(Vec::new()));
    let controller = RobotController::with_options(
        no_handshake,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    assert!(matches!(
        controller.allocate_v2_command_context().await,
        Err(RobotError::UnsupportedCapability(_))
    ));

    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let controller = RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();

    let context: RobotV2CommandContext = controller.allocate_v2_command_context().await.unwrap();
    assert_eq!(context.device_session_id, "session-1");
    assert_eq!(context.lease_epoch, 0);
    assert_eq!(context.sequence, 1);
    assert_eq!(context.max_deadline_ms, 1_000);
}

#[tokio::test]
async fn v2_context_sequence_allocation_is_strict_under_concurrency() {
    let limits = RobotLimits::default();
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let controller = Arc::new(RobotController::with_options(
        device,
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    ));
    controller.negotiate_capabilities().await.unwrap();

    let mut tasks = Vec::new();
    for _ in 0..32 {
        let controller = Arc::clone(&controller);
        tasks.push(tokio::spawn(async move {
            controller
                .allocate_v2_command_context()
                .await
                .unwrap()
                .sequence
        }));
    }
    let mut sequences = Vec::new();
    for task in tasks {
        sequences.push(task.await.unwrap());
    }
    sequences.sort_unstable();
    let expected: Vec<u64> = (1..=32).collect();
    assert_eq!(sequences, expected);
}

#[tokio::test]
async fn v2_context_allows_no_lease_stop_with_safestate_ack() {
    let limits = RobotLimits::default();
    let device = Arc::new(ProtocolDevice::new(vec![
        capabilities_message(),
        ack_message("stop-no-lease", 1, RobotAckStage::SafeState),
    ]));
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    assert_eq!(context.lease_epoch, 0);
    let envelope = RobotCommandEnvelope::new(
        "stop-no-lease",
        context.device_session_id,
        context.lease_epoch,
        context.sequence,
        context.max_deadline_ms,
        "stop-action",
        "stop-snapshot",
        RobotCommand::Stop,
    );

    let ack = controller.execute_v2("safety", envelope).await.unwrap();
    assert_eq!(ack.stage, RobotAckStage::SafeState);
    assert_eq!(device.writes().await.len(), 2);
}

#[tokio::test]
async fn v2_envelope_rejects_epoch_mismatch_before_sending_stop() {
    let limits = RobotLimits::default();
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "stop-stale-epoch",
        context.device_session_id,
        context.lease_epoch.saturating_add(1),
        context.sequence,
        context.max_deadline_ms,
        "stop-action",
        "stop-snapshot",
        RobotCommand::Stop,
    );

    assert!(matches!(
        controller.execute_v2("safety", envelope).await,
        Err(RobotError::InvalidEnvelope(_))
    ));
    assert_eq!(device.writes().await.len(), 1);
}

#[tokio::test]
async fn v2_envelope_still_rejects_zero_epoch_motion() {
    let limits = RobotLimits::default();
    let device = Arc::new(ProtocolDevice::new(vec![capabilities_message()]));
    let controller = RobotController::with_options(
        device.clone(),
        limits.clone(),
        RobotControllerOptions {
            assurance_mode: RobotAssuranceMode::Legacy,
            protocol_mode: RobotProtocolMode::V2,
            safety_envelope: SafetyEnvelope::from_limits(&limits),
        },
    );
    controller.negotiate_capabilities().await.unwrap();
    let context = controller.allocate_v2_command_context().await.unwrap();
    let envelope = RobotCommandEnvelope::new(
        "motion-no-lease",
        context.device_session_id,
        0,
        context.sequence,
        context.max_deadline_ms,
        "motion-action",
        "motion-snapshot",
        RobotCommand::motion(1, 0, 100),
    );

    assert!(matches!(
        controller.execute_v2("motion", envelope).await,
        Err(RobotError::InvalidEnvelope(_))
    ));
    assert_eq!(device.writes().await.len(), 1);
}
