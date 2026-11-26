//! Opt-in real-model test. The health observation is synthetic, not hardware data.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, Provider, ProviderCapabilities, Response, Role,
    RunLifecycleState, RuntimeEventKind, StreamChunk, Tool, ToolPolicyHint, ToolRisk,
    ToolSemantics,
};
use claw_config::Config;
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[path = "support/live_openai_confirmation.rs"]
mod live_openai_confirmation;

const TOOL_NAME: &str = "mock_microduck_health";
const MOCK_HEALTH: &str = r#"{"source":"mock","reference_api_version":47,"healthy":false,"degraded":true,"reason":"power off"}"#;
const MAX_FRAME: usize = 256 * 1024;
const MAX_HEADER: usize = 8 * 1024;

fn local_port(url: &str) -> Result<u16, ClawError> {
    let invalid = || ClawError::Provider("expected http://127.0.0.1:<port>/model".into());
    let value = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|url| url.strip_suffix("/model"))
        .ok_or_else(invalid)?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let port = value.parse::<u16>().map_err(|_| invalid())?;
    if port == 0 {
        return Err(invalid());
    }
    Ok(port)
}

fn response_length(header: &[u8]) -> Result<usize, ClawError> {
    let invalid = || ClawError::Provider("invalid local model HTTP response".into());
    let text = std::str::from_utf8(header).map_err(|_| invalid())?;
    let mut lines = text.split("\r\n");
    let mut status = lines.next().ok_or_else(invalid)?.split_whitespace();
    if !matches!(status.next(), Some("HTTP/1.0" | "HTTP/1.1")) || status.next() != Some("200") {
        return Err(invalid());
    }
    let mut length = None;
    for line in lines.filter(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid());
        }
        if name.eq_ignore_ascii_case("content-length") {
            let value = value.trim();
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            length = Some(value.parse::<usize>().map_err(|_| invalid())?);
        }
    }
    let length = length.ok_or_else(invalid)?;
    if length == 0 || length > MAX_FRAME {
        return Err(invalid());
    }
    Ok(length)
}

async fn post_model(port: u16, request: &ChatRequest) -> Result<Response, ClawError> {
    let body = serde_json::to_vec(request)
        .map_err(|_| ClawError::Provider("cannot encode local model request".into()))?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err(ClawError::Provider(
            "local model request exceeds limit".into(),
        ));
    }
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| ClawError::Provider("local model bridge unavailable".into()))?;
    let header = format!(
        "POST /model HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .await
        .map_err(|_| ClawError::Provider("local model bridge write failed".into()))?;
    stream
        .write_all(&body)
        .await
        .map_err(|_| ClawError::Provider("local model bridge write failed".into()))?;

    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received.windows(4).position(|chunk| chunk == b"\r\n\r\n") {
            if pos + 4 > MAX_HEADER {
                return Err(ClawError::Provider(
                    "local model HTTP header exceeds limit".into(),
                ));
            }
            break pos + 4;
        }
        if received.len() >= MAX_HEADER {
            return Err(ClawError::Provider(
                "local model HTTP header exceeds limit".into(),
            ));
        }
        let mut chunk = [0_u8; 1024];
        let count = stream
            .read(&mut chunk)
            .await
            .map_err(|_| ClawError::Provider("local model bridge read failed".into()))?;
        if count == 0 {
            return Err(ClawError::Provider(
                "incomplete local model HTTP header".into(),
            ));
        }
        received.extend_from_slice(&chunk[..count]);
    };
    let length = response_length(&received[..header_end])?;
    let mut body = received.split_off(header_end);
    if body.len() > length {
        return Err(ClawError::Provider("invalid local model HTTP body".into()));
    }
    let present = body.len();
    body.resize(length, 0);
    stream
        .read_exact(&mut body[present..])
        .await
        .map_err(|_| ClawError::Provider("incomplete local model HTTP body".into()))?;
    serde_json::from_slice(&body)
        .map_err(|_| ClawError::Provider("invalid local model response JSON".into()))
}

struct LiveProvider {
    port: u16,
    model: String,
    calls: AtomicUsize,
    reject_further_calls: AtomicBool,
    requested_tool_id: Mutex<Option<String>>,
    sent_tool_result: AtomicBool,
}

#[async_trait]
impl Provider for LiveProvider {
    fn name(&self) -> &'static str {
        "local-openai-responses-test"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let mut capabilities = ProviderCapabilities::text_only();
        capabilities.tools = true;
        capabilities.limitation_reasons.tools = None;
        capabilities
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.reject_further_calls.load(Ordering::SeqCst) {
            return Err(ClawError::Provider(
                "unexpected provider call after completion".into(),
            ));
        }
        if request.model != self.model {
            return Err(ClawError::Provider("unexpected model".into()));
        }
        if !request.tools.as_ref().is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| tool.tool_type == "function" && tool.function.name == TOOL_NAME)
        }) {
            return Err(ClawError::Provider(
                "mock health tool was not advertised".into(),
            ));
        }
        {
            let id = self
                .requested_tool_id
                .lock()
                .map_err(|_| ClawError::Provider("model test observation lock poisoned".into()))?;
            if let Some(id) = id.as_deref() {
                let sent = request.messages.iter().any(|message| {
                    message.role == Role::Tool
                        && message.tool_call_id.as_deref() == Some(id)
                        && message.content.text_projection() == MOCK_HEALTH
                });
                self.sent_tool_result.store(sent, Ordering::SeqCst);
            }
        }
        let response =
            tokio::time::timeout(Duration::from_secs(29), post_model(self.port, request))
                .await
                .map_err(|_| ClawError::Provider("local model bridge timed out".into()))??;
        if let Some(calls) = &response.tool_calls {
            if calls.len() != 1 || calls[0].function.name != TOOL_NAME || calls[0].id.is_empty() {
                return Err(ClawError::Provider("unexpected model tool call".into()));
            }
            let mut id = self
                .requested_tool_id
                .lock()
                .map_err(|_| ClawError::Provider("model test observation lock poisoned".into()))?;
            if id.is_some() {
                return Err(ClawError::Provider("duplicate model tool request".into()));
            }
            *id = Some(calls[0].id.clone());
        }
        Ok(response)
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "streaming is not used by this test".into(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec![self.model.clone()])
    }
}

struct MockHealth(Arc<AtomicUsize>);

#[async_trait]
impl Tool for MockHealth {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Return a synthetic offline Microduck API 47 health observation; no device is contacted."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    async fn execute(&self, arguments: Value) -> Result<String, ClawError> {
        if arguments != json!({}) {
            return Err(ClawError::Tool(
                "mock health accepts only an empty object".into(),
            ));
        }
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(MOCK_HEALTH.into())
    }

    fn classify(&self, _arguments: &Value) -> ToolRisk {
        ToolRisk::Low
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Default
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        Vec::new()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            destructive: false,
            external_side_effect: false,
            safety_action: false,
        }
    }
}

#[test]
fn local_model_address_and_http_lengths_are_bounded() {
    assert_eq!(local_port("http://127.0.0.1:12345/model").unwrap(), 12345);
    for url in [
        "http://localhost:12345/model",
        "http://127.0.0.2:12345/model",
        "http://127.0.0.1:0/model",
        "http://127.0.0.1:12345/model?x=1",
        "http://127.0.0.1:12345@evil/model",
    ] {
        assert!(local_port(url).is_err());
    }
    assert_eq!(
        response_length(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n").unwrap(),
        2
    );
    for header in [
        "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 2\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 262145\r\n\r\n",
    ] {
        assert!(response_length(header.as_bytes()).is_err());
    }
}

#[tokio::test]
#[ignore = "paid real-model call; requires a loopback bridge and explicit model"]
async fn real_model_calls_mock_health_and_acknowledged_replay_does_not_repeat_work() {
    let url = std::env::var("FSQ_LIVE_MODEL_URL").expect("FSQ_LIVE_MODEL_URL is required");
    let model = std::env::var("FSQ_LIVE_MODEL").expect("FSQ_LIVE_MODEL is required");
    assert!(matches!(model.as_str(), "gpt-6.1-sol" | "gpt-6.1-terra"));
    let port = local_port(&url).expect("model URL must use the fixed loopback endpoint");
    let root = tempfile::tempdir().expect("temporary workspace");
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    config.security.policy_mode = "read_only".into();
    config.security.allowed_paths = vec![root.path().to_path_buf()];
    config.agent.model = model.clone();
    config.agent.stream = false;
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let services = Arc::new(
        RuntimeServices::start_with_tools(
            &config,
            RuntimeProfile::PcAgent,
            vec![Arc::new(MockHealth(Arc::clone(&tool_calls)))],
        )
        .await
        .expect("shared runtime starts"),
    );
    let provider = Arc::new(LiveProvider {
        port,
        model,
        calls: AtomicUsize::new(0),
        reject_further_calls: AtomicBool::new(false),
        requested_tool_id: Mutex::new(None),
        sent_tool_result: AtomicBool::new(false),
    });
    let dyn_provider: Arc<dyn Provider> = provider.clone();
    let factory_provider = Arc::clone(&dyn_provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config.clone(),
            dyn_provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, Arc::clone(&services));
    facade.initialize().await.expect("facade initializes");
    services
        .session_manager()
        .ensure_session("live-model-thread", "Live model test")
        .await
        .expect("session starts");
    let mut events = facade.subscribe();
    let request = CommandRequest {
        skill_invocations: None,
        thread_id: "live-model-thread".into(),
        request_id: "live-model-request".into(),
        user_message: "This is an offline synthetic Microduck API 47 health check. Call mock_microduck_health exactly once with an empty object. Then report its result and say it is mock data, not a real device. Do not call another tool.".into(),
        snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    };
    let accepted = facade
        .start(request.clone())
        .await
        .expect("request accepted");
    assert!(!accepted.replay);
    let saw_tool = tokio::time::timeout(Duration::from_secs(40), async {
        let mut saw_tool = false;
        loop {
            let event = events.recv().await.expect("runtime event");
            if event.run_id.as_deref() != Some(accepted.run_id.as_str()) {
                continue;
            }
            match event.kind {
                RuntimeEventKind::ToolCompleted {
                    tool_name,
                    output,
                    is_error,
                    ..
                } => {
                    assert_eq!(tool_name, TOOL_NAME);
                    assert!(!is_error, "mock health tool failed: {output}");
                    assert!(output.contains("power off"));
                    saw_tool = true;
                }
                RuntimeEventKind::Completed { .. } => {
                    assert_eq!(event.state, RunLifecycleState::CompletedPendingAck);
                    break saw_tool;
                }
                RuntimeEventKind::Failed { error } => panic!("runtime failed: {error:?}"),
                RuntimeEventKind::Cancelled { reason } => panic!("runtime cancelled: {reason}"),
                _ => {}
            }
        }
    })
    .await
    .expect("request reaches terminal state");
    assert!(saw_tool, "the runtime must report the mock tool completion");
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert!(provider.sent_tool_result.load(Ordering::SeqCst));
    provider.reject_further_calls.store(true, Ordering::SeqCst);
    facade
        .acknowledge(&accepted.run_id)
        .await
        .expect("ACK succeeds");
    let snapshot = facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("ACK snapshot");
    assert_eq!(snapshot.state, RunLifecycleState::Completed);
    assert!(!snapshot.ack_required);
    let replay = facade
        .start(request.clone())
        .await
        .expect("replay succeeds");
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted.run_id);
    assert_eq!(replay.trace_id, accepted.trace_id);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
    facade.shutdown().await.expect("facade shuts down");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
    drop(events);
    drop(facade);
    drop(services);

    let reopened_services = Arc::new(
        RuntimeServices::start_with_tools(
            &config,
            RuntimeProfile::PcAgent,
            vec![Arc::new(MockHealth(Arc::clone(&tool_calls)))],
        )
        .await
        .expect("shared runtime reopens from the same data"),
    );
    let reopened_provider: Arc<dyn Provider> = provider.clone();
    let factory_provider = Arc::clone(&reopened_provider);
    let reopened_controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config,
            reopened_provider,
            reopened_services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let reopened_facade = RuntimeFacade::new(reopened_controller, reopened_services);
    reopened_facade
        .initialize()
        .await
        .expect("reopened facade initializes");
    assert_eq!(
        reopened_facade.current_snapshot().fingerprint,
        accepted.snapshot_fingerprint
    );
    let reopened_replay = reopened_facade
        .start(request)
        .await
        .expect("replay after restart succeeds");
    assert!(reopened_replay.replay);
    assert_eq!(reopened_replay.run_id, accepted.run_id);
    assert_eq!(reopened_replay.trace_id, accepted.trace_id);
    assert_eq!(
        reopened_replay.snapshot_fingerprint,
        accepted.snapshot_fingerprint
    );
    let reopened_snapshot = reopened_facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("acknowledged snapshot survives restart");
    assert_eq!(reopened_snapshot.state, RunLifecycleState::Completed);
    assert!(!reopened_snapshot.ack_required);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
    reopened_facade
        .shutdown()
        .await
        .expect("reopened facade shuts down");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
    println!(
        "live_model_agent: provider_calls=2 mock_tool_calls=1 completed=true ack=true replay=true restart_replay=true"
    );
}
