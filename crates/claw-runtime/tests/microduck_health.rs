#![cfg(all(feature = "robot", unix))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, FunctionCall, Provider, Response, Role,
    RuntimeEventKind, StreamChunk, ToolCall,
};
use claw_config::Config;
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

struct InspectProvider {
    calls: AtomicUsize,
    observed: Mutex<Option<String>>,
}

#[async_trait]
impl Provider for InspectProvider {
    fn name(&self) -> &'static str {
        "microduck-test"
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            assert!(
                request
                    .tools
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|tool| tool.function.name == "microduck_health")
            );
            return Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "health-1".into(),
                    function: FunctionCall {
                        name: "microduck_health".into(),
                        arguments: "{}".into(),
                    },
                }]),
                finish_reason: Some("tool_calls".into()),
                usage: None,
            });
        }
        let observation = request
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .ok_or_else(|| ClawError::Provider("health tool result missing".into()))?
            .content
            .clone();
        *self.observed.lock().unwrap() = Some(observation.clone());
        Ok(Response {
            content: Some(observation),
            tool_calls: None,
            finish_reason: Some("stop".into()),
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
        Err(ClawError::Provider("streaming is not used".into()))
    }
    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }
    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["microduck-test".into()])
    }
}

#[tokio::test]
async fn microduck_health_runs_through_facade_and_reports_daemon_verdict() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("robotd.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"jsonrpc":"2.0","id":1,"method":"robot.health"})
        );
        stream.get_mut().write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"healthy\":false,\"degraded\":true,\"reason\":\"power off\"}}\n").await.unwrap();
    });
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let missing = RuntimeServices::start_with_microduck(
        &config,
        RuntimeProfile::EmbeddedAgent,
        root.path().join("missing.sock"),
    )
    .await;
    assert!(
        matches!(missing, Err(claw_runtime::RuntimeServiceError::State(message)) if message.contains("cannot resolve Microduck socket"))
    );
    let mut robot_config = config.clone();
    robot_config.robot = Some(claw_config::RobotConfig {
        transport: claw_config::RobotTransportConfig::Tcp {
            addr: "127.0.0.1:9".parse().unwrap(),
        },
        owner: "test".into(),
        robot_id: None,
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 10_000,
        command_timeout_ms: 1_000,
        assurance_mode: claw_api::RobotAssuranceMode::Legacy,
        protocol_mode: claw_api::RobotProtocolMode::Auto,
        max_acceleration_mm_s2: None,
        max_deceleration_mm_s2: None,
        max_jerk_mm_s3: None,
        min_clearance_mm: None,
        safety_margin_mm: None,
        max_telemetry_age_ms: None,
        max_device_timestamp_age_ms: None,
    });
    let conflict = RuntimeServices::start_with_microduck(
        &robot_config,
        RuntimeProfile::EmbeddedAgent,
        socket.clone(),
    )
    .await;
    assert!(
        matches!(conflict, Err(claw_runtime::RuntimeServiceError::State(message)) if message.contains("cannot be combined"))
    );
    config.agent.stream = false;
    config
        .extensions
        .skills
        .push(claw_config::SkillSourceConfig {
            path: std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills"),
            required: true,
            // 保持既有行为：技能模型调用仅由任务预算自身期限约束。
            timeout_ms: None,
        });
    let services = Arc::new(
        RuntimeServices::start_with_microduck(&config, RuntimeProfile::EmbeddedAgent, socket)
            .await
            .unwrap(),
    );
    let provider = Arc::new(InspectProvider {
        calls: AtomicUsize::new(0),
        observed: Mutex::new(None),
    });
    let dyn_provider: Arc<dyn Provider> = provider.clone();
    let factory_provider = dyn_provider.clone();
    let controller = Arc::new(RuntimeController::new(
        root.path().join("config.toml"),
        config,
        dyn_provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(factory_provider.clone())),
    ));
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await.unwrap();
    services
        .session_manager()
        .ensure_session("thread", "Health")
        .await
        .unwrap();
    let mut events = facade.subscribe();
    facade
        .start(CommandRequest {
            thread_id: "thread".into(),
            request_id: "request".into(),
            user_message: "read health".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .unwrap();
    let (output, terminal) = tokio::time::timeout(Duration::from_secs(10), async {
        let mut output = None;
        loop {
            let event = events.recv().await.unwrap();
            match event.kind {
                RuntimeEventKind::ToolCompleted {
                    output: value,
                    is_error,
                    ..
                } => {
                    assert!(!is_error);
                    output = Some(value);
                }
                RuntimeEventKind::Completed { .. } => break (output, event.state),
                RuntimeEventKind::Failed { error } => panic!("runtime failed: {error:?}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    server.await.unwrap();
    assert_eq!(terminal, claw_api::RunLifecycleState::CompletedPendingAck);
    assert!(output.unwrap().contains("power off"));
    let observed = provider.observed.lock().unwrap().clone().unwrap();
    let health: Value = serde_json::from_str(&observed).unwrap();
    assert_eq!(health["healthy"], false);
    assert_eq!(health["degraded"], true);
    assert!(health["cpu_temp_c"].is_null());
    facade.shutdown().await.unwrap();
    let audit = std::fs::read_to_string(root.path().join("logs/audit.jsonl")).unwrap();
    assert!(audit.contains("microduck_health"));
}

#[tokio::test]
async fn microduck_health_socket_changes_snapshot_and_default_is_disabled() {
    let root = tempfile::tempdir().unwrap();
    let sockets = [root.path().join("one.sock"), root.path().join("two.sock")];
    let _first_listener = UnixListener::bind(&sockets[0]).unwrap();
    let _second_listener = UnixListener::bind(&sockets[1]).unwrap();
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let provider: Arc<dyn Provider> = Arc::new(InspectProvider {
        calls: AtomicUsize::new(0),
        observed: Mutex::new(None),
    });
    let mut fingerprints = Vec::new();
    for socket in [None, Some(sockets[0].clone()), Some(sockets[1].clone())] {
        let enabled = socket.is_some();
        let services = match socket {
            Some(socket) => RuntimeServices::start_with_microduck(
                &config,
                RuntimeProfile::EmbeddedAgent,
                socket,
            )
            .await
            .unwrap(),
            None => RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
                .await
                .unwrap(),
        };
        assert_eq!(
            services
                .kernel()
                .tool_names()
                .iter()
                .any(|name| name == "microduck_health"),
            enabled
        );
        assert!(
            !services
                .kernel()
                .tool_names()
                .iter()
                .any(|name| name == "robot_control")
        );
        let factory_provider = provider.clone();
        let controller = RuntimeController::new(
            root.path().join("config.toml"),
            config.clone(),
            provider.clone(),
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory_provider.clone())),
        );
        fingerprints.push(controller.current().fingerprint.clone());
        drop(controller);
        services.shutdown().await.unwrap();
    }
    assert_ne!(fingerprints[0], fingerprints[1]);
    assert_ne!(fingerprints[1], fingerprints[2]);
}
