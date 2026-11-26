use super::*;
use claw_runtime::{CheckpointStore, NodeId, RunAccepted, RunStatus, SqliteCheckpointStore};
use tokio::sync::broadcast;

struct ConfirmedMockHealth {
    calls: Arc<AtomicUsize>,
    provider_calls_at_execution: Arc<AtomicUsize>,
    provider: Arc<LiveProvider>,
}

#[async_trait]
impl Tool for ConfirmedMockHealth {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Return a synthetic offline Microduck API 47 health observation; no device is contacted."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn requires_confirmation(&self) -> bool {
        true
    }

    async fn execute(&self, arguments: Value) -> Result<String, ClawError> {
        self.provider_calls_at_execution
            .store(self.provider.calls.load(Ordering::SeqCst), Ordering::SeqCst);
        MockHealth(Arc::clone(&self.calls)).execute(arguments).await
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
        MockHealth(Arc::clone(&self.calls)).semantics()
    }
}

struct Fixture {
    facade: Arc<RuntimeFacade>,
    provider: Arc<LiveProvider>,
    tool_calls: Arc<AtomicUsize>,
    provider_calls_at_execution: Arc<AtomicUsize>,
    root: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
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
        config.security.allowed_paths = vec![root.path().to_path_buf()];
        config.agent.model = model.clone();
        config.agent.stream = false;
        let provider = Arc::new(LiveProvider {
            port,
            model,
            calls: AtomicUsize::new(0),
            reject_further_calls: AtomicBool::new(false),
            requested_tool_id: Mutex::new(None),
            sent_tool_result: AtomicBool::new(false),
        });
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let provider_calls_at_execution = Arc::new(AtomicUsize::new(0));
        let services = Arc::new(
            RuntimeServices::start_with_tools(
                &config,
                RuntimeProfile::PcAgent,
                vec![Arc::new(ConfirmedMockHealth {
                    calls: Arc::clone(&tool_calls),
                    provider_calls_at_execution: Arc::clone(&provider_calls_at_execution),
                    provider: Arc::clone(&provider),
                })],
            )
            .await
            .expect("shared runtime starts"),
        );
        let dyn_provider: Arc<dyn Provider> = provider.clone();
        let factory_provider = Arc::clone(&dyn_provider);
        let controller = Arc::new(
            RuntimeController::new(
                root.path().join("config.toml"),
                config,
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
            .ensure_session("live-confirm-thread", "Live model confirmation test")
            .await
            .expect("session starts");
        Self {
            facade,
            provider,
            tool_calls,
            provider_calls_at_execution,
            root,
        }
    }

    fn request(&self) -> CommandRequest {
        CommandRequest {
            skill_invocations: None,
            thread_id: "live-confirm-thread".into(),
            request_id: "live-confirm-request".into(),
            user_message: "This is an offline synthetic Microduck API 47 health check. Call mock_microduck_health exactly once with an empty object. Then report its result and say it is mock data, not a real device. Do not call another tool.".into(),
            snapshot_fingerprint: self.facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        }
    }

    async fn checkpoint_store(&self) -> SqliteCheckpointStore {
        let graph_path = self
            .root
            .path()
            .join("runtime")
            .join("graph-checkpoints.db");
        let url = format!(
            "sqlite://{}",
            graph_path.to_string_lossy().replace('\\', "/")
        );
        SqliteCheckpointStore::new(&url)
            .await
            .expect("open graph checkpoint")
    }
}

async fn wait_for_confirmation(
    fixture: &Fixture,
) -> (
    CommandRequest,
    RunAccepted,
    String,
    broadcast::Receiver<claw_api::RuntimeEvent>,
) {
    let mut events = fixture.facade.subscribe();
    let request = fixture.request();
    let accepted = fixture
        .facade
        .start(request.clone())
        .await
        .expect("request accepted");
    assert!(!accepted.replay);
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let event = events.recv().await.expect("runtime event");
            if event.run_id.as_deref() != Some(accepted.run_id.as_str()) {
                continue;
            }
            match event.kind {
                RuntimeEventKind::ConfirmationRequired { tool_name, .. } => {
                    assert_eq!(tool_name, TOOL_NAME);
                    assert_eq!(event.state, RunLifecycleState::WaitingConfirmation);
                    break;
                }
                RuntimeEventKind::Completed { .. } => {
                    panic!("mock tool did not require confirmation")
                }
                RuntimeEventKind::Failed { error } => panic!("runtime failed: {error:?}"),
                RuntimeEventKind::Cancelled { reason } => panic!("runtime cancelled: {reason}"),
                _ => {}
            }
        }
    })
    .await
    .expect("request reaches confirmation");
    assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 0);
    let snapshot = fixture
        .facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("waiting snapshot");
    let pending = snapshot
        .pending_action
        .expect("pending durable graph action");
    let call_id = fixture
        .provider
        .requested_tool_id
        .lock()
        .unwrap()
        .clone()
        .expect("model proposed a tool");
    let graph_id = format!("{}:tool:{call_id}", accepted.run_id);
    assert_eq!(pending.run_id, graph_id);
    let store = fixture.checkpoint_store().await;
    let checkpoint = store
        .load(&graph_id)
        .await
        .expect("read checkpoint")
        .expect("checkpoint exists");
    assert_eq!(checkpoint.status, RunStatus::Waiting);
    assert_eq!(checkpoint.current_node, NodeId::AwaitConfirmation);
    (request, accepted, graph_id, events)
}

#[tokio::test]
#[ignore = "paid real-model call; requires a loopback bridge and explicit model"]
async fn real_model_approved_confirmation_resumes_original_run() {
    let fixture = Fixture::new().await;
    let (request, accepted, graph_id, mut events) = wait_for_confirmation(&fixture).await;
    let resumed = fixture
        .facade
        .resume(&accepted.run_id, true)
        .await
        .expect("approval resumes run");
    assert_eq!(resumed.run_id, accepted.run_id);
    assert_eq!(resumed.trace_id, accepted.trace_id);
    assert_eq!(resumed.request_id, accepted.request_id);
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.provider_calls_at_execution.load(Ordering::SeqCst),
        1
    );
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            let event = events.recv().await.expect("runtime event");
            if event.run_id.as_deref() != Some(accepted.run_id.as_str()) {
                continue;
            }
            match event.kind {
                RuntimeEventKind::Completed { .. } => {
                    assert_eq!(event.state, RunLifecycleState::CompletedPendingAck);
                    break;
                }
                RuntimeEventKind::Failed { error } => panic!("runtime failed: {error:?}"),
                RuntimeEventKind::Cancelled { reason } => panic!("runtime cancelled: {reason}"),
                _ => {}
            }
        }
    })
    .await
    .expect("approved run completes");
    assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 2);
    assert!(fixture.provider.sent_tool_result.load(Ordering::SeqCst));
    let store = fixture.checkpoint_store().await;
    let checkpoint = store
        .load(&graph_id)
        .await
        .expect("read checkpoint")
        .expect("checkpoint exists");
    assert_eq!(checkpoint.status, RunStatus::Completed);
    fixture
        .facade
        .acknowledge(&accepted.run_id)
        .await
        .expect("ACK succeeds");
    let replay = fixture
        .facade
        .start(request)
        .await
        .expect("replay succeeds");
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted.run_id);
    assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 1);
    fixture.facade.shutdown().await.expect("facade shuts down");
    assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 1);
    println!(
        "live_model_confirmation: provider_before_tool=1 tool_calls=1 original_run=true ack=true replay=true"
    );
}

#[tokio::test]
#[ignore = "paid real-model call; requires a loopback bridge and explicit model"]
async fn real_model_cancelled_confirmation_never_executes_tool() {
    let fixture = Fixture::new().await;
    let (request, accepted, graph_id, mut events) = wait_for_confirmation(&fixture).await;
    fixture
        .facade
        .cancel(&accepted.run_id, "test cancellation")
        .await
        .expect("cancel request");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.expect("runtime event");
            if event.run_id.as_deref() == Some(accepted.run_id.as_str())
                && matches!(event.kind, RuntimeEventKind::Cancelled { .. })
                && event.state == RunLifecycleState::Cancelled
            {
                break;
            }
        }
    })
    .await
    .expect("run reaches cancelled state");
    let snapshot = fixture
        .facade
        .get_run_snapshot(&accepted.run_id)
        .await
        .expect("cancelled snapshot");
    assert_eq!(snapshot.state, RunLifecycleState::Cancelled);
    let store = fixture.checkpoint_store().await;
    let checkpoint = store
        .load(&graph_id)
        .await
        .expect("read checkpoint")
        .expect("checkpoint exists");
    assert_eq!(checkpoint.status, RunStatus::Cancelled);
    assert!(fixture.facade.resume(&accepted.run_id, true).await.is_err());
    let replay = fixture
        .facade
        .start(request)
        .await
        .expect("replay succeeds");
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted.run_id);
    assert_eq!(replay.trace_id, accepted.trace_id);
    assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 0);
    fixture.facade.shutdown().await.expect("facade shuts down");
    assert_eq!(fixture.provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.tool_calls.load(Ordering::SeqCst), 0);
    println!(
        "live_model_cancellation: provider_calls=1 tool_calls=0 graph_cancelled=true replay=true"
    );
}
