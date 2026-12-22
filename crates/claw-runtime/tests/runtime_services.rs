use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::{
    Action, ActionKind, ChatRequest, ClawError, ExecutionRequest, FunctionCall, Provider, Response,
    StreamChunk, Tool, ToolCall, ToolSemantics,
};
#[cfg(feature = "robot")]
use claw_api::{RobotAssuranceMode, RobotProtocolMode};
use claw_config::Config;
#[cfg(feature = "robot")]
use claw_config::{RobotConfig, RobotTransportConfig};
#[cfg(feature = "robot")]
use claw_device_bridge::{
    RobotAck, RobotAckStage, RobotCommand, RobotCommandEnvelope, RobotDeviceCapabilities,
    RobotTelemetryCapabilities,
};
use claw_runtime::{
    Agent, AgentConfig, AgentToolProfile, CheckpointStore, GraphCommand, GraphOutcome,
    RequestIdentity, RequestStart, RuntimeController, RuntimeFacade, RuntimeProfile,
    RuntimeServices, SessionManager, SqliteCheckpointStore,
};
use futures::future::join_all;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};
#[cfg(feature = "robot")]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(feature = "robot")]
use tokio::net::TcpListener;
use tokio::sync::Notify;

struct RecordingProvider(Arc<Mutex<Vec<String>>>);

struct ConfirmationProvider {
    calls: Arc<AtomicUsize>,
}

struct BlockingProvider {
    started: Arc<Notify>,
    release: Arc<Notify>,
    calls: Arc<AtomicUsize>,
}

/// Provider used by the cross-process recovery test. The first logical call
/// proposes one deliberately unsuccessful, non-idempotent effectful action.
/// The runtime must conservatively persist the resulting action as `Uncertain`
/// and never call this provider again while recovering it.
struct UncertainProvider {
    attempts_marker: PathBuf,
    calls: Arc<AtomicUsize>,
}

impl UncertainProvider {
    fn new(attempts_marker: &Path) -> Self {
        Self {
            attempts_marker: attempts_marker.to_path_buf(),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

/// Test-only effectful tool used to prove that the physical side effect has
/// crossed the execution boundary before the result is lost. It is registered
/// in a replacement kernel/graph runner assembled only by the integration
/// test; production registries and public runtime APIs remain untouched.
struct EffectfulUncertainTool {
    marker: PathBuf,
    calls: Arc<AtomicUsize>,
}

struct ConfirmedEffectTool {
    marker: PathBuf,
}

#[async_trait]
impl Tool for ConfirmedEffectTool {
    fn name(&self) -> &str {
        "confirmed-effect"
    }
    fn description(&self) -> &str {
        "test-only confirmed external effect"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    fn requires_confirmation(&self) -> bool {
        true
    }
    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        append_bounded_marker(&self.marker, "effect");
        Ok("effect committed".into())
    }
    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: false,
            destructive: false,
            external_side_effect: true,
            safety_action: false,
        }
    }

    fn recovery_capabilities_for(
        &self,
        _: &serde_json::Value,
    ) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..Default::default()
        }
    }
}

impl EffectfulUncertainTool {
    fn new(marker: &Path) -> Self {
        Self {
            marker: marker.to_path_buf(),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait]
impl Tool for EffectfulUncertainTool {
    fn name(&self) -> &str {
        RESTART_TOOL_NAME
    }

    fn description(&self) -> &str {
        "test-only effectful action whose acknowledgement is lost"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        append_bounded_marker(&self.marker, &format!("tool_attempt:{attempt}"));
        Err(ClawError::Tool(
            "simulated execution result loss after effect".to_string(),
        ))
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: false,
            destructive: false,
            external_side_effect: true,
            safety_action: false,
        }
    }

    fn recovery_capabilities_for(
        &self,
        _: &serde_json::Value,
    ) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            ..Default::default()
        }
    }
}

const RESTART_MARKER_LIMIT: u64 = 4 * 1024;

fn append_bounded_marker(path: &Path, line: &str) {
    let bytes = format!("{line}\n");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("marker file should be writable");
    let current = file
        .metadata()
        .expect("marker metadata should be readable")
        .len();
    assert!(
        current.saturating_add(bytes.len() as u64) <= RESTART_MARKER_LIMIT,
        "restart marker must remain bounded"
    );
    file.write_all(bytes.as_bytes())
        .expect("marker append should succeed");
    file.sync_all().expect("marker append should be durable");
}

fn write_bounded_marker(path: &Path, contents: &str) {
    assert!(
        contents.len() as u64 <= RESTART_MARKER_LIMIT,
        "restart marker must remain bounded"
    );
    std::fs::write(path, contents).expect("restart identity marker should be writable");
}

fn read_marker_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("restart identity marker should exist")
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

/// Provider that requests one tool call and then answers with plain text, so a
/// single agent cycle contains both a real tool action and a terminal response.
struct ToolThenTextProvider {
    calls: Arc<AtomicUsize>,
    tool_name: String,
    arguments: String,
}

/// Provider that never requests a tool, so the cycle contains no action at all.
struct TextOnlyProvider;

struct RetentionProvider {
    calls: AtomicUsize,
    path: String,
}

#[async_trait]
impl Provider for RetentionProvider {
    fn name(&self) -> &'static str {
        "retention-provider"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        if self.calls.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
            Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "read-input".to_string(),
                    function: FunctionCall {
                        name: "file".to_string(),
                        arguments: serde_json::json!({"action": "read", "path": self.path})
                            .to_string(),
                    },
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            })
        } else {
            Ok(Response {
                content: Some("done".to_string()),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            })
        }
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider("streaming is not used".to_string()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["retention".to_string()])
    }
}

#[async_trait]
impl Provider for TextOnlyProvider {
    fn name(&self) -> &'static str {
        "text-only"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        Ok(Response {
            content: Some("here is the answer".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Ok(Box::new(futures::stream::empty()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["text-only".to_string()])
    }
}

#[async_trait]
impl Provider for ToolThenTextProvider {
    fn name(&self) -> &'static str {
        "tool-then-text"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "ecc-action-1".to_string(),
                    function: FunctionCall {
                        name: self.tool_name.clone(),
                        arguments: self.arguments.clone(),
                    },
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            });
        }
        Ok(Response {
            content: Some("the motion completed".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider("streaming is not used".to_string()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["tool-then-text".to_string()])
    }
}

/// Tool whose output carries a terminal device acknowledgement, exactly as the
/// guarded robot path emits it once the device has proven the effect.
struct DeviceAckTool {
    output: String,
}

#[async_trait]
impl Tool for DeviceAckTool {
    fn name(&self) -> &str {
        "robot_control"
    }

    fn description(&self) -> &str {
        "test-only tool reporting a terminal device acknowledgement"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        Ok(self.output.clone())
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: true,
            destructive: false,
            external_side_effect: true,
            safety_action: false,
        }
    }

    fn recovery_capabilities_for(
        &self,
        _: &serde_json::Value,
    ) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..Default::default()
        }
    }
}

#[async_trait]
impl Provider for UncertainProvider {
    fn name(&self) -> &'static str {
        "facade-restart-uncertain"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
        append_bounded_marker(&self.attempts_marker, &format!("chat_attempt:{attempt}"));
        if attempt == 0 {
            Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: RESTART_UNCERTAIN_ACTION.to_string(),
                    function: FunctionCall {
                        name: RESTART_TOOL_NAME.to_string(),
                        arguments: serde_json::json!({}).to_string(),
                    },
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            })
        } else {
            Ok(Response {
                content: Some("unexpected provider continuation".to_string()),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            })
        }
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "streaming is not used in this test".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["facade-restart-uncertain".to_string()])
    }
}

#[async_trait]
impl Provider for ConfirmationProvider {
    fn name(&self) -> &'static str {
        "facade-confirmation"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "facade-confirmation-call".to_string(),
                    function: FunctionCall {
                        name: "file".to_string(),
                        arguments: serde_json::json!({
                            "action": "read",
                            "path": "Cargo.toml"
                        })
                        .to_string(),
                    },
                }]),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
            })
        } else {
            Ok(Response {
                content: Some("confirmation completed".to_string()),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            })
        }
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "streaming is not used in this test".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["facade-confirmation".to_string()])
    }
}

#[async_trait]
impl Provider for BlockingProvider {
    fn name(&self) -> &'static str {
        "facade-blocking"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        self.release.notified().await;
        Ok(Response {
            content: Some("done".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "streaming is not used in this test".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["facade-blocking".to_string()])
    }
}

#[async_trait]
impl Provider for RecordingProvider {
    fn name(&self) -> &'static str {
        "recording"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        let names = request
            .tools
            .as_deref()
            .map(|tools| {
                tools
                    .iter()
                    .map(|tool| tool.function.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        *self.0.lock().expect("recording provider mutex poisoned") = names;
        Ok(Response {
            content: Some("done".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Ok(Box::new(futures::stream::empty()))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["recording".to_string()])
    }
}

/// Drive one real agent cycle and return the ECC closure it published.
async fn run_cycle_and_capture_ecc(
    provider: Arc<dyn Provider>,
    tool: Option<DeviceAckTool>,
) -> claw_runtime::intelligence::EccClosure {
    let tools: Vec<Arc<dyn Tool>> = tool
        .into_iter()
        .map(|tool| Arc::new(tool) as Arc<dyn Tool>)
        .collect();
    let mut agent = Agent::new(provider, tools, AgentConfig::default());
    let captured = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&captured);
    agent
        .process_with_trace_and_events_with_ecc_and_input(
            "ecc-trace",
            "move the arm",
            &[],
            |_event| {},
            move |closure, _candidate| {
                *sink.lock().expect("ecc sink should be lockable") = Some(closure);
            },
        )
        .await
        .expect("cycle should complete");
    captured
        .lock()
        .expect("ecc sink should be lockable")
        .clone()
        .expect("a terminal cycle must publish exactly one closure")
}

/// A cycle whose action the device confirmed is the only path that can produce
/// an `env_success` verdict, and the evidence must name that exact action.
#[tokio::test]
async fn a_device_acknowledged_action_yields_an_environment_verdict() {
    let closure = run_cycle_and_capture_ecc(
        Arc::new(ToolThenTextProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            tool_name: "robot_control".to_string(),
            arguments: serde_json::json!({}).to_string(),
        }),
        Some(DeviceAckTool {
            output: serde_json::json!({
                "ok": true,
                "action": "move",
                "application_status": "applied",
                "ack_stage": "applied",
            })
            .to_string(),
        }),
    )
    .await;

    let verdict = closure
        .verdict
        .as_ref()
        .expect("a committed action must carry a verdict");
    assert_eq!(verdict.outcome, "env_success");
    assert_eq!(verdict.source, "device_ack");
    assert!(closure.env_success());
    assert_eq!(verdict.evidence.len(), 1);
    assert_eq!(verdict.evidence[0].action_id, "ecc-action-1");
    assert_eq!(verdict.evidence[0].tool_name, "robot_control");
    assert_eq!(verdict.evidence[0].ack_stage.as_deref(), Some("applied"));
    assert!(
        verdict.evidence[0].run_id.contains("ecc-action-1"),
        "provenance must identify the durable run that owns the action"
    );
}

/// The legacy write path reaches the host but never the device. It must not be
/// reported as an environment-confirmed success.
#[tokio::test]
async fn an_unacknowledged_device_write_is_not_a_confirmed_success() {
    let closure = run_cycle_and_capture_ecc(
        Arc::new(ToolThenTextProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            tool_name: "robot_control".to_string(),
            arguments: serde_json::json!({}).to_string(),
        }),
        Some(DeviceAckTool {
            output: serde_json::json!({
                "ok": true,
                "action": "stop",
                "application_status": "unconfirmed",
                "safe_state": "unconfirmed",
                "safe_state_confirmed": false,
                "safe_state_confirmation_source": "device_ack_unavailable",
            })
            .to_string(),
        }),
    )
    .await;

    let verdict = closure.verdict.as_ref().expect("an action ran");
    assert_eq!(verdict.outcome, "env_failure");
    assert!(!closure.env_success());
    assert_eq!(verdict.evidence[0].ack_stage, None);
}

/// A pure chat turn runs no action, so the environment never decides and the
/// cycle stays permanently unknown.
#[tokio::test]
async fn a_chat_only_cycle_is_never_given_a_verdict() {
    let closure = run_cycle_and_capture_ecc(Arc::new(TextOnlyProvider), None).await;

    assert!(
        closure.verdict.is_none(),
        "a cycle with no tool action must leave the verdict unknown"
    );
    assert!(!closure.env_success());
}

/// A tool the runtime cannot resolve is a proven absence of effect, never a
/// success, and must not be mistaken for environment confirmation.
#[tokio::test]
async fn an_unresolvable_tool_is_a_failure_not_a_confirmation() {
    let closure = run_cycle_and_capture_ecc(
        Arc::new(ToolThenTextProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            tool_name: "robot_control".to_string(),
            arguments: serde_json::json!({}).to_string(),
        }),
        None,
    )
    .await;

    let verdict = closure
        .verdict
        .as_ref()
        .expect("an attempted action is still an action");
    assert_eq!(verdict.outcome, "env_failure");
    assert!(!closure.env_success());
}

#[tokio::test]
async fn runtime_services_create_the_shared_audit_log() {
    let root = std::env::temp_dir().join(format!("claw-runtime-services-{}", uuid::Uuid::new_v4()));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("memory");
    config.memory.path = root.join("long-term.sqlite3");

    let services = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
        .await
        .expect("shared runtime should start");

    assert!(root.join("logs").join("audit.jsonl").is_file());
    assert!(!services.kernel().tool_names().is_empty());
    services
        .log_manager()
        .record("info", "test.runtime", "bounded diagnostic record");
    let logs = services
        .read_logs(None, 10)
        .await
        .expect("diagnostic logs should be readable");
    assert!(
        logs.iter()
            .any(|entry| entry.message == "bounded diagnostic record")
    );
    assert_eq!(services.log_status().retention_days, 30);
    services.shutdown().await.expect("runtime should stop");
    assert!(!services.kernel().is_accepting());
    let denied = services
        .kernel()
        .dispatch(ExecutionRequest::new(
            "after-shutdown",
            "must remain closed",
            Action::new(
                "closed",
                ActionKind::Custom("file".to_string()),
                "file",
                serde_json::json!({"action": "read", "path": "Cargo.toml"}),
            ),
        ))
        .await;
    assert!(
        denied
            .error
            .as_deref()
            .is_some_and(|error| error.contains("shutting down"))
    );

    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn confirmation_rejection_uses_the_shared_hashed_audit_log() {
    let root = std::env::temp_dir().join(format!("claw-runtime-audit-{}", uuid::Uuid::new_v4()));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("memory");
    config.memory.path = root.join("long-term.sqlite3");
    let services = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
        .await
        .expect("shared runtime should start");
    let request = ExecutionRequest::new(
        "trace",
        "cancel a tool",
        Action::new(
            "cancelled",
            ActionKind::Shell,
            "bash",
            serde_json::json!({"command": "echo audit-secret"}),
        ),
    );

    services
        .kernel()
        .confirmation_rejected(&request, "user cancelled")
        .unwrap();
    drop(services);

    let audit = std::fs::read_to_string(root.join("logs").join("audit.jsonl")).unwrap();
    assert!(audit.contains("confirmation_rejected"));
    assert!(!audit.contains("audit-secret"));
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn runtime_binding_keeps_tools_policy_and_recovery_coherent() {
    let root = std::env::temp_dir().join(format!("claw-runtime-bind-{}", uuid::Uuid::new_v4()));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("memory");
    config.memory.path = root.join("long-term.sqlite3");
    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );

    let advertised = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::clone(&advertised)));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await.unwrap();
    services
        .session_manager()
        .ensure_session("binding-thread", "Binding")
        .await
        .unwrap();
    let mut events = facade.subscribe();
    let accepted = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "binding-thread".to_string(),
            request_id: "runtime-binding-request".to_string(),
            user_message: "hello".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("the request should complete through the shared runtime");
    facade.acknowledge(&accepted.run_id).await.unwrap();
    assert_eq!(services.memory().count().await.unwrap(), 1);

    let mut expected = services.kernel().tool_names();
    let mut actual = advertised.lock().unwrap().clone();
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);

    facade.shutdown().await.expect("runtime should stop");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn facade_retention_bounds_acknowledged_tool_graphs() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("input.txt"), "retention test").unwrap();
    let mut config = Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    config.security.allowed_paths = vec![root.path().to_path_buf()];
    config.agent.stream = false;
    config.runtime.max_terminal_requests = 2;
    config.memory.max_entries = 2;
    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .unwrap(),
    );
    let provider: Arc<dyn Provider> = Arc::new(RetentionProvider {
        calls: AtomicUsize::new(0),
        path: root.path().join("input.txt").to_string_lossy().into_owned(),
    });
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config.clone(),
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await.unwrap();
    services
        .session_manager()
        .ensure_session("retention-thread", "Retention")
        .await
        .unwrap();
    let fingerprint = facade.current_snapshot().fingerprint.clone();
    let mut events = facade.subscribe();
    for index in 0..8 {
        let request = claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "retention-thread".to_string(),
            request_id: format!("retention-{index}"),
            user_message: format!("read input {index}"),
            snapshot_fingerprint: fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        };
        let run = facade.start(request.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.run_id.as_deref() == Some(run.run_id.as_str()) {
                    match event.kind {
                        claw_api::RuntimeEventKind::Completed { .. } => break,
                        kind @ (claw_api::RuntimeEventKind::Failed { .. }
                        | claw_api::RuntimeEventKind::ConfirmationRequired { .. }
                        | claw_api::RuntimeEventKind::RecoveryRequired { .. }) => {
                            panic!("unexpected retention run event: {kind:?}");
                        }
                        _ => {}
                    }
                }
            }
        })
        .await
        .unwrap();
        facade.acknowledge(&run.run_id).await.unwrap();
        let expected_memories = (index + 1).min(2);
        assert_eq!(services.memory().count().await.unwrap(), expected_memories);
        let replay = facade.start(request).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, run.run_id);
        assert_eq!(services.memory().count().await.unwrap(), expected_memories);
    }
    let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
    let options = SqliteConnectOptions::new()
        .filename(&graph_path)
        .read_only(true);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let (runs, completed, actions, committed): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM graph_runs), (SELECT COUNT(*) FROM graph_runs WHERE json_extract(CAST(data AS TEXT), '$.status') = 'completed'), (SELECT COUNT(*) FROM tool_actions), (SELECT COUNT(*) FROM tool_actions WHERE json_extract(CAST(data AS TEXT), '$.phase') = 'committed')",
    ).fetch_one(&mut connection).await.unwrap();
    assert_eq!((runs, completed, actions, committed), (2, 2, 2, 2));
    let (orphan_steps, orphan_actions, graphs_without_steps): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM graph_steps s WHERE NOT EXISTS (SELECT 1 FROM graph_runs g WHERE g.run_id = s.run_id)), (SELECT COUNT(*) FROM tool_actions a WHERE NOT EXISTS (SELECT 1 FROM graph_runs g WHERE g.run_id = a.run_id)), (SELECT COUNT(*) FROM graph_runs g WHERE NOT EXISTS (SELECT 1 FROM graph_steps s WHERE s.run_id = g.run_id))",
    ).fetch_one(&mut connection).await.unwrap();
    assert_eq!(
        (orphan_steps, orphan_actions, graphs_without_steps),
        (0, 0, 0)
    );
    connection.close().await.unwrap();
    let memory_options = SqliteConnectOptions::new()
        .filename(&config.memory.path)
        .read_only(true);
    let mut memory_connection = sqlx::SqliteConnection::connect_with(&memory_options)
        .await
        .unwrap();
    let (requests, memories): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM runtime_requests), (SELECT COUNT(*) FROM memories)",
    )
    .fetch_one(&mut memory_connection)
    .await
    .unwrap();
    assert_eq!((requests, memories), (2, 2));
    memory_connection.close().await.unwrap();
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn facade_acknowledgement_flushes_terminal_events_and_checkpoint() {
    let root =
        std::env::temp_dir().join(format!("claw-runtime-facade-ack-{}", uuid::Uuid::new_v4()));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::new(Mutex::new(Vec::new()))));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");
    services
        .session_manager()
        .ensure_session("facade-ack-thread", "Facade ACK")
        .await
        .expect("session should exist");

    let mut events = facade.subscribe();
    let accepted = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "facade-ack-thread".to_string(),
            request_id: "facade-ack-request".to_string(),
            user_message: "hello".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("request should be accepted");

    let completed_message = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                && let claw_api::RuntimeEventKind::Completed { message } = event.kind
            {
                break message;
            }
        }
    })
    .await
    .expect("request should complete");
    assert_eq!(completed_message.content.text_projection(), "done");
    let pending = facade.get_run_snapshot(&accepted.run_id).await.unwrap();
    assert_eq!(
        pending.state,
        claw_api::RunLifecycleState::CompletedPendingAck
    );
    assert_eq!(pending.messages.last(), Some(&completed_message));
    let durable = services
        .session_manager()
        .get_request("runtime", &accepted.thread_id, &accepted.request_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(durable.messages.last(), Some(&completed_message));

    assert!(
        services
            .checkpoint_manager()
            .has_checkpoint(&accepted.trace_id)
            .await
            .expect("checkpoint lookup should work")
    );
    facade
        .acknowledge(&accepted.run_id)
        .await
        .expect("acknowledgement should flush and persist");
    assert!(
        !services
            .checkpoint_manager()
            .has_checkpoint(&accepted.trace_id)
            .await
            .expect("checkpoint lookup should work")
    );
    let snapshot = facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("run snapshot should remain readable");
    assert_eq!(snapshot.state, claw_api::RunLifecycleState::Completed);
    assert!(!snapshot.ack_required);
    let durable_events = services
        .session_manager()
        .runtime_events_page(
            "runtime",
            &accepted.thread_id,
            &accepted.request_id,
            0,
            (64, 512 * 1024),
        )
        .await
        .expect("runtime event query should remain readable");
    assert!(
        durable_events.events.is_empty(),
        "ACK must remove presentation events while retaining the request tombstone"
    );
    assert!(durable_events.resync_required);
    assert_eq!(durable_events.next_sequence, 0);
    let tombstone = services
        .session_manager()
        .get_request("runtime", &accepted.thread_id, &accepted.request_id)
        .await
        .expect("request tombstone should remain readable")
        .expect("request tombstone should remain after ACK");
    assert!(
        tombstone.messages.is_empty(),
        "ACK must not retain a second full transcript in the request tombstone"
    );
    let session = services
        .session_manager()
        .get(&accepted.thread_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.messages.last(), Some(&completed_message));
    assert_eq!(
        session
            .messages
            .iter()
            .filter(|message| **message == completed_message)
            .count(),
        1,
        "ACK must preserve exactly one completed response in session history"
    );
    assert!(
        facade
            .list_run_snapshots()
            .await
            .expect("run projection should remain readable")
            .is_empty()
    );

    let (first_shutdown, second_shutdown) = tokio::join!(facade.shutdown(), facade.shutdown());
    first_shutdown.expect("first facade shutdown should succeed");
    second_shutdown.expect("concurrent facade shutdown should be idempotent");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn facade_serializes_concurrent_confirmation_resume() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-facade-resume-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.security.allowed_paths = vec![root.join("allowed")];

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let provider: Arc<dyn Provider> = Arc::new(ConfirmationProvider {
        calls: Arc::clone(&calls),
    });
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");
    services
        .session_manager()
        .ensure_session("facade-resume-thread", "Facade resume")
        .await
        .expect("session should exist");

    let mut events = facade.subscribe();
    let accepted = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "facade-resume-thread".to_string(),
            request_id: "facade-resume-request".to_string(),
            user_message: "run the confirmed action".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("request should be accepted");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if matches!(
                event.kind,
                claw_api::RuntimeEventKind::ConfirmationRequired { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("request should pause for confirmation");

    let resume_results = join_all((0..2).map(|_| {
        let facade = Arc::clone(&facade);
        let run_id = accepted.run_id.clone();
        async move { facade.resume(&run_id, true).await }
    }))
    .await;
    assert_eq!(
        resume_results
            .iter()
            .filter(|result| result.is_ok())
            .count(),
        1,
        "exactly one concurrent resume may start the provider continuation: {resume_results:?}"
    );
    assert_eq!(
        resume_results
            .iter()
            .filter(|result| result.is_err())
            .count(),
        1,
        "the duplicate resume must be rejected explicitly"
    );

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. }) {
                break;
            }
        }
    })
    .await
    .expect("approved continuation should complete");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    facade
        .acknowledge(&accepted.run_id)
        .await
        .expect("completed continuation should acknowledge");
    facade.shutdown().await.expect("facade should shut down");
    std::fs::remove_dir_all(root).ok();
}

/// K-1: a rejected confirmation must reach the durable graph run.
///
/// `facade::cancel` used to re-wrap `ActionSummary::action_id` as
/// `agent:{trace}:tool:{action_id}` even though that field already held a full
/// `agent:{trace}:tool:{call}` run id. The graph runner then answered
/// `Failed("not found")`, the facade swallowed that as a provider-only run, and
/// the durable checkpoint stayed in `AwaitConfirmation` forever.
#[tokio::test]
async fn facade_reject_cancels_the_durable_graph_run() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-facade-reject-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.security.allowed_paths = vec![root.join("allowed")];
    let attempted_path = root.join("graph-audit-secret.txt");

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let provider: Arc<dyn Provider> = Arc::new(ToolThenTextProvider {
        calls: Arc::new(AtomicUsize::new(0)),
        tool_name: "file".into(),
        arguments: serde_json::json!({
            "action": "write",
            "path": attempted_path,
            "content": "graph-audit-secret"
        })
        .to_string(),
    });
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config.clone(),
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");
    services
        .session_manager()
        .ensure_session("facade-reject-thread", "Facade reject")
        .await
        .expect("session should exist");

    let mut events = facade.subscribe();
    let accepted = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "facade-reject-thread".to_string(),
            request_id: "facade-reject-request".to_string(),
            user_message: "run the confirmed action".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("request should be accepted");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if matches!(
                event.kind,
                claw_api::RuntimeEventKind::ConfirmationRequired { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("request should pause for confirmation");

    let waiting = facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("waiting snapshot should be readable");
    let pending = waiting
        .pending_action
        .as_ref()
        .expect("a waiting confirmation must project a pending action");
    // K-1 invariant: `run_id` is the durable graph run id and `action_id` is
    // empty because `ConfirmationRequired` carries no separate tool call id.
    assert!(
        pending
            .run_id
            .starts_with(&format!("{}:tool:", accepted.run_id)),
        "pending_action.run_id must be the durable graph run id, got {}",
        pending.run_id
    );
    assert!(
        pending.action_id.is_empty(),
        "ConfirmationRequired has no bare tool call id, got {}",
        pending.action_id
    );
    let durable_run_id = pending.run_id.clone();

    facade
        .resume(&accepted.run_id, false)
        .await
        .expect("rejecting a confirmation should be accepted");

    // Independent durable reader: the checkpoint itself must be Cancelled,
    // which is only reachable through the facade's own graph run id.
    let graph_url = format!(
        "sqlite://{}",
        root.join("runtime")
            .join("graph-checkpoints.db")
            .to_string_lossy()
            .replace('\\', "/")
    );
    let store = SqliteCheckpointStore::new(&graph_url)
        .await
        .expect("durable graph store should reopen for verification");
    let checkpoint = store
        .load(&durable_run_id)
        .await
        .expect("durable graph checkpoint should load")
        .expect("the rejected confirmation must still own a durable graph run");
    assert_eq!(
        checkpoint.status,
        claw_runtime::RunStatus::Cancelled,
        "rejecting a confirmation must cancel the durable graph run"
    );

    // The unowned graph API cannot control a facade-owned run, even after
    // cancellation. Owned terminal idempotence is covered in graph unit tests.
    let outcome = services
        .graph_runner()
        .command(GraphCommand::Cancel {
            run_id: durable_run_id.clone(),
            reason: "verification".to_string(),
        })
        .await;
    assert!(
        matches!(&outcome, GraphOutcome::Failed(reason) if reason == "graph run owner does not match"),
        "the unowned graph API must preserve the original owner: {outcome:?}"
    );
    assert!(matches!(
        services
            .graph_runner()
            .command(GraphCommand::Resume {
                run_id: durable_run_id.clone(),
                approved: true,
            })
            .await,
        GraphOutcome::Failed(reason) if reason == "graph run owner does not match"
    ));
    assert_eq!(
        store.load(&durable_run_id).await.unwrap().unwrap().sequence,
        checkpoint.sequence,
        "unowned terminal commands must not modify the durable graph"
    );

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if matches!(event.kind, claw_api::RuntimeEventKind::Cancelled { .. })
                && event.state == claw_api::RunLifecycleState::Cancelled
            {
                break;
            }
        }
    })
    .await
    .expect("rejected confirmation must publish a terminal cancellation");

    let snapshot = facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("cancelled snapshot should be readable");
    assert_eq!(
        snapshot.state,
        claw_api::RunLifecycleState::Cancelled,
        "a rejected confirmation must not stay in WaitingConfirmation"
    );

    let resume_error = facade
        .resume(&accepted.run_id, true)
        .await
        .expect_err("a cancelled run must not resume");
    assert!(
        matches!(resume_error, claw_runtime::RuntimeFacadeError::Claw(_)),
        "unexpected resume error: {resume_error:?}"
    );

    facade.shutdown().await.expect("facade should shut down");
    let audit = std::fs::read_to_string(root.join("logs").join("audit.jsonl")).unwrap();
    assert!(audit.contains("confirmation_rejected"));
    assert!(!audit.contains("graph-audit-secret"));
    assert!(!attempted_path.exists());
    store.close().await;
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn facade_reconstructs_waiting_and_committed_runs_after_restart() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-facade-restart-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    let workspace_root = std::env::current_dir().expect("workspace root should be available");
    config.workspace.root = workspace_root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = 1;
    config.security.allowed_paths = vec![root.join("allowed")];

    let calls = Arc::new(AtomicUsize::new(0));
    let services1 = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("first runtime should start"),
    );
    let provider1: Arc<dyn Provider> = Arc::new(ConfirmationProvider {
        calls: Arc::clone(&calls),
    });
    let factory_provider1 = Arc::clone(&provider1);
    let controller1 = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config.clone(),
            provider1,
            services1.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider1))),
        )
        .unwrap(),
    );
    let facade1 = RuntimeFacade::new(Arc::clone(&controller1), Arc::clone(&services1));
    facade1
        .initialize()
        .await
        .expect("first facade should initialize");
    services1
        .session_manager()
        .ensure_session("facade-restart-thread", "Facade restart")
        .await
        .expect("session should exist");

    let mut events1 = facade1.subscribe();
    let accepted = facade1
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "facade-restart-thread".to_string(),
            request_id: "facade-restart-request".to_string(),
            user_message: "run the confirmed action".to_string(),
            snapshot_fingerprint: facade1.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("request should be accepted");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events1
                .recv()
                .await
                .expect("confirmation event should arrive");
            if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                && matches!(
                    event.kind,
                    claw_api::RuntimeEventKind::ConfirmationRequired { .. }
                )
            {
                break;
            }
        }
    })
    .await
    .expect("request should pause before shutdown");
    let waiting = facade1
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("waiting snapshot should be available");
    assert_eq!(
        waiting.state,
        claw_api::RunLifecycleState::WaitingConfirmation
    );
    assert_eq!(
        facade1.run_capacity(),
        (1, 0, 1, 0),
        "waiting confirmation must release the run admission slot"
    );
    let waiting_sequence = waiting.sequence;
    let fingerprint = waiting.snapshot_fingerprint.clone();

    // A graceful shutdown must detach the in-memory worker but leave the
    // durable confirmation request resumable by a newly assembled facade.
    facade1
        .shutdown()
        .await
        .expect("first facade should shut down");
    drop(facade1);
    drop(controller1);
    drop(services1);

    let services2 = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("second runtime should start from the same state files"),
    );
    let provider2: Arc<dyn Provider> = Arc::new(ConfirmationProvider {
        calls: Arc::clone(&calls),
    });
    let factory_provider2 = Arc::clone(&provider2);
    let controller2 = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config.clone(),
            provider2,
            services2.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider2))),
        )
        .unwrap(),
    );
    let facade2 = RuntimeFacade::new(Arc::clone(&controller2), Arc::clone(&services2));
    facade2
        .initialize()
        .await
        .expect("second facade should initialize");
    let reconstructed = facade2
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("waiting request should survive restart");
    assert_eq!(
        reconstructed.state,
        claw_api::RunLifecycleState::WaitingConfirmation
    );
    assert_eq!(reconstructed.sequence, waiting_sequence);
    assert_eq!(reconstructed.snapshot_fingerprint, fingerprint);

    let mut events2 = facade2.subscribe();
    facade2
        .resume(&accepted.run_id, true)
        .await
        .expect("reconstructed confirmation should resume");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events2
                .recv()
                .await
                .expect("completion event should arrive");
            if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("resumed request should complete");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Leave the committed/ack-required record durable through another process
    // boundary, then acknowledge it from the reconstructed facade.
    let committed = facade2
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("committed snapshot should be available");
    assert_eq!(
        committed.state,
        claw_api::RunLifecycleState::CompletedPendingAck
    );
    assert!(committed.ack_required);
    assert_eq!(
        committed.messages.last().unwrap().content.text_projection(),
        "confirmation completed"
    );
    facade2
        .shutdown()
        .await
        .expect("second facade should shut down");
    drop(facade2);
    drop(controller2);
    drop(services2);

    let services3 = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("third runtime should start from committed state"),
    );
    let provider3: Arc<dyn Provider> = Arc::new(ConfirmationProvider {
        calls: Arc::clone(&calls),
    });
    let factory_provider3 = Arc::clone(&provider3);
    let controller3 = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider3,
            services3.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider3))),
        )
        .unwrap(),
    );
    let facade3 = RuntimeFacade::new(Arc::clone(&controller3), Arc::clone(&services3));
    facade3
        .initialize()
        .await
        .expect("third facade should initialize");
    let committed_after_restart = facade3
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("committed request should survive a second restart");
    assert_eq!(
        committed_after_restart.state,
        claw_api::RunLifecycleState::CompletedPendingAck
    );
    assert!(committed_after_restart.ack_required);
    assert_eq!(committed_after_restart.messages, committed.messages);
    facade3
        .acknowledge(&accepted.run_id)
        .await
        .expect("reconstructed committed run should acknowledge");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    facade3
        .shutdown()
        .await
        .expect("third facade should shut down");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn facade_rejects_at_capacity_without_claim_and_reclaims_slot() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-facade-admission-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = 1;
    config.runtime.resources.waiting_tasks = 0;

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let provider: Arc<dyn Provider> = Arc::new(BlockingProvider {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        calls: Arc::clone(&calls),
    });
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");
    for (thread_id, name) in [
        ("admission-thread-1", "Admission one"),
        ("admission-thread-2", "Admission two"),
    ] {
        services
            .session_manager()
            .ensure_session(thread_id, name)
            .await
            .expect("session should exist");
    }

    let fingerprint = facade.current_snapshot().fingerprint.clone();
    let first_request = claw_api::CommandRequest {
        skill_invocations: None,
        thread_id: "admission-thread-1".to_string(),
        request_id: "admission-request-1".to_string(),
        user_message: "first".to_string(),
        snapshot_fingerprint: fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    };
    let first = facade
        .start(first_request.clone())
        .await
        .expect("first request should be accepted");
    started.notified().await;

    let replay_busy = facade
        .start(first_request.clone())
        .await
        .expect_err("the bounded entry rejects duplicates while full");
    assert!(matches!(
        replay_busy,
        claw_runtime::RuntimeFacadeError::Claw(ClawError::Busy {
            scope, limit: 1, active: 1
        }) if scope == "runtime_tasks"
    ));
    let running = facade.get_run_snapshot(&first.run_id).await.unwrap();
    assert_eq!(running.run_id, first.run_id);
    assert_eq!(running.request_id, first_request.request_id);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let busy = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "admission-thread-2".to_string(),
            request_id: "admission-request-2".to_string(),
            user_message: "second".to_string(),
            snapshot_fingerprint: fingerprint,
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect_err("second request should be rejected at capacity");
    assert!(matches!(
        busy,
        claw_runtime::RuntimeFacadeError::Claw(ClawError::Busy {
            scope,
            limit: 1,
            active: 1
        }) if scope == "runtime_tasks"
    ));
    assert_eq!(facade.run_capacity(), (1, 1, 0, 2));
    if std::env::var_os("FSQ_STRESS_METRICS").is_some() {
        let (_, _, _, rejected) = facade.run_capacity();
        println!(
            "admission_metrics peak_concurrency={} outstanding_peak={} token_batch_peak={} busy_count={} accepted={}",
            facade.peak_run_usage(),
            facade.peak_outstanding_usage(),
            facade.peak_token_batch_bytes(),
            rejected,
            1
        );
    }
    assert!(
        services
            .session_manager()
            .get_request("runtime", "admission-thread-2", "admission-request-2")
            .await
            .expect("request lookup should succeed")
            .is_none()
    );

    let mut events = facade.subscribe();
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if event.run_id.as_deref() == Some(first.run_id.as_str())
                && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("first request should complete");
    facade
        .acknowledge(&first.run_id)
        .await
        .expect("first request should acknowledge");
    let replay = facade
        .start(first_request.clone())
        .await
        .expect("the original request should replay after capacity returns");
    assert!(replay.replay);
    assert_eq!(replay.run_id, first.run_id);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let mut conflict = first_request;
    conflict.user_message = "different content".to_string();
    assert!(matches!(
        facade.start(conflict).await,
        Err(claw_runtime::RuntimeFacadeError::Claw(
            ClawError::IdempotencyConflict { .. }
        ))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "admission-thread-2".to_string(),
            request_id: "admission-request-2".to_string(),
            user_message: "second".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("slot should be reclaimed after completion");
    started.notified().await;
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if event.run_id.as_deref() == Some(second.run_id.as_str())
                && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("second request should complete");
    facade
        .acknowledge(&second.run_id)
        .await
        .expect("second request should acknowledge");
    facade.shutdown().await.expect("facade should shut down");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn facade_releases_unacknowledged_terminal_controls_and_preserves_durable_replay() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-terminal-controls-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = 1;
    config.runtime.max_outstanding_runs = 2;

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::new(Mutex::new(Vec::new()))));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");
    for index in 0..3 {
        services
            .session_manager()
            .ensure_session(&format!("terminal-thread-{index}"), "Terminal control")
            .await
            .expect("session should exist");
    }

    let fingerprint = facade.current_snapshot().fingerprint.clone();
    let mut events = facade.subscribe();
    let mut accepted = Vec::new();
    for index in 0..2 {
        let run = facade
            .start(claw_api::CommandRequest {
                skill_invocations: None,
                thread_id: format!("terminal-thread-{index}"),
                request_id: format!("terminal-request-{index}"),
                user_message: format!("request {index}"),
                snapshot_fingerprint: fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
            })
            .await
            .expect("request should complete within the retained control bound");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.expect("runtime event should arrive");
                if event.run_id.as_deref() == Some(run.run_id.as_str())
                    && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
                {
                    break;
                }
            }
        })
        .await
        .expect("request should reach completed-pending-ack");
        accepted.push(run);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while controller.active_lease_count() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("completed-pending-ack controls must release their runtime leases");

    let replay = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "terminal-thread-0".to_string(),
            request_id: "terminal-request-0".to_string(),
            user_message: "request 0".to_string(),
            snapshot_fingerprint: fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("replay must remain available at the retained control bound");
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted[0].run_id);

    let third = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "terminal-thread-2".to_string(),
            request_id: "terminal-request-2".to_string(),
            user_message: "request 2".to_string(),
            snapshot_fingerprint: fingerprint,
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .expect("durable-only ACK backlog must not retain full controls or block new work");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.expect("runtime event should arrive");
            if event.run_id.as_deref() == Some(third.run_id.as_str())
                && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
            {
                break;
            }
        }
    })
    .await
    .expect("third request should complete");
    accepted.push(third);

    for run in accepted {
        facade
            .acknowledge(&run.run_id)
            .await
            .expect("retained completion should acknowledge");
    }
    facade.shutdown().await.expect("facade should shut down");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn facade_completes_and_reclaims_many_concurrent_runs() {
    let stress_mode = std::env::var_os("FSQ_STRESS_METRICS").is_some();
    let configured_concurrency = std::env::var("FSQ_ADMISSION_CONCURRENCY")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map_or(32, |value| value.clamp(1, 256));
    let run_count = if stress_mode {
        std::env::var("FSQ_ADMISSION_ITERATIONS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .map_or(configured_concurrency, |value| value.clamp(10, 10_000))
    } else {
        configured_concurrency
    };
    let admission_capacity = configured_concurrency.min(8);
    let uses_batches = stress_mode || run_count > admission_capacity;
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-facade-concurrent-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = admission_capacity;

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::new(Mutex::new(Vec::new()))));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");

    let mut thread_ids = Vec::with_capacity(run_count);
    for index in 0..run_count {
        let thread_id = format!("facade-concurrent-thread-{index}");
        services
            .session_manager()
            .ensure_session(&thread_id, &format!("Concurrent {index}"))
            .await
            .expect("session should exist");
        thread_ids.push(thread_id);
    }

    let mut events = facade.subscribe();
    let fingerprint = facade.current_snapshot().fingerprint.clone();
    let mut accepted = Vec::with_capacity(run_count);
    if uses_batches {
        // Exercise the requested iteration budget in bounded batches.  Each
        // batch is admitted concurrently up to the configured capacity, then
        // completed and acknowledged before the next batch starts.  This
        // yields real per-request latency samples without ever exceeding the
        // runtime semaphore or accumulating terminal rows.
        for (batch_index, batch) in thread_ids.chunks(admission_capacity).enumerate() {
            let batch_accepted = join_all(batch.iter().enumerate().map(|(offset, thread_id)| {
                let facade = Arc::clone(&facade);
                let fingerprint = fingerprint.clone();
                let thread_id = thread_id.clone();
                let index = batch_index * admission_capacity + offset;
                async move {
                    let started = std::time::Instant::now();
                    let result = facade
                        .start(claw_api::CommandRequest {
                            skill_invocations: None,
                            thread_id,
                            request_id: format!("facade-concurrent-request-{index}"),
                            user_message: "hello".to_string(),
                            snapshot_fingerprint: fingerprint,
                            agent_id: None,
                            input_parts: Vec::new(),
                        })
                        .await;
                    if result.is_ok() {
                        println!(
                            "admission_sample_ms={:.3}",
                            started.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    result
                }
            }))
            .await
            .into_iter()
            .map(|result| result.expect("concurrent request should be accepted"))
            .collect::<Vec<_>>();
            let expected_batch: HashSet<String> = batch_accepted
                .iter()
                .map(|run| run.run_id.clone())
                .collect();
            tokio::time::timeout(Duration::from_secs(15), async {
                let mut completed = HashSet::new();
                while completed.len() < expected_batch.len() {
                    let event = events.recv().await.expect("runtime event should arrive");
                    if matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
                        && event
                            .run_id
                            .as_ref()
                            .is_some_and(|run_id| expected_batch.contains(run_id))
                    {
                        completed
                            .insert(event.run_id.expect("completed event should have a run id"));
                    }
                }
            })
            .await
            .expect("all concurrent runs in the batch should complete");
            for run in &batch_accepted {
                facade
                    .acknowledge(&run.run_id)
                    .await
                    .expect("batch run should acknowledge");
            }
            accepted.extend(batch_accepted);
        }
    } else {
        accepted = join_all(thread_ids.iter().enumerate().map(|(index, thread_id)| {
            let facade = Arc::clone(&facade);
            let fingerprint = fingerprint.clone();
            let thread_id = thread_id.clone();
            async move {
                facade
                    .start(claw_api::CommandRequest {
                        skill_invocations: None,
                        thread_id,
                        request_id: format!("facade-concurrent-request-{index}"),
                        user_message: "hello".to_string(),
                        snapshot_fingerprint: fingerprint,
                        agent_id: None,
                        input_parts: Vec::new(),
                    })
                    .await
            }
        }))
        .await
        .into_iter()
        .map(|result| result.expect("concurrent request should be accepted"))
        .collect::<Vec<_>>();
    }
    let expected_runs: HashSet<String> = accepted.iter().map(|run| run.run_id.clone()).collect();
    if std::env::var_os("FSQ_STRESS_METRICS").is_some() {
        let (_, _, _, rejected) = facade.run_capacity();
        println!(
            "admission_metrics peak_concurrency={} outstanding_peak={} token_batch_peak={} busy_count={} accepted={}",
            facade.peak_run_usage(),
            facade.peak_outstanding_usage(),
            facade.peak_token_batch_bytes(),
            rejected,
            accepted.len()
        );
    }

    if !uses_batches {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut completed = HashSet::new();
            while completed.len() < expected_runs.len() {
                let event = events.recv().await.expect("runtime event should arrive");
                if matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
                    && event
                        .run_id
                        .as_ref()
                        .is_some_and(|run_id| expected_runs.contains(run_id))
                {
                    completed.insert(event.run_id.expect("completed event should have a run id"));
                }
            }
        })
        .await
        .expect("all concurrent runs should complete");

        let acknowledge_results =
            join_all(accepted.iter().map(|run| facade.acknowledge(&run.run_id))).await;
        assert!(
            acknowledge_results.iter().all(Result::is_ok),
            "acknowledgement failures: {:?}",
            acknowledge_results
                .iter()
                .filter_map(|result| result.as_ref().err())
                .collect::<Vec<_>>()
        );
    }
    assert!(
        facade
            .list_run_snapshots()
            .await
            .expect("run projection should remain readable")
            .is_empty()
    );

    facade.shutdown().await.expect("facade should shut down");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn embedded_runtime_binding_enforces_agent_resource_ceilings() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-embedded-bind-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
        .await
        .expect("embedded runtime should start");
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::new(Mutex::new(Vec::new()))));

    let agent = services
        .bind_agent(Agent::new(provider, Vec::new(), AgentConfig::default()))
        .unwrap();
    let limits = AgentConfig::for_embedded();
    assert!(agent.config().embedded);
    assert!(agent.config().max_iterations <= limits.max_iterations);
    assert!(agent.config().max_tokens <= limits.max_tokens);
    assert!(agent.config().max_tool_concurrency <= limits.max_tool_concurrency);
    assert!(agent.config().max_tool_calls_per_turn <= limits.max_tool_calls_per_turn);
    assert_eq!(agent.config().max_concurrent_runs, 1);
    assert!(agent.config().request_timeout <= limits.request_timeout);
    assert!(agent.config().max_retries <= limits.max_retries);
    assert_eq!(agent.context_token_budget(), limits.max_context_tokens);

    services.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn long_term_memory_is_shared_backed_up_and_restored() {
    let root = std::env::temp_dir().join(format!("claw-runtime-memory-{}", uuid::Uuid::new_v4()));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long term #1.sqlite3");

    let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
        .await
        .expect("shared runtime should start");
    services
        .memory()
        .store(
            "remember across restart".to_string(),
            claw_api::MemoryMetadata {
                source: "runtime-test".to_string(),
                timestamp: chrono::Utc::now(),
                tags: vec!["durable".to_string()],
                importance: 0.9,
            },
        )
        .await
        .unwrap();
    assert_eq!(services.memory().count().await.unwrap(), 1);
    services.shutdown().await.unwrap();
    drop(services);

    std::fs::write(&config.memory.path, b"not a sqlite database").unwrap();
    let pending = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .expect("restored databases should expose read-only diagnostics"),
    );
    assert!(pending.reconciliation_required());
    assert!(pending.kernel().recovery_status().effects_unavailable);
    assert_eq!(pending.memory().count().await.unwrap(), 1);
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::new(Mutex::new(Vec::new()))));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config.clone(),
            provider,
            pending.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&pending));
    facade.initialize().await.unwrap();
    let rejected = facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "recovery-thread".to_string(),
            request_id: "recovery-request".to_string(),
            user_message: "do not dispatch before reconciliation".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await;
    assert!(matches!(
        rejected,
        Err(claw_runtime::RuntimeFacadeError::Claw(
            ClawError::Execution(_)
        ))
    ));
    facade.shutdown().await.unwrap();
    drop(facade);
    drop(pending);
    for directory in ["memory-backups", "backups"] {
        let marker = std::fs::read_dir(config.workspace.memory_dir.join(directory))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("recovery-required-")
            })
            .expect("each restored database must retain its reconciliation marker");
        let mut review: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
        assert_eq!(review["status"], "pending");
        review["status"] = "reconciled".into();
        review["reconciled_by"] = "test operator".into();
        review["reconciliation_note"] = "verified stored memory and external effects".into();
        std::fs::write(&marker, serde_json::to_vec(&review).unwrap()).unwrap();
    }
    let recovered = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
        .await
        .expect("manually reconciled memory snapshot should start");
    assert!(!recovered.reconciliation_required());
    assert_eq!(recovered.memory().count().await.unwrap(), 1);
    recovered.shutdown().await.unwrap();
    drop(recovered);

    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn old_backups_and_interrupted_restore_block_duplicate_effects() {
    fn latest_pair(directory: &Path) -> PathBuf {
        std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().ends_with(".pair.json"))
            .max()
            .expect("a complete paired backup must exist")
    }

    async fn open_confirmed_runtime(
        config: &Config,
        marker: &Path,
        calls: Arc<AtomicUsize>,
    ) -> (Arc<RuntimeServices>, Arc<RuntimeFacade>) {
        let services = Arc::new(
            RuntimeServices::start_with_tools(
                config,
                RuntimeProfile::PcAgent,
                vec![Arc::new(ConfirmedEffectTool {
                    marker: marker.to_path_buf(),
                })],
            )
            .await
            .unwrap(),
        );
        let provider: Arc<dyn Provider> = Arc::new(ToolThenTextProvider {
            calls,
            tool_name: "confirmed-effect".into(),
            arguments: serde_json::json!({}).to_string(),
        });
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(
            RuntimeController::new(
                config.workspace.root.join("config.toml"),
                config.clone(),
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
            )
            .unwrap(),
        );
        let facade = RuntimeFacade::new(controller, Arc::clone(&services));
        facade.initialize().await.unwrap();
        (services, facade)
    }

    for restored_graph in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let config = restart_config(root.path());
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let graph_backups = config.workspace.memory_dir.join("backups");
        let memory_backups = config.workspace.memory_dir.join("memory-backups");
        let effect_marker = root.path().join("effect.txt");
        let calls = Arc::new(AtomicUsize::new(0));
        let (services, facade) =
            open_confirmed_runtime(&config, &effect_marker, Arc::clone(&calls)).await;
        let initial_pair = latest_pair(&graph_backups);
        services
            .session_manager()
            .ensure_session("rollback-thread", "Rollback")
            .await
            .unwrap();
        let mut events = facade.subscribe();
        let accepted = facade
            .start(claw_api::CommandRequest {
                skill_invocations: None,
                thread_id: "rollback-thread".into(),
                request_id: "rollback-request".into(),
                user_message: "perform the confirmed effect".into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                    && matches!(
                        event.kind,
                        claw_api::RuntimeEventKind::ConfirmationRequired { .. }
                    )
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let graph_run_id = facade
            .get_run_snapshot(&accepted.run_id)
            .await
            .unwrap()
            .pending_action
            .unwrap()
            .run_id;
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        let waiting_pair = latest_pair(&graph_backups);
        assert_ne!(waiting_pair, initial_pair);

        let (services, facade) =
            open_confirmed_runtime(&config, &effect_marker, Arc::clone(&calls)).await;
        let mut events = facade.subscribe();
        facade.resume(&accepted.run_id, true).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                    && matches!(event.kind, claw_api::RuntimeEventKind::Completed { .. })
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(read_marker_lines(&effect_marker), ["effect"]);
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);

        let selected_pair = if restored_graph {
            waiting_pair
        } else {
            initial_pair
        };
        let pair: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&selected_pair).unwrap()).unwrap();
        let (database, backup_dir, manifest_key) = if restored_graph {
            (&graph_path, &graph_backups, "graph_manifest")
        } else {
            (&config.memory.path, &memory_backups, "memory_manifest")
        };
        let manifest_path = PathBuf::from(pair[manifest_key].as_str().unwrap());
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(manifest_path).unwrap()).unwrap();
        let snapshot = backup_dir.join(manifest["database_file"].as_str().unwrap());
        for entry in std::fs::read_dir(&graph_backups).unwrap() {
            let path = entry.unwrap().path();
            if path.to_string_lossy().ends_with(".pair.json") && path != selected_pair {
                std::fs::rename(&path, path.with_extension("disabled")).unwrap();
            }
        }
        let parent = database.parent().unwrap();
        std::fs::rename(database, parent.join("state-corrupt-interrupted.sqlite3")).unwrap();
        std::fs::copy(&snapshot, parent.join(".state-restore-interrupted.tmp")).unwrap();
        let (pending, facade) =
            open_confirmed_runtime(&config, &effect_marker, Arc::clone(&calls)).await;
        assert!(pending.reconciliation_required());
        assert!(pending.kernel().recovery_status().effects_unavailable);
        if restored_graph {
            let options = SqliteConnectOptions::new()
                .filename(&graph_path)
                .read_only(true);
            let mut connection = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            let (data,): (Vec<u8>,) =
                sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
                    .bind(&graph_run_id)
                    .fetch_one(&mut connection)
                    .await
                    .unwrap();
            connection.close().await.unwrap();
            let old: claw_runtime::GraphCheckpoint = serde_json::from_slice(&data).unwrap();
            assert_eq!(old.status, claw_runtime::RunStatus::Waiting);
            assert_eq!(old.current_node, claw_runtime::NodeId::AwaitConfirmation);
            assert!(facade.resume(&accepted.run_id, true).await.is_err());
        } else {
            assert!(
                pending
                    .session_manager()
                    .get_request("runtime", "rollback-thread", "rollback-request")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                facade
                    .start(claw_api::CommandRequest {
                        skill_invocations: None,
                        thread_id: "rollback-thread".into(),
                        request_id: "rollback-request".into(),
                        user_message: "perform the confirmed effect".into(),
                        snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                        agent_id: None,
                        input_parts: Vec::new(),
                    })
                    .await
                    .is_err()
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(read_marker_lines(&effect_marker), ["effect"]);
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(pending);
        let again = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .unwrap();
        assert!(again.reconciliation_required());
        assert!(again.kernel().recovery_status().effects_unavailable);
        assert_eq!(read_marker_lines(&effect_marker), ["effect"]);
        again.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn shutdown_is_concurrent_and_idempotent() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-shutdown-once-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    let services = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
        .await
        .expect("shared runtime should start");
    let checkpoint_backups = config.workspace.memory_dir.join("backups");
    let memory_backups = config.workspace.memory_dir.join("memory-backups");
    let manifest_names = |directory: &std::path::Path| {
        let mut names = std::fs::read_dir(directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.ends_with(".manifest.json"))
                    .then(|| entry.file_name())
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let checkpoint_before = manifest_names(&checkpoint_backups);
    let memory_before = manifest_names(&memory_backups);
    let pair_names = || {
        let mut names = std::fs::read_dir(&checkpoint_backups)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.to_string_lossy().ends_with(".pair.json"))
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let pairs_before = pair_names();

    let (first, second) = tokio::join!(services.shutdown(), services.shutdown());
    first.expect("first shutdown should succeed");
    second.expect("concurrent shutdown should share the result");
    let checkpoint_after = manifest_names(&checkpoint_backups);
    let memory_after = manifest_names(&memory_backups);
    assert_eq!(checkpoint_after.len(), checkpoint_before.len() + 1);
    assert_eq!(memory_after.len(), memory_before.len() + 1);
    let pairs_after = pair_names();
    assert_eq!(pairs_after.len(), pairs_before.len() + 1);
    let pair_path = pairs_after
        .iter()
        .find(|path| !pairs_before.contains(path))
        .expect("shutdown should publish one paired manifest");
    let pair: serde_json::Value =
        serde_json::from_slice(&std::fs::read(pair_path).unwrap()).unwrap();
    for key in ["memory_manifest", "graph_manifest"] {
        assert!(Path::new(pair[key].as_str().unwrap()).is_file());
    }

    services
        .shutdown()
        .await
        .expect("repeat shutdown is a no-op");
    assert_eq!(manifest_names(&checkpoint_backups), checkpoint_after);
    assert_eq!(manifest_names(&memory_backups), memory_after);
    assert_eq!(pair_names(), pairs_after);

    drop(services);
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn shutdown_releases_every_database_handle_before_returning() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-release-graph-db-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    let graph_database = config.workspace.memory_dir.join("graph-checkpoints.db");
    let services = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
        .await
        .expect("shared runtime should start");

    services.shutdown().await.expect("runtime should stop");
    let moved_database = graph_database.with_extension("closed.sqlite3");
    std::fs::rename(&graph_database, &moved_database)
        .expect("shutdown must release graph database handles on Windows");
    let moved_memory = config.memory.path.with_extension("closed.sqlite3");
    std::fs::rename(&config.memory.path, &moved_memory)
        .expect("shutdown must release memory database handles on Windows");

    drop(services);
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn shutdown_retries_a_failed_paired_backup_after_repair() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-shutdown-errors-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    let services = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
        .await
        .expect("shared runtime should start");
    let checkpoint_backups = config.workspace.memory_dir.join("backups");
    let memory_backups = config.workspace.memory_dir.join("memory-backups");
    std::fs::remove_dir_all(&checkpoint_backups).unwrap();
    std::fs::remove_dir_all(&memory_backups).unwrap();
    std::fs::write(&checkpoint_backups, b"block backup directory").unwrap();
    std::fs::write(&memory_backups, b"block backup directory").unwrap();

    let first_error = services.shutdown().await.unwrap_err().to_string();
    assert!(
        first_error.contains("paired backup failed"),
        "{first_error}"
    );
    assert!(checkpoint_backups.is_file());
    assert!(memory_backups.is_file());
    services
        .memory()
        .count()
        .await
        .expect("the failed backup must leave the database open");
    std::fs::remove_file(&checkpoint_backups).unwrap();
    std::fs::remove_file(&memory_backups).unwrap();
    services
        .shutdown()
        .await
        .expect("shutdown should retry after the backup destinations are repaired");

    drop(services);
    std::fs::remove_dir_all(root).ok();
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn non_hardware_startup_failure_happens_before_robot_connection() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-delayed-robot-{}",
        uuid::Uuid::new_v4()
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.memory.backend = "unsupported".to_string();
    config.robot = Some(RobotConfig {
        transport: RobotTransportConfig::Tcp {
            addr: listener.local_addr().unwrap(),
        },
        owner: "runtime-test".to_string(),
        robot_id: None,
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 10_000,
        command_timeout_ms: 1_000,
        assurance_mode: RobotAssuranceMode::Guarded,
        protocol_mode: RobotProtocolMode::Auto,
        max_acceleration_mm_s2: Some(500),
        max_deceleration_mm_s2: Some(700),
        max_jerk_mm_s3: Some(1_200),
        min_clearance_mm: Some(600),
        safety_margin_mm: Some(100),
        max_telemetry_age_ms: Some(200),
        max_device_timestamp_age_ms: Some(200),
    });

    let error = match RuntimeServices::start(&config, RuntimeProfile::PcAgent).await {
        Ok(_) => panic!("unsupported memory backend must fail startup"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains("unsupported long-term memory backend")
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept())
            .await
            .is_err(),
        "robot transport must remain untouched when software initialization fails"
    );
    assert!(
        !root.exists(),
        "invalid synchronous configuration must not create runtime state"
    );

    std::fs::remove_dir_all(root).ok();
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn invalid_robot_config_fails_before_creating_runtime_state() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-robot-rollback-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.robot = Some(RobotConfig {
        transport: RobotTransportConfig::Tcp {
            addr: "127.0.0.1:9".parse().unwrap(),
        },
        owner: String::new(),
        robot_id: None,
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 1_000,
        command_timeout_ms: 1_000,
        assurance_mode: RobotAssuranceMode::Guarded,
        protocol_mode: RobotProtocolMode::Auto,
        max_acceleration_mm_s2: Some(500),
        max_deceleration_mm_s2: Some(700),
        max_jerk_mm_s3: Some(1_200),
        min_clearance_mm: Some(600),
        safety_margin_mm: Some(100),
        max_telemetry_age_ms: Some(200),
        max_device_timestamp_age_ms: Some(200),
    });

    let error = match RuntimeServices::start(&config, RuntimeProfile::PcAgent).await {
        Ok(_) => panic!("invalid robot owner must fail startup"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("invalid robot configuration"));
    assert!(
        !root.exists(),
        "invalid robot configuration must fail before opening databases"
    );

    std::fs::remove_dir_all(root).ok();
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn robot_connection_failure_releases_all_open_database_handles() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-robot-connect-rollback-{}",
        uuid::Uuid::new_v4()
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unavailable_addr = listener.local_addr().unwrap();
    drop(listener);
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.robot = Some(RobotConfig {
        transport: RobotTransportConfig::Tcp {
            addr: unavailable_addr,
        },
        owner: "runtime-test".to_string(),
        robot_id: None,
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 1_000,
        command_timeout_ms: 1_000,
        assurance_mode: RobotAssuranceMode::Guarded,
        protocol_mode: RobotProtocolMode::Auto,
        max_acceleration_mm_s2: Some(500),
        max_deceleration_mm_s2: Some(700),
        max_jerk_mm_s3: Some(1_200),
        min_clearance_mm: Some(600),
        safety_margin_mm: Some(100),
        max_telemetry_age_ms: Some(200),
        max_device_timestamp_age_ms: Some(200),
    });

    let error = match RuntimeServices::start(&config, RuntimeProfile::PcAgent).await {
        Ok(_) => panic!("unavailable robot transport must fail startup"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("robot runtime failed"));

    let graph_database = config.workspace.memory_dir.join("graph-checkpoints.db");
    std::fs::rename(
        &graph_database,
        graph_database.with_extension("released.sqlite3"),
    )
    .expect("startup rollback must release graph database handles on Windows");
    std::fs::rename(
        &config.memory.path,
        config.memory.path.with_extension("released.sqlite3"),
    )
    .expect("startup rollback must release memory database handles on Windows");

    std::fs::remove_dir_all(root).ok();
}

const RESTART_HELPER_PHASE: &str = "FSQ_RUNTIME_RESTART_PHASE";
const RESTART_HELPER_ROOT: &str = "FSQ_RUNTIME_RESTART_ROOT";
const RESTART_THREAD_ID: &str = "facade-uncertain-restart-thread";
const RESTART_REQUEST_ID: &str = "facade-uncertain-restart-request";
const RESTART_PROVIDER_MARKER: &str = "provider-attempts.log";
const RESTART_TOOL_MARKER: &str = "tool-invocations.log";
const RESTART_TOOL_NAME: &str = "restart-uncertain-tool";
const RESTART_UNCERTAIN_ACTION: &str = "restart-uncertain-action";
const RESTART_IDENTITY_MARKER: &str = "phase1-identity.txt";
const RESTART_RECHECK_MARKER: &str = "phase2-identity.txt";

struct RestartRootGuard {
    path: PathBuf,
}

impl RestartRootGuard {
    fn create() -> Self {
        let path = std::env::temp_dir().join(format!(
            "claw-runtime-process-recovery-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&path).expect("restart test root should be writable");
        Self { path }
    }
}

impl Drop for RestartRootGuard {
    fn drop(&mut self) {
        // This is the exact directory allocated by this test. A failed child
        // process must not leave databases, WAL files, or marker files behind.
        std::fs::remove_dir_all(&self.path).ok();
    }
}

fn restart_config(root: &Path) -> Config {
    let mut config = Config::default();
    config.workspace.root = root.to_path_buf();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = 1;
    config.runtime.max_outstanding_runs = 8;
    config
}

async fn open_restart_runtime(root: &Path) -> (Arc<RuntimeServices>, Arc<RuntimeFacade>) {
    let config = restart_config(root);
    let services = Arc::new(
        RuntimeServices::start_with_tools(
            &config,
            RuntimeProfile::PcAgent,
            vec![Arc::new(EffectfulUncertainTool::new(
                &root.join(RESTART_TOOL_MARKER),
            ))],
        )
        .await
        .expect("restart helper runtime should start"),
    );
    let provider: Arc<dyn Provider> =
        Arc::new(UncertainProvider::new(&root.join(RESTART_PROVIDER_MARKER)));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade
        .initialize()
        .await
        .expect("restart helper facade should initialize");
    (services, facade)
}

fn restart_request(snapshot_fingerprint: String) -> claw_api::CommandRequest {
    claw_api::CommandRequest {
        skill_invocations: None,
        thread_id: RESTART_THREAD_ID.to_string(),
        request_id: RESTART_REQUEST_ID.to_string(),
        user_message: "reconcile the uncertain effectful action".to_string(),
        snapshot_fingerprint,
        agent_id: None,
        input_parts: Vec::new(),
    }
}

async fn wait_for_restart_snapshot(
    facade: &Arc<RuntimeFacade>,
    run_id: &str,
    expected: claw_api::RunLifecycleState,
) -> claw_api::RunSnapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = facade
                .get_run_snapshot(run_id)
                .await
                .expect("restart snapshot should remain readable");
            if snapshot.state == expected {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("restart snapshot should reach the expected state")
}

async fn wait_for_restart_snapshot_and_record(
    facade: &Arc<RuntimeFacade>,
    services: &Arc<RuntimeServices>,
    run_id: &str,
    expected: claw_api::RunLifecycleState,
) -> (claw_api::RunSnapshot, claw_runtime::RequestRecord) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = facade
                .get_run_snapshot(run_id)
                .await
                .expect("restart snapshot should remain readable");
            let record = services
                .session_manager()
                .get_request_by_run("runtime", run_id)
                .await
                .expect("restart durable request should remain readable")
                .expect("restart durable request should exist");
            if snapshot.state == expected
                && record.lifecycle_state == expected
                && snapshot.sequence == record.last_sequence
            {
                return (snapshot, record);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("restart snapshot and durable record should converge")
}

async fn wait_for_restart_record(
    services: &Arc<RuntimeServices>,
    run_id: &str,
    expected: claw_api::RunLifecycleState,
) -> claw_runtime::RequestRecord {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let record = services
                .session_manager()
                .get_request_by_run("runtime", run_id)
                .await
                .expect("restart durable request should remain readable");
            if let Some(record) = record
                && record.lifecycle_state == expected
            {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("restart durable request should reach the expected state")
}

fn provider_attempt_count(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("chat_attempt:"))
        .count()
}

fn assert_single_tool_invocation(root: &Path) {
    assert_eq!(
        read_marker_lines(&root.join(RESTART_TOOL_MARKER)),
        vec!["tool_attempt:0".to_string()],
        "the effectful tool must cross the physical side-effect boundary exactly once"
    );
}

async fn restart_phase_seed(root: &Path) {
    let (services, facade) = open_restart_runtime(root).await;
    services
        .session_manager()
        .ensure_session(RESTART_THREAD_ID, "Uncertain process restart")
        .await
        .expect("restart test session should exist");

    let accepted = facade
        .start(restart_request(
            facade.current_snapshot().fingerprint.clone(),
        ))
        .await
        .expect("restart test request should be accepted");
    wait_for_restart_snapshot(
        &facade,
        &accepted.run_id,
        claw_api::RunLifecycleState::RecoveryRequired,
    )
    .await;
    let (snapshot, record) = wait_for_restart_snapshot_and_record(
        &facade,
        &services,
        &accepted.run_id,
        claw_api::RunLifecycleState::RecoveryRequired,
    )
    .await;
    assert!(snapshot.recovery_required);
    let pending_action = snapshot
        .pending_action
        .as_ref()
        .expect("uncertain run should retain its graph action identity");
    assert_eq!(pending_action.tool_name, RESTART_TOOL_NAME);
    assert_eq!(record.snapshot_fingerprint, snapshot.snapshot_fingerprint);
    assert_eq!(
        provider_attempt_count(&root.join(RESTART_PROVIDER_MARKER)),
        1
    );
    assert_single_tool_invocation(root);

    write_bounded_marker(
        &root.join(RESTART_IDENTITY_MARKER),
        &format!(
            "{}\n{}\n{}\n{}",
            accepted.run_id,
            snapshot.snapshot_fingerprint,
            pending_action.action_id,
            snapshot.sequence
        ),
    );
    facade
        .shutdown()
        .await
        .expect("seed process should shut down after durable recovery state");
    drop(facade);
    drop(services);
}

async fn restart_phase_reconcile(root: &Path) {
    let phase1 = read_marker_lines(&root.join(RESTART_IDENTITY_MARKER));
    assert_eq!(phase1.len(), 4, "phase one marker must stay compact");
    let run_id = phase1[0].clone();
    let fingerprint = phase1[1].clone();
    let action_id = phase1[2].clone();
    let phase1_sequence = phase1[3]
        .parse::<u64>()
        .expect("phase one sequence should be numeric");

    let (services, facade) = open_restart_runtime(root).await;
    let snapshot = facade
        .get_run_snapshot(&run_id)
        .await
        .expect("recovery snapshot should survive process restart");
    assert_eq!(
        snapshot.state,
        claw_api::RunLifecycleState::RecoveryRequired
    );
    assert!(snapshot.recovery_required);
    assert_eq!(snapshot.snapshot_fingerprint, fingerprint);
    assert_eq!(snapshot.sequence, phase1_sequence);
    let pending = snapshot
        .pending_action
        .as_ref()
        .expect("recovery action should be projected");
    assert_eq!(
        pending.action_id, action_id,
        "RecoveryRequired keeps the bare provider tool call id"
    );
    // K-1 invariant: `pending_action.run_id` is already the graph run id, so no
    // consumer may reconstruct `agent:{trace}:tool:{action_id}` by hand.
    let graph_run_id = pending.run_id.clone();
    assert_eq!(
        graph_run_id,
        format!("{run_id}:tool:{action_id}"),
        "pending_action.run_id must be the durable graph run id"
    );

    // The facade projection exposes the provider action id, while GraphRunner
    // persists the full tool-run key. Keep both identities explicit here.
    let resume_error = facade.resume(&run_id, true).await;
    assert!(
        resume_error.is_err(),
        "operator resume must be rejected for RecoveryRequired"
    );

    let diagnostics = facade.run_diagnostics(&run_id, None).await.unwrap();
    let action = diagnostics
        .actions
        .iter()
        .find(|action| action.run_id == graph_run_id)
        .unwrap();
    assert_eq!(action.action_id, action_id);
    assert_eq!(action.tool_name, RESTART_TOOL_NAME);
    assert_eq!(
        action.action_phase,
        Some(claw_runtime::ToolActionPhase::Uncertain)
    );
    assert_eq!(
        provider_attempt_count(&root.join(RESTART_PROVIDER_MARKER)),
        1,
        "replaying an uncertain action must not call the provider"
    );
    assert_single_tool_invocation(root);

    let cancellation = facade
        .cancel(&run_id, "operator requests cancellation")
        .await;
    assert!(matches!(
        cancellation,
        Err(claw_runtime::RuntimeFacadeError::Claw(ClawError::RecoveryRequired {
            trace_id: ref original_trace,
            run_id: ref original_run,
            action_id: ref original_action,
            tool_name: ref original_tool,
        })) if original_trace == &snapshot.trace_id
            && original_run == &graph_run_id
            && original_action == &action_id
            && original_tool == RESTART_TOOL_NAME
    ));
    let record = wait_for_restart_record(
        &services,
        &run_id,
        claw_api::RunLifecycleState::RecoveryRequired,
    )
    .await;
    assert!(record.last_sequence >= phase1_sequence);
    assert!(!record.ack_required);
    assert_eq!(
        record.recovery_action.as_ref().unwrap().run_id,
        graph_run_id
    );
    assert_single_tool_invocation(root);
    write_bounded_marker(
        &root.join(RESTART_RECHECK_MARKER),
        &format!(
            "{}\n{}\n{}\n{}",
            record.run_id, record.snapshot_fingerprint, graph_run_id, record.last_sequence
        ),
    );

    facade
        .shutdown()
        .await
        .expect("reconcile process should shut down cleanly");
    drop(facade);
    drop(services);
}

async fn restart_phase_verify(root: &Path) {
    let phase1 = read_marker_lines(&root.join(RESTART_IDENTITY_MARKER));
    let phase2 = read_marker_lines(&root.join(RESTART_RECHECK_MARKER));
    assert_eq!(phase1.len(), 4, "phase one marker must stay compact");
    assert_eq!(phase2.len(), 4, "phase two marker must stay compact");
    let run_id = phase1[0].clone();
    let graph_run_id = phase2[2].clone();
    let (services, facade) = open_restart_runtime(root).await;
    let snapshot = facade
        .get_run_snapshot(&run_id)
        .await
        .expect("unresolved request should survive another process restart");
    assert_eq!(
        snapshot.state,
        claw_api::RunLifecycleState::RecoveryRequired
    );
    assert_eq!(snapshot.run_id, phase2[0]);
    assert!(snapshot.sequence >= phase2[3].parse().expect("phase two sequence"));
    let pending = snapshot.pending_action.as_ref().unwrap();
    assert_eq!(pending.run_id, graph_run_id);
    assert_eq!(pending.action_id, phase1[2]);

    let replay = facade
        .start(restart_request(
            facade.current_snapshot().fingerprint.clone(),
        ))
        .await
        .expect("unresolved request should remain replayable");
    assert!(replay.replay);
    assert_eq!(replay.run_id, run_id);
    assert_eq!(
        provider_attempt_count(&root.join(RESTART_PROVIDER_MARKER)),
        1,
        "unresolved replay must not call the provider"
    );
    assert_single_tool_invocation(root);
    assert!(facade.resume(&run_id, true).await.is_err());
    let diagnostics = facade.run_diagnostics(&run_id, None).await.unwrap();
    let action = diagnostics
        .actions
        .iter()
        .find(|action| action.run_id == graph_run_id)
        .unwrap();
    assert_eq!(action.action_id, phase1[2]);
    assert_eq!(action.tool_name, RESTART_TOOL_NAME);
    assert_eq!(
        action.action_phase,
        Some(claw_runtime::ToolActionPhase::Uncertain)
    );

    facade
        .shutdown()
        .await
        .expect("recovery verification process should shut down cleanly");
    drop(facade);
    drop(services);
}

async fn restart_helper_entry() {
    let phase = std::env::var(RESTART_HELPER_PHASE).expect("restart helper phase should be set");
    let root = PathBuf::from(
        std::env::var_os(RESTART_HELPER_ROOT).expect("restart helper root should be set"),
    );
    match phase.as_str() {
        "seed" => restart_phase_seed(&root).await,
        "reconcile" => restart_phase_reconcile(&root).await,
        "verify" => restart_phase_verify(&root).await,
        other => panic!("unknown restart helper phase '{other}'"),
    }
}

#[tokio::test]
#[ignore = "launched by facade_reconstructs_uncertain_run_across_process_boundary"]
async fn facade_uncertain_restart_process_helper() {
    restart_helper_entry().await;
}

fn run_restart_helper(root: &Path, phase: &str) {
    let stdout = root.join(format!("restart-{phase}.stdout.log"));
    let stderr = root.join(format!("restart-{phase}.stderr.log"));
    let mut child = Command::new(
        std::env::current_exe().expect("runtime-services test executable should be available"),
    )
    .args([
        "--exact",
        "facade_uncertain_restart_process_helper",
        "--ignored",
    ])
    .env(RESTART_HELPER_PHASE, phase)
    .env(RESTART_HELPER_ROOT, root)
    .stdout(std::fs::File::create(&stdout).expect("restart stdout capture"))
    .stderr(std::fs::File::create(&stderr).expect("restart stderr capture"))
    .spawn()
    .expect("restart helper process should spawn");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child
            .try_wait()
            .expect("restart helper status should be readable")
        {
            assert!(
                status.success(),
                "restart helper phase '{phase}' failed with status {status}\nstdout: {}\nstderr: {}",
                std::fs::read_to_string(&stdout).unwrap_or_default(),
                std::fs::read_to_string(&stderr).unwrap_or_default(),
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "restart helper phase '{phase}' exceeded its bounded deadline\nstdout: {}\nstderr: {}",
                std::fs::read_to_string(&stdout).unwrap_or_default(),
                std::fs::read_to_string(&stderr).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn facade_reconstructs_uncertain_run_across_process_boundary() {
    let root = RestartRootGuard::create();
    let provider_marker = root.path.join(RESTART_PROVIDER_MARKER);

    run_restart_helper(&root.path, "seed");
    assert_eq!(provider_attempt_count(&provider_marker), 1);
    run_restart_helper(&root.path, "reconcile");
    assert_eq!(provider_attempt_count(&provider_marker), 1);
    run_restart_helper(&root.path, "verify");
    assert_eq!(provider_attempt_count(&provider_marker), 1);
    assert_single_tool_invocation(&root.path);
    assert_eq!(
        read_marker_lines(&root.path.join(RESTART_IDENTITY_MARKER)).len(),
        4
    );
    assert_eq!(
        read_marker_lines(&root.path.join(RESTART_RECHECK_MARKER)).len(),
        4
    );
}

const ADMISSION_HELPER_ROOT: &str = "FSQ_RUNTIME_ADMISSION_ROOT";
const ADMISSION_HELPER_MODE: &str = "FSQ_RUNTIME_ADMISSION_MODE";
const ADMISSION_HELPER_SLOT: &str = "FSQ_RUNTIME_ADMISSION_SLOT";
const ADMISSION_HELPER_TEST: &str = "runtime_outstanding_claim_process_helper";
const ADMISSION_THREAD_ID: &str = "admission-concurrency-thread";
const ADMISSION_SNAPSHOT_FINGERPRINT: &str = "sha256:admission-concurrency";
const ADMISSION_PROCESS_COUNT: usize = 8;
const ADMISSION_LIMIT: usize = 1;

struct AdmissionRootGuard {
    path: PathBuf,
}

impl AdmissionRootGuard {
    fn create() -> Self {
        let path =
            std::env::temp_dir().join(format!("claw-runtime-admission-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("admission test root should be writable");
        Self { path }
    }
}

impl Drop for AdmissionRootGuard {
    fn drop(&mut self) {
        // This is the exact directory allocated by this test.  Do not use a
        // broad temporary-directory cleanup that could remove another test's
        // database or marker files.
        std::fs::remove_dir_all(&self.path).ok();
    }
}

fn admission_marker(root: &Path, kind: &str, slot: usize) -> PathBuf {
    root.join(format!("{kind}-{slot}.marker"))
}

async fn wait_for_admission_markers(root: &Path, kind: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if (0..count).all(|slot| admission_marker(root, kind, slot).is_file()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("admission helper processes should reach the barrier");
}

async fn admission_helper_entry() {
    let root = PathBuf::from(
        std::env::var_os(ADMISSION_HELPER_ROOT)
            .expect("admission helper root should be configured"),
    );
    let mode =
        std::env::var(ADMISSION_HELPER_MODE).expect("admission helper mode should be configured");
    assert!(
        matches!(mode.as_str(), "same" | "different"),
        "unsupported admission helper mode: {mode}"
    );
    let slot = std::env::var(ADMISSION_HELPER_SLOT)
        .expect("admission helper slot should be configured")
        .parse::<usize>()
        .expect("admission helper slot should be numeric");
    let database = root.join("runtime.sqlite3");
    let manager = SessionManager::open(&database)
        .await
        .expect("admission helper database should open");

    write_bounded_marker(&admission_marker(&root, "ready", slot), "ready");
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if root.join("go.marker").is_file() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("admission helper should receive the start signal");

    // Let the parent hold SQLite's writer lock after every child has crossed
    // the barrier.  With the old SELECT-then-INSERT implementation this makes
    // all children observe the same count before any INSERT can proceed.  The
    // fixed BEGIN IMMEDIATE implementation instead serializes the complete
    // replay/count/claim unit.
    write_bounded_marker(&admission_marker(&root, "claiming", slot), "claiming");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (request_id, trace_id, run_id) = if mode == "same" {
        (
            "shared-admission-request".to_string(),
            "shared-admission-trace".to_string(),
            "shared-admission-run".to_string(),
        )
    } else {
        (
            format!("admission-request-{slot}"),
            format!("admission-trace-{slot}"),
            format!("admission-run-{slot}"),
        )
    };
    let result = manager
        .begin_request_with_agent_and_profile_and_input_bounded(
            RequestIdentity {
                namespace: "runtime",
                thread_id: ADMISSION_THREAD_ID,
                request_id: &request_id,
                trace_id: &trace_id,
                snapshot_fingerprint: ADMISSION_SNAPSHOT_FINGERPRINT,
            },
            "admission probe",
            "default-agent",
            &run_id,
            &AgentToolProfile::all(),
            &[],
            Some(ADMISSION_LIMIT),
        )
        .await;
    let outcome = match result {
        Ok(RequestStart::Created(record)) => format!("created:{}", record.run_id),
        Ok(RequestStart::Existing(record)) => format!("existing:{}", record.run_id),
        Err(ClawError::Busy { active, limit, .. }) => {
            format!("busy:{active}:{limit}")
        }
        Err(error) => format!("error:{error:?}"),
    };
    write_bounded_marker(&admission_marker(&root, "result", slot), &outcome);
    manager.close().await;
}

#[tokio::test]
#[ignore = "launched by outstanding_limit_is_atomic_across_processes"]
async fn runtime_outstanding_claim_process_helper() {
    admission_helper_entry().await;
}

async fn run_admission_round(root: &Path, mode: &str) -> Vec<String> {
    std::fs::create_dir_all(root).expect("admission round root should be writable");
    let database = root.join("runtime.sqlite3");
    let manager = SessionManager::open(&database)
        .await
        .expect("admission round database should open");
    manager.close().await;

    let current_exe = std::env::current_exe().expect("runtime test executable should exist");
    let mut children = Vec::with_capacity(ADMISSION_PROCESS_COUNT);
    for slot in 0..ADMISSION_PROCESS_COUNT {
        children.push(
            Command::new(&current_exe)
                .args(["--exact", ADMISSION_HELPER_TEST, "--ignored"])
                .env(ADMISSION_HELPER_ROOT, root)
                .env(ADMISSION_HELPER_MODE, mode)
                .env(ADMISSION_HELPER_SLOT, slot.to_string())
                .stdout(
                    std::fs::File::create(root.join(format!("admission-{mode}-{slot}.stdout.log")))
                        .expect("admission stdout capture"),
                )
                .stderr(
                    std::fs::File::create(root.join(format!("admission-{mode}-{slot}.stderr.log")))
                        .expect("admission stderr capture"),
                )
                .spawn()
                .expect("admission helper process should spawn"),
        );
    }

    wait_for_admission_markers(root, "ready", ADMISSION_PROCESS_COUNT).await;

    // Reserve the writer lock only after all helpers have finished opening the
    // schema.  This forces the legacy implementation to perform its count
    // reads before any child can commit an INSERT.
    let mut lock_connection = SqliteConnectOptions::new()
        .filename(&database)
        .create_if_missing(true)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await
        .expect("admission writer lock connection should open");
    let writer_lock = lock_connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("admission writer lock should begin");
    write_bounded_marker(&root.join("go.marker"), "go");
    wait_for_admission_markers(root, "claiming", ADMISSION_PROCESS_COUNT).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    writer_lock
        .rollback()
        .await
        .expect("admission writer lock should release");
    drop(lock_connection);

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut finished = vec![false; children.len()];
    let mut child_failure = None;
    loop {
        let mut all_finished = true;
        for (index, child) in children.iter_mut().enumerate() {
            if finished[index] {
                continue;
            }
            match child
                .try_wait()
                .expect("admission helper status should be readable")
            {
                Some(status) => {
                    finished[index] = true;
                    if !status.success() && child_failure.is_none() {
                        child_failure = Some(format!(
                            "admission helper slot {index} exited with status {status}\nstdout: {}\nstderr: {}",
                            std::fs::read_to_string(
                                root.join(format!("admission-{mode}-{index}.stdout.log"))
                            )
                            .unwrap_or_default(),
                            std::fs::read_to_string(
                                root.join(format!("admission-{mode}-{index}.stderr.log"))
                            )
                            .unwrap_or_default(),
                        ));
                    }
                }
                None => all_finished = false,
            }
        }
        if all_finished {
            break;
        }
        if Instant::now() >= deadline {
            for (index, child) in children.iter_mut().enumerate() {
                if !finished[index] {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            panic!("admission helper processes exceeded their bounded deadline");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if let Some(error) = child_failure {
        panic!("{error}");
    }

    let manager = SessionManager::open(&database)
        .await
        .expect("admission result database should reopen");
    let outstanding = manager
        .count_outstanding_requests("runtime")
        .await
        .expect("admission outstanding count should be readable");
    assert_eq!(
        outstanding, 1,
        "one request must be the only non-terminal durable row"
    );
    let active = manager
        .list_active_requests("runtime")
        .await
        .expect("admission active requests should be readable");
    assert_eq!(active.len(), 1, "Busy claims must not create ledger rows");
    manager.close().await;

    (0..ADMISSION_PROCESS_COUNT)
        .map(|slot| {
            std::fs::read_to_string(admission_marker(root, "result", slot))
                .expect("admission helper result should exist")
                .trim()
                .to_string()
        })
        .collect()
}

#[tokio::test]
async fn outstanding_limit_is_atomic_across_processes() {
    let root = AdmissionRootGuard::create();
    let same_results = run_admission_round(&root.path.join("same"), "same").await;
    assert_eq!(
        same_results
            .iter()
            .filter(|result| result.starts_with("created:"))
            .count(),
        1,
        "same request must have exactly one creator"
    );
    assert_eq!(
        same_results
            .iter()
            .filter(|result| result.starts_with("existing:"))
            .count(),
        ADMISSION_PROCESS_COUNT - 1,
        "same request retries must replay the original claim"
    );
    assert!(
        same_results
            .iter()
            .all(|result| result.ends_with(":shared-admission-run")),
        "same request replay must preserve the original run id: {same_results:?}"
    );

    let different_results = run_admission_round(&root.path.join("different"), "different").await;
    assert_eq!(
        different_results
            .iter()
            .filter(|result| result.starts_with("created:admission-run-"))
            .count(),
        1,
        "outstanding capacity must admit only one distinct request"
    );
    assert_eq!(
        different_results
            .iter()
            .filter(|result| result.starts_with("busy:1:1"))
            .count(),
        ADMISSION_PROCESS_COUNT - 1,
        "capacity rejection must report the saturated durable count"
    );
    assert!(
        different_results
            .iter()
            .all(|result| !result.starts_with("error:")),
        "cross-process admission must not produce setup errors: {different_results:?}"
    );
}

#[tokio::test]
async fn restart_required_limits_take_effect_after_runtime_reassembly() {
    async fn open_runtime(
        config_path: &Path,
        config: Config,
    ) -> (
        Arc<RuntimeServices>,
        Arc<RuntimeController>,
        Arc<RuntimeFacade>,
    ) {
        let services = Arc::new(
            RuntimeServices::start(&config, RuntimeProfile::PcAgent)
                .await
                .expect("runtime services should start"),
        );
        let provider: Arc<dyn Provider> = Arc::new(TextOnlyProvider);
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(
            RuntimeController::new(
                config_path,
                config,
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
            )
            .expect("runtime controller should start"),
        );
        let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
        facade
            .initialize()
            .await
            .expect("runtime facade should initialize");
        (services, controller, facade)
    }

    let root = tempfile::tempdir().expect("runtime test directory should be created");
    let config_path = root.path().join("config.toml");
    let mut config = restart_config(root.path());
    config.agent.stream = true;
    config.agent.max_concurrent_runs = 1;
    config.runtime.max_outstanding_runs = 4;
    config.runtime.resources.active_tasks = 8;
    config
        .save(&config_path)
        .expect("complete initial config should be persisted");

    let (services, controller, facade) = open_runtime(&config_path, config).await;
    let restart_result = facade
        .update_config(claw_config::ConfigPatch {
            runtime: Some(claw_config::RuntimeConfigPatch {
                max_outstanding_runs: Some(9),
                ..Default::default()
            }),
            agent: Some(claw_config::AgentConfigPatch {
                max_concurrent_runs: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("restart-required limits should persist");
    assert!(restart_result.restart_required);
    assert!(!restart_result.active_for_new_requests);

    let current = facade.current_snapshot();
    assert_eq!(current.config.agent.max_concurrent_runs, 1);
    assert_eq!(current.config.runtime.max_outstanding_runs, 4);
    let admission = services.kernel.admission_budget().snapshot();
    assert_eq!(admission.active + admission.available_active, 1);
    assert_eq!(facade.outstanding_capacity(), 4);

    let hot_result = facade
        .update_config(claw_config::ConfigPatch {
            agent: Some(claw_config::AgentConfigPatch {
                stream: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("hot config should persist");
    assert!(!hot_result.restart_required);
    assert!(hot_result.active_for_new_requests);

    let current = facade.current_snapshot();
    assert!(!current.config.agent.stream);
    assert_eq!(current.config.agent.max_concurrent_runs, 1);
    assert_eq!(current.config.runtime.max_outstanding_runs, 4);
    let admission = services.kernel.admission_budget().snapshot();
    assert_eq!(admission.active + admission.available_active, 1);
    assert_eq!(facade.outstanding_capacity(), 4);

    let persisted = Config::load(&config_path).expect("merged config should load");
    assert!(!persisted.agent.stream);
    assert_eq!(persisted.agent.max_concurrent_runs, 2);
    assert_eq!(persisted.runtime.max_outstanding_runs, 9);

    facade
        .shutdown()
        .await
        .expect("initial runtime should shut down cleanly");
    drop(facade);
    drop(controller);
    drop(services);

    let restarted_config = Config::load(&config_path).expect("persisted config should reload");
    let (services, _controller, facade) = open_runtime(&config_path, restarted_config).await;
    assert!(!facade.current_snapshot().config.agent.stream);
    assert_eq!(
        facade.current_snapshot().config.agent.max_concurrent_runs,
        2
    );
    assert_eq!(
        facade
            .current_snapshot()
            .config
            .runtime
            .max_outstanding_runs,
        9
    );
    let admission = services.kernel.admission_budget().snapshot();
    assert_eq!(admission.active + admission.available_active, 2);
    assert_eq!(facade.outstanding_capacity(), 9);
    facade
        .shutdown()
        .await
        .expect("reassembled runtime should shut down cleanly");
}

#[cfg(feature = "robot")]
fn guarded_robot_config(addr: std::net::SocketAddr) -> RobotConfig {
    RobotConfig {
        transport: RobotTransportConfig::Tcp { addr },
        owner: "runtime-test".to_string(),
        robot_id: Some("host-robot-1".to_string()),
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 1_000,
        command_timeout_ms: 1_000,
        assurance_mode: RobotAssuranceMode::Guarded,
        protocol_mode: RobotProtocolMode::Auto,
        max_acceleration_mm_s2: Some(500),
        max_deceleration_mm_s2: Some(700),
        max_jerk_mm_s3: Some(1_200),
        min_clearance_mm: Some(600),
        safety_margin_mm: Some(100),
        max_telemetry_age_ms: Some(200),
        max_device_timestamp_age_ms: Some(200),
    }
}

/// Test-only V2 fake robot: answers the capability handshake with the full
/// Guarded capability set, then ACKs protective-stop envelopes with SafeState.
/// The command log is shared so tests can observe the stop without coupling to
/// the device-disconnect lifecycle. Mirrors the bridge-level double; no
/// production API or dependency change.
#[cfg(feature = "robot")]
async fn spawn_guarded_fake_robot() -> (
    std::net::SocketAddr,
    Arc<Mutex<Vec<RobotCommand>>>,
    tokio::task::JoinHandle<Vec<RobotCommand>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let commands_task = Arc::clone(&commands);
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut req_len = [0_u8; 4];
        stream.read_exact(&mut req_len).await.unwrap();
        let mut req = vec![0_u8; u32::from_be_bytes(req_len) as usize];
        stream.read_exact(&mut req).await.unwrap();
        let caps = RobotDeviceCapabilities {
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
        };
        let cap_bytes = serde_json::to_vec(&caps).unwrap();
        stream
            .write_all(&(cap_bytes.len() as u32).to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&cap_bytes).await.unwrap();

        let mut collected = Vec::new();
        loop {
            let mut len = [0_u8; 4];
            if stream.read_exact(&mut len).await.is_err() {
                break;
            }
            let mut payload = vec![0_u8; u32::from_be_bytes(len) as usize];
            stream.read_exact(&mut payload).await.unwrap();
            let envelope: RobotCommandEnvelope = match serde_json::from_slice(&payload) {
                Ok(envelope) => envelope,
                Err(_) => continue,
            };
            let stage = match &envelope.payload {
                RobotCommand::Motion { .. } => RobotAckStage::Applied,
                _ => RobotAckStage::SafeState,
            };
            let ack = RobotAck {
                protocol_version: 2,
                command_id: envelope.command_id,
                device_session_id: envelope.device_session_id,
                sequence: envelope.sequence,
                stage,
                error_code: None,
            };
            let ack_bytes = serde_json::to_vec(&ack).unwrap();
            stream
                .write_all(&(ack_bytes.len() as u32).to_be_bytes())
                .await
                .unwrap();
            stream.write_all(&ack_bytes).await.unwrap();
            collected.push(envelope.payload.clone());
            commands_task.lock().unwrap().push(envelope.payload);
        }
        collected
    });
    (addr, commands, handle)
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn services_robot_tool_is_registered_with_host_identity() {
    let root = std::env::temp_dir().join(format!("claw-svc-robot-{}", uuid::Uuid::new_v4()));
    let (addr, _commands, server) = spawn_guarded_fake_robot().await;
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.robot = Some(guarded_robot_config(addr));

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let tools = services.agent_tools();
    assert_eq!(tools[0].name(), "robot_control");
    assert_eq!(tools[0].physical_resource(), Some("host-robot-1"));

    drop(services);
    drop(server);
    std::fs::remove_dir_all(root).ok();
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn services_guard_robot_stop_rejects_empty_trusted_context() {
    let root = std::env::temp_dir().join(format!("claw-svc-id-{}", uuid::Uuid::new_v4()));
    let (addr, _commands, server) = spawn_guarded_fake_robot().await;
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.robot = Some(guarded_robot_config(addr));

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );

    // A Guarded/V2 protective stop cannot proceed without a trusted runtime snapshot
    // fingerprint; the empty context must fail closed before any stop command is
    // dispatched.
    let result = services.shutdown_with_snapshot("").await;
    assert!(
        result.is_err(),
        "guarded/V2 stop must fail closed without a trusted snapshot fingerprint"
    );

    drop(services);
    drop(server);
    std::fs::remove_dir_all(root).ok();
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn services_guard_robot_disconnect_sends_protective_stop_conservatively() {
    let root = std::env::temp_dir().join(format!("claw-svc-stop-{}", uuid::Uuid::new_v4()));
    let (addr, commands, server) = spawn_guarded_fake_robot().await;
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.robot = Some(guarded_robot_config(addr));

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let advertised = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::clone(&advertised)));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");
    let fingerprint = facade.current_snapshot().fingerprint.clone();

    // Disconnect: the protective stop is dispatched through the durable graph path. The
    // remote backend's completion is not host-verified, so the kernel records the action
    // Uncertain and the dispatcher maps it to a recovery-required shutdown. The chain must
    // not auto-resend; the audit record must carry the safety action identity.
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        services.shutdown_with_snapshot(&fingerprint),
    )
    .await
    .expect("protective stop dispatch must not hang");
    let err = result.expect_err(
        "conservative stop must surface a recovery-required shutdown, not a proven success",
    );
    let message = err.to_string();
    assert!(
        message.contains("protective stop requires recovery"),
        "unexpected shutdown error: {message}"
    );

    let stop_count = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let count = commands
                .lock()
                .unwrap()
                .iter()
                .filter(|command| matches!(command, RobotCommand::Stop))
                .count();
            if count > 0 {
                return count;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("protective stop Stop frame must reach the fake robot");

    // A subsequent watcher tick must not resend an Uncertain, non-idempotent stop.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let resend_count = commands
        .lock()
        .unwrap()
        .iter()
        .filter(|command| matches!(command, RobotCommand::Stop))
        .count();
    assert_eq!(
        stop_count, 1,
        "protective stop must be sent exactly once; no automatic resend: {commands:?}"
    );
    assert_eq!(
        resend_count, 1,
        "protective stop must not be resent after the Uncertain outcome: {commands:?}"
    );

    let audit = std::fs::read_to_string(root.join("logs").join("audit.jsonl")).unwrap();
    assert!(
        audit.contains("\"tool\":\"robot_control\"") && audit.contains("\"action\":\"execute\""),
        "audit record must carry the protective-stop robot_control action: {audit}"
    );
    // The four-field GraphOwner identity (namespace/thread/request/trace) is persisted in
    // the durable checkpoint owner store; the tool AuditEntry schema intentionally carries
    // only the tool/action/input hash, not the dispatcher identity.

    drop(services);
    drop(facade);
    drop(server);
    std::fs::remove_dir_all(root).ok();
}

#[cfg(feature = "robot")]
#[tokio::test]
async fn services_guard_robot_stale_telemetry_triggers_protective_stop_conservatively() {
    let root = std::env::temp_dir().join(format!("claw-svc-stale-{}", uuid::Uuid::new_v4()));
    let (addr, commands, server) = spawn_guarded_fake_robot().await;
    let mut config = Config::default();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.memory.path = root.join("long-term.sqlite3");
    config.robot = Some(guarded_robot_config(addr));

    let services = Arc::new(
        RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .expect("shared runtime should start"),
    );
    let advertised = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn Provider> = Arc::new(RecordingProvider(Arc::clone(&advertised)));
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");

    // The fake robot never streams fresh telemetry. The watchdog heartbeat (interval =
    // telemetry_timeout / 2) must detect the stale link and dispatch the protective stop
    // through the durable graph path; it must not trigger a second send after the Uncertain
    // outcome.
    let stop_count = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let count = commands
                .lock()
                .unwrap()
                .iter()
                .filter(|command| matches!(command, RobotCommand::Stop))
                .count();
            if count > 0 {
                return count;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("watchdog must detect stale telemetry and send the protective stop");

    tokio::time::sleep(Duration::from_millis(300)).await;
    let resend_count = commands
        .lock()
        .unwrap()
        .iter()
        .filter(|command| matches!(command, RobotCommand::Stop))
        .count();
    assert_eq!(
        stop_count, 1,
        "protective stop must be sent once on stale telemetry: {commands:?}"
    );
    assert_eq!(
        resend_count, 1,
        "protective stop must not be resent after the Uncertain outcome: {commands:?}"
    );

    let diagnostics = services
        .robot_diagnostics()
        .await
        .expect("robot diagnostics projection should be available");
    assert!(
        !diagnostics.telemetry_fresh,
        "stale telemetry must remain unhealthy: {diagnostics:?}"
    );

    drop(services);
    drop(facade);
    drop(server);
    std::fs::remove_dir_all(root).ok();
}
