//! Tool requests and image results retain the original durable request lifecycle.

use async_trait::async_trait;
#[cfg(all(feature = "robot", unix))]
use claw_api::extension::ExtensionSockets;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, ContentPart, ExecutionState, FunctionCall,
    GovernanceDecision, Provider, ProviderCapabilities, Response, RunLifecycleState, RunSnapshot,
    StreamChunk, Tool, ToolCompletionEvidence, ToolContent, ToolExecutionContext, ToolLimits,
    ToolLocalWorkLifetime, ToolOutput, ToolRecoveryCapabilities, ToolSemantics,
};
use claw_config::Config;
use claw_runtime::{
    AgentToolProfile, GraphCheckpoint, GraphOutcome, RuntimeController, RuntimeFacade,
    RuntimeFacadeError, RuntimeProfile, RuntimeServices, ToolActionRecord,
};
use serde_json::{Value, json};
use sqlx::Connection;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Barrier, Notify, Semaphore};

const TOOL: &str = "explicit_probe";
const SETTLE: Duration = Duration::from_secs(5);
const INPUT_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2uoAAAAASUVORK5CYII=";

const IMAGE_TOOL: &str = "persistent_image_capture";
const IMAGE_CALL: &str = "original-image-call";

struct RecordedImageTool {
    data: Arc<Vec<u8>>,
    calls: AtomicUsize,
}

#[async_trait]
impl Tool for RecordedImageTool {
    fn name(&self) -> &str {
        IMAGE_TOOL
    }
    fn description(&self) -> &str {
        "Capture one bounded test observation"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","additionalProperties":false})
    }
    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: false,
            external_side_effect: false,
            ..Default::default()
        }
    }
    fn recovery_capabilities_for(&self, _: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..Default::default()
        }
    }
    async fn execute(&self, _: Value) -> claw_api::Result<String> {
        Err(ClawError::Tool("structured image output required".into()))
    }
    async fn execute_output(&self, _: Value) -> claw_api::Result<ToolOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput {
            is_error: false,
            content: vec![
                ToolContent::Text {
                    text: "captured original frame".into(),
                },
                ToolContent::Binary {
                    mime_type: "image/png".into(),
                    data: self.data.as_ref().clone(),
                },
            ],
        })
    }
}

struct ToolImageProvider {
    data: Arc<Vec<u8>>,
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for ToolImageProvider {
    fn name(&self) -> &'static str {
        "tool-image-lifecycle"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::openai_chat_completions()
    }
    fn supports_bounded_io(&self) -> bool {
        true
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(vec![self.name().into()])
    }
    async fn chat(&self, request: &ChatRequest) -> claw_api::Result<Response> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            request.input_parts.is_none(),
            "tool media is not user input"
        );
        if call == 0 {
            return Ok(Response {
                content: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: IMAGE_CALL.into(),
                    function: FunctionCall {
                        name: IMAGE_TOOL.into(),
                        arguments: "{}".into(),
                    },
                }]),
                finish_reason: Some("tool_calls".into()),
                usage: None,
            });
        }
        assert!(call <= 2, "replay must not call the provider");
        let index = request
            .messages
            .iter()
            .position(|message| message.tool_call_id.as_deref() == Some(IMAGE_CALL))
            .expect("the original tool result must reach the provider");
        let message = &request.messages[index];
        assert_eq!(message.role, claw_api::Role::Tool);
        let predecessor = index.checked_sub(1).map(|index| &request.messages[index]);
        assert!(
            predecessor.is_some_and(|message| {
                message.role == claw_api::Role::Assistant
                    && message.tool_calls.as_ref().is_some_and(|calls| {
                        calls
                            .iter()
                            .any(|call| call.id == IMAGE_CALL && call.function.name == IMAGE_TOOL)
                    })
            }),
            "the Assistant/Tool group must keep its call association"
        );
        let claw_api::MessageContent::Tool(output) = &message.content else {
            panic!("the provider lost structured tool content");
        };
        assert!(!output.is_error);
        assert!(matches!(output.content.as_slice(),
            [ToolContent::Text { text }, ToolContent::Binary { mime_type, data }]
                if text == "captured original frame"
                    && mime_type == "image/png" && data == self.data.as_ref()));
        let projected = claw_api::ProviderMessage::project(&request.messages, None)?;
        assert!(!projected[index].tool_is_error());
        assert!(matches!(projected[index].tool_parts()?.as_slice(),
            [ContentPart::Text { text }, ContentPart::ImageBase64 { media_type, data, detail }]
                if text == "captured original frame" && media_type == "image/png"
                    && data == &claw_api::media::encode_image_base64(&self.data)
                    && *detail == Some(claw_api::ImageDetail::Low)));
        assert!(
            request.messages.iter().all(|message| {
                !matches!(&message.content, claw_api::MessageContent::User { parts, .. }
                if parts.iter().any(|part| !matches!(part, ContentPart::Text { .. })))
            }),
            "tool observations must not be appended to a user message"
        );
        Ok(Response {
            content: Some("observed original frame".into()),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        })
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider("non-streaming fixture".into()))
    }
}

#[derive(Default)]
struct NoProvider(AtomicUsize, bool);

#[async_trait]
impl Provider for NoProvider {
    fn name(&self) -> &'static str {
        "must-not-run"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        if self.1 {
            ProviderCapabilities::openai_chat_completions()
        } else {
            ProviderCapabilities::text_only()
        }
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, _: &ChatRequest) -> claw_api::Result<Response> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(ClawError::Provider(
            "manual tools must not call a model".into(),
        ))
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(ClawError::Provider(
            "manual tools must not stream a model".into(),
        ))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(vec!["must-not-run".into()])
    }
}

struct ProbeTool {
    name: &'static str,
    confirmation: bool,
    device: bool,
    effectful: bool,
    hold: Option<Arc<Semaphore>>,
    timeout_ms: u64,
    entered: Notify,
    calls: AtomicUsize,
    finished: AtomicUsize,
    contexts: Mutex<Vec<ToolExecutionContext>>,
    arguments: Mutex<Vec<Value>>,
}

impl ProbeTool {
    fn new() -> Self {
        Self {
            name: TOOL,
            confirmation: false,
            device: false,
            effectful: false,
            hold: None,
            timeout_ms: 30_000,
            entered: Notify::new(),
            calls: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
            contexts: Mutex::new(Vec::new()),
            arguments: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl Tool for ProbeTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "A real counted leaf for the manual request contract"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]})
    }
    fn validate_arguments(&self, arguments: &Value) -> claw_api::Result<()> {
        if arguments.get("value").is_some_and(Value::is_string) {
            Ok(())
        } else {
            Err(ClawError::Tool("value must be a string".into()))
        }
    }
    fn requires_confirmation(&self) -> bool {
        self.confirmation
    }
    fn required_capabilities(&self) -> Vec<&'static str> {
        if self.device {
            vec!["device-read"]
        } else {
            Vec::new()
        }
    }
    fn physical_resource(&self) -> Option<&str> {
        (self.effectful || self.name == "microduck_motion").then_some("external-test-device")
    }
    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: !self.effectful && self.name != "microduck_motion",
            idempotent: !self.effectful && self.name != "microduck_motion",
            external_side_effect: self.effectful || self.name == "microduck_motion",
            safety_action: self.name == "microduck_motion",
            ..ToolSemantics::default()
        }
    }
    fn limits(&self) -> ToolLimits {
        ToolLimits {
            timeout_ms: self.timeout_ms,
            ..ToolLimits::default()
        }
    }
    fn recovery_capabilities_for(&self, _: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }
    async fn execute(&self, _: Value) -> claw_api::Result<String> {
        Err(ClawError::Execution(
            "host execution context is required".into(),
        ))
    }
    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> claw_api::Result<ToolOutput> {
        self.validate_arguments(&arguments)?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.contexts.lock().unwrap().push(context.clone());
        self.arguments.lock().unwrap().push(arguments.clone());
        self.entered.notify_one();
        if let Some(hold) = &self.hold {
            hold.acquire()
                .await
                .map_err(|error| ClawError::Execution(error.to_string()))?
                .forget();
        }
        self.finished.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput {
            content: vec![ToolContent::Json {
                value: json!({"value":arguments["value"],"action_id":context.action_id}),
            }],
            is_error: false,
        })
    }
}

fn config(root: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.workspace.root = root.into();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config
}

async fn open(
    config: &Config,
    tools: Vec<Arc<dyn Tool>>,
    provider: Arc<dyn Provider>,
) -> (Arc<RuntimeServices>, Arc<RuntimeFacade>) {
    open_profile(config, tools, provider, RuntimeProfile::PcAgent).await
}

async fn open_profile(
    config: &Config,
    tools: Vec<Arc<dyn Tool>>,
    provider: Arc<dyn Provider>,
    profile: RuntimeProfile,
) -> (Arc<RuntimeServices>, Arc<RuntimeFacade>) {
    let services = Arc::new(
        RuntimeServices::start_with_tools(config, profile, tools)
            .await
            .unwrap(),
    );
    let factory_provider = provider.clone();
    let controller = Arc::new(
        RuntimeController::new(
            config.workspace.root.join("config.toml"),
            config.clone(),
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory_provider.clone())),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await.unwrap();
    (services, facade)
}

async fn request(
    facade: &Arc<RuntimeFacade>,
    services: &RuntimeServices,
    id: &str,
) -> CommandRequest {
    let thread_id = format!("tools-{id}");
    services
        .session_manager()
        .ensure_session(&thread_id, "Manual tools")
        .await
        .unwrap();
    CommandRequest {
        thread_id,
        request_id: id.into(),
        user_message: "Run the specified tool".into(),
        snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
        skill_invocations: None,
    }
}

fn call(name: &str, value: &str) -> claw_api::ToolCall {
    claw_api::ToolCall {
        id: "original-action".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: json!({"value":value}).to_string(),
        },
    }
}

async fn wait_state(facade: &RuntimeFacade, run_id: &str, state: RunLifecycleState) -> RunSnapshot {
    tokio::time::timeout(SETTLE, async {
        loop {
            let snapshot = facade.get_run_snapshot(run_id).await.unwrap();
            if snapshot.state == state {
                return snapshot;
            }
            assert!(
                !snapshot.state.is_terminal() && !snapshot.recovery_required,
                "expected {state:?}, got {snapshot:?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("manual request must reach its bounded lifecycle state")
}

async fn read_graph(config: &Config, run_id: &str) -> (GraphCheckpoint, ToolActionRecord) {
    let url = format!(
        "sqlite://{}",
        config
            .workspace
            .memory_dir
            .join("graph-checkpoints.db")
            .to_string_lossy()
            .replace('\\', "/")
    );
    let mut db = sqlx::SqliteConnection::connect(&url).await.unwrap();
    let graph: Vec<u8> = sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
        .bind(run_id)
        .fetch_one(&mut db)
        .await
        .unwrap();
    let action: Vec<u8> = sqlx::query_scalar("SELECT data FROM tool_actions WHERE run_id = ?")
        .bind(run_id)
        .fetch_one(&mut db)
        .await
        .unwrap();
    db.close().await.unwrap();
    (
        serde_json::from_slice(&graph).unwrap(),
        serde_json::from_slice(&action).unwrap(),
    )
}

async fn disable_tool(facade: &Arc<RuntimeFacade>, agent_id: &str, name: &str) {
    let mut profile = AgentToolProfile::all();
    profile.disabled_tools.insert(name.into());
    let proposal = facade
        .propose_agent_tool_profile(agent_id, profile.clone(), "test-operator")
        .await
        .unwrap();
    facade
        .review_governance_change(
            &proposal.proposal_id,
            GovernanceDecision::Approve,
            "test-reviewer",
        )
        .await
        .unwrap();
    facade
        .apply_approved_agent_tool_profile(&proposal.proposal_id, agent_id, profile)
        .await
        .unwrap();
}

async fn profile_trigger(config: &Config, statement: &'static str) {
    let legacy = claw_runtime::SessionManager::open(&config.memory.path)
        .await
        .unwrap();
    legacy.close().await;
    drop(legacy);
    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&config.memory.path),
    )
    .await
    .unwrap();
    sqlx::query(statement)
        .execute(&mut connection)
        .await
        .unwrap();
    connection.close().await.unwrap();
}

#[tokio::test]
async fn model_apply_process_kill_reconciles_original_receipt() {
    use claw_api::{GovernanceProposal, GovernanceStatus};
    const ROOT_ENV: &str = "CLAW_MODEL_APPLY_TEST_ROOT";
    const STAGE_ENV: &str = "CLAW_MODEL_APPLY_TEST_STAGE";
    const MODEL: &str = "reviewed-model";
    const STARTUP: Duration = Duration::from_secs(20);
    if let Some(root) = std::env::var_os(ROOT_ENV) {
        let root = std::path::PathBuf::from(root);
        let stage = std::env::var(STAGE_ENV).unwrap();
        assert!(matches!(
            stage.as_str(),
            "before-activation" | "after-activation" | "after-receipt"
        ));
        let config = Config::load(&root.join("config.toml")).unwrap();
        assert_eq!(config.workspace.root, root);
        assert!(config.memory.path.starts_with(&root));
        let proposal: GovernanceProposal =
            serde_json::from_slice(&std::fs::read(root.join("model-application.json")).unwrap())
                .unwrap();
        let provider = Arc::new(NoProvider::default());
        let (services, facade) =
            open(&config, vec![Arc::new(ProbeTool::new())], provider.clone()).await;
        std::fs::write(root.join("model-ready.marker"), &stage).unwrap();
        tokio::time::timeout(STARTUP, async {
            loop {
                if std::fs::read(root.join("model-go.marker"))
                    .is_ok_and(|data| data == stage.as_bytes())
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("model helper should receive the start signal");
        if stage != "before-activation" {
            let result = facade
                .apply_approved_model_change(&proposal.proposal_id, MODEL.into())
                .await;
            if stage == "after-activation" {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("model receipt refused")
                );
            } else {
                result.unwrap();
            }
            assert_eq!(facade.current_snapshot().config.agent.model, MODEL);
            assert_eq!(
                Config::load(&root.join("config.toml")).unwrap().agent.model,
                MODEL
            );
        }
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        let record = services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.status,
            if stage == "after-receipt" {
                GovernanceStatus::Applied
            } else {
                GovernanceStatus::Approved
            }
        );
        std::fs::write(root.join("model-apply.marker"), stage).unwrap();
        std::future::pending::<()>().await;
        unreachable!("the parent must kill and join the helper");
    }

    for stage in ["after-activation", "before-activation", "after-receipt"] {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let path = root.path().join("config.toml");
        config.save(&path).unwrap();
        if stage == "after-activation" {
            profile_trigger(
                &config,
                "CREATE TRIGGER reject_model_receipt BEFORE UPDATE ON governance_changes \
                 WHEN NEW.domain = 'model' AND NEW.status = 'applied' \
                 BEGIN SELECT RAISE(ABORT, 'model receipt refused'); END",
            )
            .await;
        }
        let provider = Arc::new(NoProvider::default());
        let tool = Arc::new(ProbeTool::new());
        let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
        let proposal = facade
            .propose_model_change(MODEL.into(), "test-operator")
            .await
            .unwrap();
        let approved = facade
            .review_governance_change(
                &proposal.proposal_id,
                GovernanceDecision::Approve,
                "test-reviewer",
            )
            .await
            .unwrap();
        std::fs::write(
            root.path().join("model-application.json"),
            serde_json::to_vec(&approved).unwrap(),
        )
        .unwrap();
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        let child_path = root.path().join("model-child.log");
        let child_log = std::fs::File::create(&child_path).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "model_apply_process_kill_reconciles_original_receipt",
                "--nocapture",
            ])
            .env(ROOT_ENV, root.path())
            .env(STAGE_ENV, stage)
            .stdout(child_log.try_clone().unwrap())
            .stderr(child_log)
            .spawn()
            .unwrap();
        let mut phase = "runtime startup";
        let mut started = std::time::Instant::now();
        let mut observed_status = None;
        // Keep runtime startup outside the model-application deadline.
        let reached: std::io::Result<bool> = async {
            for (next_phase, marker, timeout) in [
                ("runtime startup", "model-ready.marker", STARTUP),
                ("model apply", "model-apply.marker", SETTLE),
            ] {
                phase = next_phase;
                started = std::time::Instant::now();
                loop {
                    observed_status = child.try_wait()?;
                    if observed_status.is_some() {
                        return Ok(false);
                    }
                    if started.elapsed() >= timeout {
                        return Ok(false);
                    }
                    if std::fs::read(root.path().join(marker))
                        .is_ok_and(|data| data == stage.as_bytes())
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if phase == "runtime startup" {
                    std::fs::write(root.path().join("model-go.marker"), stage)?;
                }
            }
            Ok(true)
        }
        .await;
        let elapsed = started.elapsed();
        let killed = child.kill();
        let exited = child.wait();
        assert!(
            reached.as_ref().is_ok_and(|reached| *reached)
                && killed.is_ok()
                && exited.as_ref().is_ok_and(|status| !status.success()),
            "child missed {stage}: phase={phase}, elapsed={elapsed:?}, \
             observed_status={observed_status:?}, reached={reached:?}, \
             kill={killed:?}, wait={exited:?}\n{}",
            std::fs::read_to_string(&child_path)
                .unwrap_or_else(|error| format!("child log unavailable: {error}"))
        );

        for reopen in 0..2 {
            let current_config = Config::load(&path).unwrap();
            let (services, facade) =
                open(&current_config, vec![tool.clone()], provider.clone()).await;
            assert_eq!(
                facade.current_snapshot().config.agent.model,
                if stage == "before-activation" {
                    &config.agent.model
                } else {
                    MODEL
                },
                "{stage}, reopen {reopen}"
            );
            let record = services
                .session_manager()
                .get_governance_proposal("runtime", &proposal.proposal_id)
                .await
                .unwrap()
                .unwrap();
            if stage == "after-receipt" {
                assert_eq!(record.status, GovernanceStatus::Applied);
                assert_eq!(record.after_fingerprint, approved.after_fingerprint);
            } else {
                assert_eq!(record, approved);
            }
            facade.shutdown().await.unwrap();
            drop(facade);
            drop(services);
        }
        if stage == "after-activation" {
            profile_trigger(&config, "DROP TRIGGER reject_model_receipt").await;
        }
        let current_config = Config::load(&path).unwrap();
        let before_bytes = std::fs::read(&path).unwrap();
        let (services, facade) = open(&current_config, vec![tool.clone()], provider.clone()).await;
        let (first, second) = tokio::join!(
            facade.apply_approved_model_change(&proposal.proposal_id, MODEL.into()),
            facade.apply_approved_model_change(&proposal.proposal_id, MODEL.into()),
        );
        let first = first.unwrap();
        assert_eq!(first, second.unwrap());
        assert_eq!(first.fingerprint, approved.after_fingerprint);
        assert_eq!(facade.current_snapshot().fingerprint, first.fingerprint);
        assert_eq!(first.generation, u64::from(stage == "before-activation"));
        let applied = services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(applied.status, GovernanceStatus::Applied);
        assert_eq!(applied.reviewer_id, approved.reviewer_id);
        assert_eq!(
            facade
                .apply_approved_model_change(&proposal.proposal_id, MODEL.into())
                .await
                .unwrap(),
            first
        );
        assert_eq!(
            services
                .session_manager()
                .get_governance_proposal("runtime", &proposal.proposal_id)
                .await
                .unwrap()
                .unwrap(),
            applied
        );
        if stage != "before-activation" {
            assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
        }
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        facade.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn model_apply_rejects_unreviewed_legacy_and_changed_candidates() {
    use claw_api::GovernanceStatus;
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let path = root.path().join("config.toml");
    config.save(&path).unwrap();
    let original_bytes = std::fs::read(&path).unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let lease = facade.controller().lease().await.unwrap();
    let before = facade.current_snapshot();
    let candidate = "reviewed-model".to_string();
    let proposal = facade
        .propose_model_change(candidate.clone(), "test-operator")
        .await
        .unwrap();
    assert!(matches!(
        facade
            .apply_approved_model_change(&proposal.proposal_id, candidate.clone())
            .await,
        Err(RuntimeFacadeError::Claw(ClawError::GovernanceStale { .. }))
    ));
    facade
        .review_governance_change(
            &proposal.proposal_id,
            GovernanceDecision::Approve,
            "test-reviewer",
        )
        .await
        .unwrap();
    for value in ["different-model".into(), String::new(), "x".repeat(257)] {
        assert!(
            facade
                .apply_approved_model_change(&proposal.proposal_id, value)
                .await
                .is_err()
        );
    }
    let legacy_fingerprint = format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(&candidate).unwrap())
    );
    for (target, after) in [
        ("config.agent.model", legacy_fingerprint),
        ("another-target", proposal.after_fingerprint.clone()),
    ] {
        let mut malformed = proposal.clone();
        malformed.proposal_id = format!("gov:{}", uuid::Uuid::new_v4());
        malformed.target = target.into();
        malformed.after_fingerprint = after;
        malformed.summary = "Metadata compatibility test".into();
        services
            .session_manager()
            .create_governance_proposal("runtime", &malformed)
            .await
            .unwrap();
        facade
            .review_governance_change(
                &malformed.proposal_id,
                GovernanceDecision::Approve,
                "test-reviewer",
            )
            .await
            .unwrap();
        assert!(matches!(
            facade
                .apply_approved_model_change(&malformed.proposal_id, candidate.clone())
                .await,
            Err(RuntimeFacadeError::Claw(ClawError::GovernanceStale { .. }))
        ));
        assert_eq!(
            services
                .session_manager()
                .get_governance_proposal("runtime", &malformed.proposal_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            GovernanceStatus::Approved
        );
    }
    assert_eq!(facade.current_snapshot().fingerprint, before.fingerprint);
    assert_eq!(std::fs::read(&path).unwrap(), original_bytes);
    let changed = facade
        .controller()
        .prepare(claw_config::ConfigPatch {
            agent: Some(claw_config::AgentConfigPatch {
                stream: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    facade.controller().activate(changed).await.unwrap();
    let current = facade.current_snapshot();
    let current_bytes = std::fs::read(&path).unwrap();
    assert!(matches!(
        facade
            .apply_approved_model_change(&proposal.proposal_id, candidate)
            .await,
        Err(RuntimeFacadeError::Claw(ClawError::GovernanceStale { .. }))
    ));
    assert_eq!(facade.current_snapshot().fingerprint, current.fingerprint);
    assert_eq!(std::fs::read(&path).unwrap(), current_bytes);
    assert_eq!(lease.snapshot().fingerprint, before.fingerprint);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    drop(lease);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn profile_apply_rolls_back_failure_and_replays_after_restart() {
    use claw_api::GovernanceStatus;
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    profile_trigger(
        &config,
        "CREATE TRIGGER reject_profile_apply BEFORE UPDATE ON governance_changes \
         WHEN NEW.status = 'applied' BEGIN SELECT RAISE(ABORT, 'profile apply refused'); END",
    )
    .await;
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let agent_id = "default-agent";
    let before = facade.agent_tool_profile(agent_id).await.unwrap();
    let mut candidate = before.clone();
    candidate.disabled_tools.insert(TOOL.into());
    let proposal = facade
        .propose_agent_tool_profile(agent_id, candidate.clone(), "test-operator")
        .await
        .unwrap();
    let approved = facade
        .review_governance_change(
            &proposal.proposal_id,
            GovernanceDecision::Approve,
            "test-reviewer",
        )
        .await
        .unwrap();
    let error = facade
        .apply_approved_agent_tool_profile(&proposal.proposal_id, agent_id, candidate.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("profile apply refused"));
    assert_eq!(facade.agent_tool_profile(agent_id).await.unwrap(), before);
    assert_eq!(
        services
            .session_manager()
            .get_agent(agent_id)
            .await
            .unwrap()
            .unwrap()
            .tool_profile,
        before
    );
    assert_eq!(
        services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap(),
        approved
    );
    facade.shutdown().await.unwrap();
    drop(facade);
    drop(services);
    profile_trigger(&config, "DROP TRIGGER reject_profile_apply").await;
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    assert_eq!(facade.agent_tool_profile(agent_id).await.unwrap(), before);
    assert_eq!(
        facade
            .apply_approved_agent_tool_profile(&proposal.proposal_id, agent_id, candidate.clone())
            .await
            .unwrap(),
        candidate
    );
    let applied = services
        .session_manager()
        .get_governance_proposal("runtime", &proposal.proposal_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(applied.status, GovernanceStatus::Applied);
    assert_eq!(applied.reviewer_id, approved.reviewer_id);
    assert!(applied.applied_at.is_some());
    let (first, second) = tokio::join!(
        facade.apply_approved_agent_tool_profile(
            &proposal.proposal_id,
            agent_id,
            candidate.clone()
        ),
        facade.apply_approved_agent_tool_profile(
            &proposal.proposal_id,
            agent_id,
            candidate.clone()
        ),
    );
    assert_eq!(first.unwrap(), candidate);
    assert_eq!(second.unwrap(), candidate);
    assert_eq!(
        services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap(),
        applied
    );
    assert!(matches!(
        facade
            .apply_approved_agent_tool_profile(&proposal.proposal_id, agent_id, before)
            .await,
        Err(RuntimeFacadeError::Claw(ClawError::GovernanceStale { .. }))
    ));
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
    drop(facade);
    drop(services);
    let (services, facade) = open(&config, vec![tool], provider).await;
    assert_eq!(
        facade.agent_tool_profile(agent_id).await.unwrap(),
        candidate
    );
    assert_eq!(
        services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap(),
        applied
    );
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn profile_apply_dropped_waiter_finishes_original_projection() {
    use claw_api::GovernanceStatus;
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let agent_id = "default-agent";
    let mut candidate = facade.agent_tool_profile(agent_id).await.unwrap();
    candidate.disabled_tools.insert(TOOL.into());
    let proposal = facade
        .propose_agent_tool_profile(agent_id, candidate.clone(), "test-operator")
        .await
        .unwrap();
    facade
        .review_governance_change(
            &proposal.proposal_id,
            GovernanceDecision::Approve,
            "test-reviewer",
        )
        .await
        .unwrap();
    let mut writer = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&config.memory.path),
    )
    .await
    .unwrap();
    let transaction = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let mut applying = Box::pin(facade.apply_approved_agent_tool_profile(
        &proposal.proposal_id,
        agent_id,
        candidate.clone(),
    ));
    assert!(futures::poll!(&mut applying).is_pending());
    drop(applying);
    transaction.rollback().await.unwrap();
    writer.close().await.unwrap();
    let applied = tokio::time::timeout(SETTLE, async {
        loop {
            let record = services
                .session_manager()
                .get_governance_proposal("runtime", &proposal.proposal_id)
                .await
                .unwrap()
                .unwrap();
            if record.status == GovernanceStatus::Applied {
                break record;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the accepted application must finish after its caller leaves");
    assert_eq!(
        facade.agent_tool_profile(agent_id).await.unwrap(),
        candidate
    );
    assert_eq!(
        services
            .session_manager()
            .get_agent(agent_id)
            .await
            .unwrap()
            .unwrap()
            .tool_profile,
        candidate
    );
    assert_eq!(
        facade
            .apply_approved_agent_tool_profile(&proposal.proposal_id, agent_id, candidate)
            .await
            .unwrap()
            .disabled_tools,
        [TOOL.to_string()].into()
    );
    assert_eq!(
        services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap(),
        applied
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn profile_apply_rechecks_durable_state_before_updating_the_projection() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let agent_id = "default-agent";
    let before = facade.agent_tool_profile(agent_id).await.unwrap();
    let mut candidate = before.clone();
    candidate.disabled_tools.insert(TOOL.into());
    let proposal = facade
        .propose_agent_tool_profile(agent_id, candidate.clone(), "test-operator")
        .await
        .unwrap();
    let approved = facade
        .review_governance_change(
            &proposal.proposal_id,
            GovernanceDecision::Approve,
            "test-reviewer",
        )
        .await
        .unwrap();
    // Another writer changes the durable row while this facade still has its old projection.
    let mut changed = before;
    changed.id = "other-owner".into();
    services
        .session_manager()
        .update_agent_tool_profile(agent_id, &changed)
        .await
        .unwrap();
    assert!(matches!(
        facade
            .apply_approved_agent_tool_profile(&proposal.proposal_id, agent_id, candidate)
            .await,
        Err(RuntimeFacadeError::Claw(ClawError::GovernanceStale { .. }))
    ));
    assert_eq!(facade.agent_tool_profile(agent_id).await.unwrap(), changed);
    assert_eq!(
        services
            .session_manager()
            .get_governance_proposal("runtime", &proposal.proposal_id)
            .await
            .unwrap()
            .unwrap(),
        approved
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn pending_ack_does_not_hold_single_execution_slot_or_repeat_tool() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.max_concurrent_runs = 1;
    config.runtime.resources.active_tasks = 1;
    config.runtime.resources.waiting_tasks = 0;
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open_profile(
        &config,
        vec![tool.clone()],
        provider.clone(),
        RuntimeProfile::EmbeddedAgent,
    )
    .await;
    let first_request = request(&facade, &services, "pending-ack-first").await;
    let first_call = call(TOOL, "first");
    let first = facade
        .start_tool(first_request.clone(), first_call.clone())
        .await
        .unwrap();
    wait_state(
        &facade,
        &first.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    let second_request = request(&facade, &services, "pending-ack-second").await;
    let second_call = call(TOOL, "second");
    let second = tokio::time::timeout(SETTLE, async {
        loop {
            match facade
                .start_tool(second_request.clone(), second_call.clone())
                .await
            {
                Err(
                    RuntimeFacadeError::Busy { .. }
                    | RuntimeFacadeError::Claw(ClawError::Busy { .. }),
                ) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => return result,
            }
        }
    })
    .await;
    let second_settled = if let Ok(Ok(accepted)) = &second {
        Some(
            tokio::time::timeout(SETTLE, async {
                loop {
                    let snapshot = facade.get_run_snapshot(&accepted.run_id).await?;
                    if snapshot.state.is_terminal() || snapshot.recovery_required {
                        return Ok::<_, RuntimeFacadeError>(snapshot);
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await,
        )
    } else {
        None
    };
    let pending = facade.get_run_snapshot(&first.run_id).await;
    // ACK only after the second run settles; ACK/write contention is a separate contract.
    let first_ack = facade.acknowledge(&first.run_id).await;
    let second_ack = if let (Ok(Ok(accepted)), Some(Ok(Ok(snapshot)))) = (&second, &second_settled)
        && snapshot.state == RunLifecycleState::CompletedPendingAck
    {
        Some(facade.acknowledge(&accepted.run_id).await)
    } else {
        None
    };
    let replay = facade.start_tool(first_request, first_call).await;
    let shutdown = facade.shutdown().await;
    let pending = pending.unwrap();
    assert_eq!(pending.state, RunLifecycleState::CompletedPendingAck);
    assert!(pending.ack_required);
    assert!(first_ack.is_ok(), "{first_ack:?}");
    assert!(matches!(second, Ok(Ok(_))), "{second:?}");
    assert!(
        matches!(&second_settled, Some(Ok(Ok(snapshot))) if snapshot.state == RunLifecycleState::CompletedPendingAck),
        "{second_settled:?}"
    );
    assert!(matches!(second_ack, Some(Ok(()))), "{second_ack:?}");
    assert!(shutdown.is_ok(), "{shutdown:?}");
    assert!(matches!(replay, Ok(accepted) if accepted.replay));
    assert_eq!(tool.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool.finished.load(Ordering::SeqCst), 2);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(facade.resource_snapshot().active, 0);
}

#[tokio::test]
async fn explicit_tool_keeps_its_result_and_ack_after_a_concurrent_history_edit() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let release = Arc::new(Semaphore::new(0));
    let tool = Arc::new(ProbeTool {
        hold: Some(release.clone()),
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "history-conflict").await;
    let original = call(TOOL, "actual");
    let accepted = facade
        .start_tool(request.clone(), original.clone())
        .await
        .unwrap();
    let entered = tokio::time::timeout(SETTLE, tool.entered.notified()).await;
    let edit = [claw_api::Message {
        role: claw_api::Role::User,
        content: "independent revision".into(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
    }];
    let saved = facade
        .save_session_messages(&request.thread_id, &edit)
        .await;
    release.add_permits(1);
    entered.unwrap();
    saved.unwrap();
    let snapshot = wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    assert!(
        snapshot
            .messages
            .iter()
            .any(|message| message.tool_call_id.as_ref() == Some(&original.id))
    );
    facade.acknowledge(&accepted.run_id).await.unwrap();
    let replay = facade.start_tool(request.clone(), original).await.unwrap();
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted.run_id);
    assert_eq!(
        facade
            .get_session(&request.thread_id)
            .await
            .unwrap()
            .unwrap()
            .messages,
        edit
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_uses_zero_provider_calls_and_original_owner() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "owner").await;
    let original = call(TOOL, "actual");
    let accepted = facade
        .start_tool(request.clone(), original.clone())
        .await
        .unwrap();
    let snapshot = wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    let checkpoint = services
        .checkpoint_manager()
        .load(&accepted.trace_id)
        .await
        .unwrap()
        .unwrap();
    let record = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.tool_call.as_ref(), Some(&original));
    assert_eq!(checkpoint.tool_call.as_ref(), Some(&original));
    let context = tool.contexts.lock().unwrap()[0].clone();
    let child = format!("agent:{}:tool:{}", accepted.trace_id, original.id);
    assert_eq!(accepted.run_id, format!("agent:{}", accepted.trace_id));
    assert_eq!(context.trace_id, accepted.trace_id);
    assert_eq!(context.run_id.as_deref(), Some(child.as_str()));
    assert_eq!(
        context.snapshot_fingerprint.as_ref(),
        Some(&request.snapshot_fingerprint)
    );
    assert!(context.action_fingerprint.is_some());
    let (graph, action) = read_graph(&config, &child).await;
    let owner = graph.owner.unwrap();
    assert_eq!(
        (
            owner.namespace.as_str(),
            owner.thread_id.as_str(),
            owner.request_id.as_str(),
            owner.trace_id.as_str()
        ),
        (
            "runtime",
            request.thread_id.as_str(),
            request.request_id.as_str(),
            accepted.trace_id.as_str()
        )
    );
    let GraphOutcome::Completed(result) = facade.tool_outcome(&accepted.run_id).await.unwrap()
    else {
        panic!("actual result required");
    };
    assert_eq!(result.state, ExecutionState::Succeeded);
    assert_eq!(Some(&result.output), action.output.as_ref());
    assert_eq!(result.metrics, action.result_metadata.unwrap().metrics);
    assert!(result.metrics.output_bytes > 0);
    assert!(
        checkpoint
            .messages
            .iter()
            .any(|message| message.role == claw_api::Role::Tool
                && message.tool_call_id.as_deref() == Some(original.id.as_str()))
    );
    assert!(
        snapshot
            .messages
            .iter()
            .any(|message| message.role == claw_api::Role::Assistant
                && message.content.text_projection() == result.output.text_projection())
    );
    let budget = record.budget.unwrap();
    assert_eq!(budget.usage.provider_calls, 0);
    assert_eq!(budget.usage.tool_calls, 1);
    assert_eq!(budget.limits, config.runtime.resources);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    facade.acknowledge(&accepted.run_id).await.unwrap();
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_replay_and_ack_do_not_repeat_io() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "replay").await;
    let original = call(TOOL, "actual");
    let (first, replay) = tokio::join!(
        facade.start_tool(request.clone(), original.clone()),
        facade.start_tool(request.clone(), original.clone())
    );
    let first = first.unwrap();
    let replay = replay.unwrap();
    assert_eq!(first.run_id, replay.run_id);
    assert_ne!(first.replay, replay.replay);
    wait_state(
        &facade,
        &first.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    let result = facade.tool_outcome(&first.run_id).await.unwrap();
    let replay = facade
        .start_tool(request.clone(), original.clone())
        .await
        .unwrap();
    assert!(replay.replay);
    assert_eq!(replay.run_id, first.run_id);
    facade.shutdown().await.unwrap();
    drop(facade);
    drop(services);
    let (_, reopened) = open(&config, vec![tool.clone()], provider.clone()).await;
    let replay = reopened
        .start_tool(request.clone(), original.clone())
        .await
        .unwrap();
    assert!(replay.replay);
    assert_eq!(replay.run_id, first.run_id);
    let recovered = reopened.tool_outcome(&first.run_id).await.unwrap();
    let (GraphOutcome::Completed(before), GraphOutcome::Completed(after)) = (result, recovered)
    else {
        panic!("actual measurements must survive restart");
    };
    assert_eq!(before.output, after.output);
    assert_eq!(before.metrics, after.metrics);
    reopened.acknowledge(&first.run_id).await.unwrap();
    let replay = reopened.start_tool(request, original).await.unwrap();
    assert!(replay.replay);
    assert_eq!(replay.run_id, first.run_id);
    assert!(
        reopened.tool_outcome(&first.run_id).await.is_err(),
        "ACK permits result compaction"
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_changed_payload_conflicts_after_ack() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config(root.path()), vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "conflict").await;
    let original = call(TOOL, "actual");
    let accepted = facade
        .start_tool(request.clone(), original.clone())
        .await
        .unwrap();
    wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    for acknowledged in [false, true] {
        if acknowledged {
            facade.acknowledge(&accepted.run_id).await.unwrap();
        }
        let mut changed_id = original.clone();
        changed_id.id = "changed-action".into();
        let mut changed_name = original.clone();
        changed_name.function.name = "file".into();
        changed_name.function.arguments = json!({"action":"read","path":"Cargo.toml"}).to_string();
        for changed in [call(TOOL, "changed"), changed_id, changed_name] {
            assert!(matches!(
                facade.start_tool(request.clone(), changed).await,
                Err(RuntimeFacadeError::Claw(
                    ClawError::IdempotencyConflict { .. }
                ))
            ));
        }
        let mut changed_text = request.clone();
        changed_text.user_message = "different task".into();
        assert!(matches!(
            facade.start_tool(changed_text, original.clone()).await,
            Err(RuntimeFacadeError::Claw(
                ClawError::IdempotencyConflict { .. }
            ))
        ));
    }
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_image_keeps_call_identity_through_provider_ack_and_restart_without_recapture() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.context_window = 16_384;
    config.agent.max_tokens = 512;
    let mut image =
        claw_api::media::decode_image_base64("image/png", INPUT_PNG, 256 * 1024).unwrap();
    // The original PNG plus bounded padding exercises managed file storage.
    image.resize(80 * 1024, 0);
    let image = Arc::new(image);
    let tool = Arc::new(RecordedImageTool {
        data: image.clone(),
        calls: AtomicUsize::new(0),
    });
    let provider = Arc::new(ToolImageProvider {
        data: image.clone(),
        calls: AtomicUsize::new(0),
    });
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let mut original = request(&facade, &services, "tool-image-lifecycle").await;
    original.user_message = "Capture one frame and inspect its tool result".into();
    let accepted = facade.start(original.clone()).await.unwrap();
    let terminal = wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    assert!(terminal.messages.iter().any(|message| {
        message.role == claw_api::Role::Assistant
            && message.content.text_projection() == "observed original frame"
    }));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    let saved_reference = |messages: &[claw_api::Message]| {
        let message = messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some(IMAGE_CALL))
            .expect("history must retain the original tool result");
        assert_eq!(message.role, claw_api::Role::Tool);
        let claw_api::MessageContent::Tool(output) = &message.content else {
            panic!("durable tool history lost structured output");
        };
        assert!(!output.is_error);
        let [ToolContent::Text { text }, ToolContent::Media { reference }] =
            output.content.as_slice()
        else {
            panic!("durable history must contain a media reference, not image bytes");
        };
        assert_eq!(text, "captured original frame");
        assert_eq!(reference.mime_type, "image/png");
        assert_eq!(reference.length, image.len() as u64);
        assert!(serde_json::to_vec(messages).unwrap().len() < 16 * 1024);
        reference.clone()
    };
    let history = services
        .session_manager()
        .get(&original.thread_id)
        .await
        .unwrap()
        .unwrap();
    let reference = saved_reference(&history.messages);
    let (_, action) = read_graph(
        &config,
        &format!("agent:{}:tool:{IMAGE_CALL}", accepted.trace_id),
    )
    .await;
    assert_eq!(action.phase, claw_runtime::ToolActionPhase::Committed);
    assert_eq!(action.action_id, IMAGE_CALL);
    assert_eq!(action.tool_name, IMAGE_TOOL);
    assert!(
        matches!(action.output.as_ref().map(|output| output.content.as_slice()),
        Some([ToolContent::Text { .. }, ToolContent::Media { reference: stored }])
            if stored == &reference)
    );
    let media_file = config
        .workspace
        .memory_dir
        .join("media")
        .join(format!("{}.bin", reference.id));
    assert_eq!(std::fs::read(&media_file).unwrap(), *image);
    facade.acknowledge(&accepted.run_id).await.unwrap();
    wait_state(&facade, &accepted.run_id, RunLifecycleState::Completed).await;
    let replay = facade.start(original.clone()).await.unwrap();
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted.run_id);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    facade.shutdown().await.unwrap();
    drop(facade);
    services.shutdown().await.unwrap();
    drop(services);

    let (services, reopened) = open(&config, vec![tool.clone()], provider.clone()).await;
    let replay = reopened.start(original.clone()).await.unwrap();
    assert!(replay.replay);
    assert_eq!(replay.run_id, accepted.run_id);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    let history = services
        .session_manager()
        .get(&original.thread_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_reference(&history.messages), reference);
    assert_eq!(std::fs::read(&media_file).unwrap(), *image);

    // Inject file loss/damage only after a real tool result was committed,
    // acknowledged, and reopened. No handcrafted history or MediaRef is used.
    for (case, code) in [("missing", "io"), ("corrupt", "serialization")] {
        if case == "missing" {
            std::fs::remove_file(&media_file).unwrap();
        } else {
            let mut damaged = image.as_ref().clone();
            *damaged.last_mut().unwrap() ^= 1;
            std::fs::write(&media_file, damaged).unwrap();
        }
        let mut rejected = original.clone();
        rejected.request_id = format!("tool-image-{case}-after-restart");
        rejected.user_message = "Inspect the saved observation without recapturing".into();
        let rejected_run = reopened.start(rejected.clone()).await.unwrap();
        let failed = wait_state(&reopened, &rejected_run.run_id, RunLifecycleState::Failed).await;
        std::fs::write(&media_file, image.as_ref()).unwrap();
        assert_eq!(
            failed.error.as_ref().unwrap().code,
            code,
            "{case}: {failed:?}"
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2, "{case}");
        assert_eq!(tool.calls.load(Ordering::SeqCst), 1, "{case}");
        let stored = services
            .session_manager()
            .get_request_by_run("runtime", &rejected_run.run_id)
            .await
            .unwrap()
            .unwrap();
        let usage = stored.budget.unwrap().usage;
        assert_eq!(usage.provider_calls, 0, "{case}");
        assert_eq!(usage.tool_calls, 0, "{case}");
        let replay = reopened.start(rejected).await.unwrap();
        assert!(
            replay.replay,
            "{case}: restored files do not rerun a failed request"
        );
        assert_eq!(replay.run_id, rejected_run.run_id);
        wait_state(&reopened, &replay.run_id, RunLifecycleState::Failed).await;
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2, "{case}");
        assert_eq!(tool.calls.load(Ordering::SeqCst), 1, "{case}");
    }

    let mut follow_up = original;
    follow_up.request_id = "tool-image-after-restart".into();
    follow_up.user_message = "Describe the saved observation without capturing again".into();
    let later = reopened.start(follow_up).await.unwrap();
    wait_state(
        &reopened,
        &later.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    reopened.acknowledge(&later.run_id).await.unwrap();
    let history = services
        .session_manager()
        .get(&replay.thread_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_reference(&history.messages), reference);
    reopened.shutdown().await.unwrap();
    services.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_media_digest_rejects_changed_arguments() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config(root.path()), vec![tool.clone()], provider.clone()).await;
    let mut request = request(&facade, &services, "media").await;
    request.input_parts = vec![ContentPart::ImageBase64 {
        media_type: "image/png".into(), data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2uoAAAAASUVORK5CYII=".into(), detail: None,
    }];
    let accepted = facade
        .start_tool(request.clone(), call(TOOL, "original"))
        .await
        .unwrap();
    wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    let record = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        record.input_parts.as_slice(),
        [ContentPart::ImageRef { .. }]
    ));
    for acknowledged in [false, true] {
        if acknowledged {
            facade.acknowledge(&accepted.run_id).await.unwrap();
        }
        assert!(matches!(
            facade
                .start_tool(request.clone(), call(TOOL, "changed"))
                .await,
            Err(RuntimeFacadeError::Claw(
                ClawError::IdempotencyConflict { .. }
            ))
        ));
        assert!(
            facade
                .start_tool(request.clone(), call(TOOL, "original"))
                .await
                .unwrap()
                .replay
        );
    }
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_confirmation_resumes_original_child_once() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool {
        confirmation: true,
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config(root.path()), vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "confirm").await;
    let original = call(TOOL, "original");
    let accepted = facade.start_tool(request, original.clone()).await.unwrap();
    let pending = wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::WaitingConfirmation,
    )
    .await
    .pending_action
    .unwrap();
    let child = format!("agent:{}:tool:{}", accepted.trace_id, original.id);
    assert_eq!(pending.run_id, child);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    disable_tool(&facade, &accepted.agent_id, TOOL).await;
    let (first, duplicate) = tokio::join!(
        facade.resume(&accepted.run_id, true),
        facade.resume(&accepted.run_id, true)
    );
    assert_ne!(first.is_ok(), duplicate.is_ok());
    wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    assert_eq!(
        tool.contexts.lock().unwrap()[0].run_id.as_ref(),
        Some(&child)
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.acknowledge(&accepted.run_id).await.unwrap();
    assert!(facade.resume(&accepted.run_id, true).await.is_err());
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn confirmation_rejects_changed_bound_arguments_before_leaf_dispatch() {
    let mut violations = Vec::new();
    for mode in ["explicit", "skill_input", "skill_prior_result"] {
        for altered in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut config = config(root.path());
            let provider = Arc::new(NoProvider::default());
            let tool = Arc::new(ProbeTool {
                confirmation: true,
                ..ProbeTool::new()
            });
            let prior = Arc::new(ProbeTool {
                name: "prior_probe",
                ..ProbeTool::new()
            });
            if mode != "explicit" {
                let directory = root.path().join("skills/boundary");
                std::fs::create_dir_all(&directory).unwrap();
                let first = if mode == "skill_prior_result" {
                    "    - action: prior_probe\n      args:\n        value: { from: input, name: value }\n"
                } else {
                    ""
                };
                let binding = if mode == "skill_prior_result" {
                    "{ from: step_field, step: 0, pointer: /value }"
                } else {
                    "{ from: input, name: value }"
                };
                std::fs::write(directory.join("SKILL.md"), format!(
                "---\nname: boundary\ndescription: bind the original arguments\nallowed_tools: [explicit_probe, prior_probe]\ninput_schema:\n  type: object\n  properties:\n    value: {{ type: string }}\n  required: [value]\n  additionalProperties: false\nexecution:\n  steps:\n{first}    - action: explicit_probe\n      args:\n        value: {binding}\n---\nRun the fixed steps.\n"
            )).unwrap();
                config
                    .extensions
                    .skills
                    .push(claw_config::SkillSourceConfig {
                        path: directory,
                        required: true,
                        timeout_ms: None,
                    });
            }
            let tools: Vec<Arc<dyn Tool>> = vec![tool.clone(), prior.clone()];
            let (services, facade) = open(&config, tools.clone(), provider.clone()).await;
            let mut request = request(&facade, &services, mode).await;
            let accepted = if mode == "explicit" {
                facade
                    .start_tool(request, call(TOOL, "original"))
                    .await
                    .unwrap()
            } else {
                request.skill_invocations = Some(vec![claw_api::SkillInvocation {
                    skill: "boundary".into(),
                    arguments: json!({"value":"original"}),
                }]);
                facade.start(request).await.unwrap()
            };
            let pending = wait_state(
                &facade,
                &accepted.run_id,
                RunLifecycleState::WaitingConfirmation,
            )
            .await
            .pending_action
            .unwrap();
            let saved_budget = services
                .session_manager()
                .get_request_by_run("runtime", &accepted.run_id)
                .await
                .unwrap()
                .unwrap()
                .budget
                .unwrap();
            facade.shutdown().await.unwrap();
            drop(facade);
            drop(services);

            let database = config.workspace.memory_dir.join("graph-checkpoints.db");
            let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
            let mut db = sqlx::SqliteConnection::connect(&url).await.unwrap();
            let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
                .bind(&pending.run_id)
                .fetch_one(&mut db)
                .await
                .unwrap();
            let mut child: Value = serde_json::from_slice(&data).unwrap();
            if altered {
                child["state"]["action"]["arguments"]["value"] = json!("changed");
                sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
                    .bind(serde_json::to_vec(&child).unwrap())
                    .bind(&pending.run_id)
                    .execute(&mut db)
                    .await
                    .unwrap();
            }
            let actions: Vec<Vec<u8>> =
                sqlx::query_scalar("SELECT data FROM tool_actions ORDER BY run_id")
                    .fetch_all(&mut db)
                    .await
                    .unwrap();
            for action in actions {
                let action: ToolActionRecord = serde_json::from_slice(&action).unwrap();
                let graph_data: Vec<u8> =
                    sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
                        .bind(&action.run_id)
                        .fetch_one(&mut db)
                        .await
                        .unwrap();
                let graph: GraphCheckpoint = serde_json::from_slice(&graph_data).unwrap();
                eprintln!(
                    "restart_action {mode} altered={altered}: {} {} {:?}, node={:?}, ledger_budget={:?}, graph_budget={:?}, error={:?}, interrupt={:?}",
                    action.run_id,
                    action.tool_name,
                    action.phase,
                    graph.current_node,
                    saved_budget.usage,
                    graph.state.budget.as_ref().map(|budget| budget.usage),
                    action.error,
                    graph.interrupt
                );
                if action.tool_name == "skill_run"
                    && saved_budget.usage.tool_calls
                        < graph.state.budget.as_ref().unwrap().usage.tool_calls
                {
                    violations.push(format!(
                        "{mode}: waiting confirmation lost consumed tool budget"
                    ));
                }
            }
            db.close().await.unwrap();

            let (_, reopened) = open(&config, tools, provider.clone()).await;
            let before_resume = reopened.get_run_snapshot(&accepted.run_id).await.unwrap();
            let resumed = reopened.resume(&accepted.run_id, true).await;
            if resumed.is_ok() {
                tokio::time::timeout(SETTLE, async {
                    loop {
                        let state = reopened
                            .get_run_snapshot(&accepted.run_id)
                            .await
                            .unwrap()
                            .state;
                        if state.is_terminal()
                            || state == RunLifecycleState::CompletedPendingAck
                            || state == RunLifecycleState::RecoveryRequired
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("confirmation must settle within the original bounded window");
            }
            let after_resume = reopened.get_run_snapshot(&accepted.run_id).await.unwrap();
            if after_resume.state == RunLifecycleState::CompletedPendingAck {
                reopened.acknowledge(&accepted.run_id).await.unwrap();
            }
            reopened.shutdown().await.unwrap();
            let arguments = tool.arguments.lock().unwrap().clone();
            let calls = tool.calls.load(Ordering::SeqCst);
            eprintln!(
                "confirmation_bound_arguments {mode} altered={altered}: calls={calls}, arguments={arguments:?}, resume={resumed:?}, before={:?}, after={:?}, pending={:?}",
                before_resume.state, after_resume.state, after_resume.pending_action
            );
            assert_eq!(provider.0.load(Ordering::SeqCst), 0, "{mode}");
            assert_eq!(
                prior.calls.load(Ordering::SeqCst),
                usize::from(mode == "skill_prior_result"),
                "prior results must replay without another observation"
            );
            if altered {
                if calls != 0
                    || after_resume.state != RunLifecycleState::RecoveryRequired
                    || after_resume
                        .pending_action
                        .as_ref()
                        .is_none_or(|action| action.run_id != pending.run_id)
                {
                    violations.push(format!("{mode}: changed arguments dispatched or did not require recovery: calls={calls}, state={:?}", after_resume.state));
                }
            } else if before_resume.state != RunLifecycleState::WaitingConfirmation
                || resumed.is_err()
                || after_resume.state != RunLifecycleState::CompletedPendingAck
                || calls != 1
                || arguments.as_slice() != [json!({"value":"original"})]
                || tool.contexts.lock().unwrap()[0].run_id.as_deref()
                    != Some(pending.run_id.as_str())
            {
                violations.push(format!("{mode}: original confirmation failed: calls={calls}, state={:?}, arguments={arguments:?}", after_resume.state));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "confirmation did not preserve original arguments and continuation: {violations:?}"
    );
}

#[tokio::test]
async fn explicit_tool_rejection_performs_no_leaf_io() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool {
        confirmation: true,
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config(root.path()), vec![tool.clone()], provider.clone()).await;
    let accepted = facade
        .start_tool(
            request(&facade, &services, "reject").await,
            call(TOOL, "original"),
        )
        .await
        .unwrap();
    wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::WaitingConfirmation,
    )
    .await;
    facade.resume(&accepted.run_id, false).await.unwrap();
    wait_state(&facade, &accepted.run_id, RunLifecycleState::Cancelled).await;
    assert!(matches!(
        facade.tool_outcome(&accepted.run_id).await.unwrap(),
        GraphOutcome::Cancelled
    ));
    assert!(facade.resume(&accepted.run_id, true).await.is_err());
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_invalid_requests_never_claim_or_execute() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config(root.path()), vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "invalid").await;
    let mut non_object = call(TOOL, "valid");
    non_object.function.arguments = "[]".into();
    let mut invalid = call(TOOL, "valid");
    invalid.function.arguments = "{\"value\":7}".into();
    let mut malformed = call(TOOL, "valid");
    malformed.function.arguments = "{".into();
    let mut unbounded = call(TOOL, "valid");
    unbounded.id = "x".repeat(257);
    let mut oversized = call(TOOL, "valid");
    oversized.function.arguments = json!({"value":"x".repeat(256 * 1024)}).to_string();
    for rejected in [
        call("missing-tool", "valid"),
        non_object,
        invalid,
        malformed,
        unbounded,
        oversized,
    ] {
        assert!(facade.start_tool(request.clone(), rejected).await.is_err());
    }
    let mut mixed = request.clone();
    mixed.skill_invocations = Some(vec![claw_api::SkillInvocation {
        skill: "microduck-health".into(),
        arguments: json!({}),
    }]);
    assert!(facade.start_tool(mixed, call(TOOL, "valid")).await.is_err());
    let mut unknown_snapshot = request.clone();
    unknown_snapshot.snapshot_fingerprint = "0".repeat(64);
    assert!(
        facade
            .start_tool(unknown_snapshot, call(TOOL, "valid"))
            .await
            .is_err()
    );
    disable_tool(&facade, "default-agent", TOOL).await;
    assert!(
        facade
            .start_tool(request.clone(), call(TOOL, "valid"))
            .await
            .is_err()
    );
    assert!(
        services
            .session_manager()
            .get_request("runtime", &request.thread_id, &request.request_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn chat_admission_rejections_do_not_create_durable_requests() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let original = request(&facade, &services, "chat-rejection").await;
    let mut empty = original.clone();
    empty.user_message.clear();
    let mut oversized = original.clone();
    oversized.user_message = "中".repeat(config.runtime.resources.max_item_bytes / 3 + 1);
    let mut file = original.clone();
    file.input_parts.push(ContentPart::FileText {
        name: "notes.txt".into(),
        media_type: "text/plain".into(),
        text: "x".repeat(config.runtime.resources.max_item_bytes),
    });
    let mut escaped = original.clone();
    escaped.input_parts.push(ContentPart::Text {
        text: "\n\"\\".repeat(config.runtime.resources.max_item_bytes / 4),
    });
    let mut snapshot = original.clone();
    snapshot.snapshot_fingerprint = "0".repeat(64);
    for rejected in [empty, oversized, file, escaped, snapshot] {
        let legacy = facade.start(rejected.clone()).await.unwrap_err();
        let failure = facade.start_with_admission(rejected).await.unwrap_err();
        assert!(failure.request_not_admitted, "{failure:?}");
        assert_eq!(
            failure.error.runtime_error_info(),
            legacy.runtime_error_info()
        );
        assert!(
            services
                .session_manager()
                .get_request("runtime", &original.thread_id, &original.request_id,)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    let accepted = facade
        .start_tool(original, call(TOOL, "after rejection"))
        .await
        .unwrap();
    wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    facade.acknowledge(&accepted.run_id).await.unwrap();
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn accepted_failed_chat_input_survives_restarts_without_reexecution() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.context_window = 16_384;
    config.agent.max_tokens = 512;
    let provider = Arc::new(NoProvider(AtomicUsize::new(0), true));
    let tool = Arc::new(ProbeTool::new());
    let (mut services, mut facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let mut original = request(&facade, &services, "failed-chat-input").await;
    original.user_message = format!("你好🙂\n\"{}", "original ".repeat(20_000));
    original.input_parts = vec![
        ContentPart::FileText {
            name: "事实.txt".into(),
            media_type: "text/plain".into(),
            text: "原始\n\"事实".into(),
        },
        ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: INPUT_PNG.into(),
            detail: Some(claw_api::ImageDetail::Low),
        },
    ];
    let accepted = facade.start(original.clone()).await.unwrap();
    let failed = wait_state(&facade, &accepted.run_id, RunLifecycleState::Failed).await;
    assert_eq!(failed.error.as_ref().unwrap().code, "context", "{failed:?}");
    let record = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        record.input_parts[1],
        ContentPart::ImageRef { .. }
    ));
    assert_eq!(record.budget.as_ref().unwrap().usage.provider_calls, 0);
    assert_eq!(record.budget.as_ref().unwrap().usage.tool_calls, 0);
    for reopen in 0..=2 {
        if reopen > 0 {
            facade.shutdown().await.unwrap();
            drop(facade);
            drop(services);
            (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
        }
        let input = facade
            .get_failed_run_input(&original.thread_id, &accepted.run_id)
            .await
            .unwrap();
        assert_eq!(input.thread_id, original.thread_id);
        assert_eq!(input.request_id, original.request_id);
        assert_eq!(input.run_id, accepted.run_id);
        assert_eq!(input.user_message, original.user_message);
        assert_eq!(input.input_parts, original.input_parts);
        assert_eq!(
            facade
                .get_latest_run_snapshot(&original.thread_id)
                .await
                .unwrap()
                .unwrap()
                .run_id,
            accepted.run_id
        );
        let replay = facade.start(original.clone()).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, accepted.run_id);
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    }
    assert!(matches!(
        facade
            .get_failed_run_input("wrong-thread", &accepted.run_id)
            .await,
        Err(RuntimeFacadeError::Claw(ClawError::PermissionDenied(_)))
    ));
    assert!(matches!(
        facade
            .get_failed_run_input(&original.thread_id, "missing-run")
            .await,
        Err(RuntimeFacadeError::RunNotFound(_))
    ));
    let mut edited = original.clone();
    edited.user_message = "edited request".into();
    edited.input_parts.clear();
    assert!(matches!(
        facade.start(edited.clone()).await,
        Err(RuntimeFacadeError::Claw(
            ClawError::IdempotencyConflict { .. }
        ))
    ));
    edited.request_id = "edited-failed-chat-input".into();
    let newer = facade
        .start_tool(edited, call(TOOL, "new independent request"))
        .await
        .unwrap();
    assert_ne!(newer.run_id, accepted.run_id);
    wait_state(
        &facade,
        &newer.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    assert!(
        facade
            .get_failed_run_input(&original.thread_id, &newer.run_id)
            .await
            .is_err()
    );
    facade.acknowledge(&newer.run_id).await.unwrap();
    let latest = facade
        .get_latest_run_snapshot(&original.thread_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.run_id, newer.run_id);
    assert_eq!(latest.state, RunLifecycleState::Completed);
    assert!(
        facade
            .get_latest_run_snapshot("empty-thread")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_chat_input_readback_checks_media_owner_integrity_and_encoded_limit() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.context_window = 16_384;
    config.agent.max_tokens = 512;
    let provider = Arc::new(NoProvider(AtomicUsize::new(0), true));
    let tool = Arc::new(ProbeTool::new());
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let mut original = request(&facade, &services, "failed-file-media").await;
    original.user_message = "input ".repeat(17_000);
    let mut image =
        claw_api::media::decode_image_base64("image/png", INPUT_PNG, 256 * 1024).unwrap();
    // A valid PNG with bounded padding exercises the file-backed storage path.
    image.resize(100 * 1024, 0);
    original.input_parts = vec![ContentPart::ImageBase64 {
        media_type: "image/png".into(),
        data: claw_api::media::encode_image_base64(&image),
        detail: None,
    }];
    let accepted = facade.start(original.clone()).await.unwrap();
    let failed = wait_state(&facade, &accepted.run_id, RunLifecycleState::Failed).await;
    assert_eq!(failed.error.as_ref().unwrap().code, "context", "{failed:?}");
    let stored = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    let ContentPart::ImageRef { reference, .. } = &stored.input_parts[0] else {
        panic!("input must persist a real media reference")
    };
    let media_path = config
        .workspace
        .memory_dir
        .join("media")
        .join(format!("{}.bin", reference.id));
    assert_eq!(std::fs::read(&media_path).unwrap(), image);
    let mut connection = sqlx::SqliteConnection::connect(&format!(
        "sqlite://{}",
        config
            .workspace
            .memory_dir
            .join("graph-checkpoints.db")
            .display()
    ))
    .await
    .unwrap();
    for (update, value) in [
        (
            "UPDATE media_objects SET namespace = ? WHERE id = ?",
            "runtime",
        ),
        (
            "UPDATE media_objects SET thread_id = ? WHERE id = ?",
            original.thread_id.as_str(),
        ),
        (
            "UPDATE media_objects SET request_id = ? WHERE id = ?",
            original.request_id.as_str(),
        ),
        (
            "UPDATE media_objects SET trace_id = ? WHERE id = ?",
            accepted.trace_id.as_str(),
        ),
        (
            "UPDATE media_objects SET action_id = ? WHERE id = ?",
            "input:0",
        ),
        (
            "UPDATE media_objects SET source = ? WHERE id = ?",
            "user-input",
        ),
    ] {
        sqlx::query(update)
            .bind("wrong-owner")
            .bind(&reference.id)
            .execute(&mut connection)
            .await
            .unwrap();
        let rejected = facade
            .get_failed_run_input(&original.thread_id, &accepted.run_id)
            .await;
        sqlx::query(update)
            .bind(value)
            .bind(&reference.id)
            .execute(&mut connection)
            .await
            .unwrap();
        assert!(
            matches!(
                rejected,
                Err(RuntimeFacadeError::Claw(ClawError::PermissionDenied(_)))
            ),
            "{update}: {rejected:?}"
        );
    }
    sqlx::query("UPDATE media_objects SET pending_delete = 1 WHERE id = ?")
        .bind(&reference.id)
        .execute(&mut connection)
        .await
        .unwrap();
    let retired = facade
        .get_failed_run_input(&original.thread_id, &accepted.run_id)
        .await;
    sqlx::query("UPDATE media_objects SET pending_delete = 0 WHERE id = ?")
        .bind(&reference.id)
        .execute(&mut connection)
        .await
        .unwrap();
    assert!(matches!(
        retired,
        Err(RuntimeFacadeError::Claw(ClawError::PermissionDenied(_)))
    ));
    connection.close().await.unwrap();
    let mut damaged = image.clone();
    damaged[100] ^= 1;
    std::fs::write(&media_path, &damaged).unwrap();
    let corrupt = facade
        .get_failed_run_input(&original.thread_id, &accepted.run_id)
        .await;
    std::fs::write(&media_path, &image).unwrap();
    assert!(matches!(
        corrupt,
        Err(RuntimeFacadeError::Claw(ClawError::Serialization(_)))
    ));
    std::fs::remove_file(&media_path).unwrap();
    let missing = facade
        .get_failed_run_input(&original.thread_id, &accepted.run_id)
        .await;
    std::fs::write(&media_path, &image).unwrap();
    assert!(matches!(
        missing,
        Err(RuntimeFacadeError::Claw(ClawError::Io(_)))
    ));
    assert_eq!(
        facade
            .get_failed_run_input(&original.thread_id, &accepted.run_id)
            .await
            .unwrap()
            .input_parts,
        original.input_parts
    );
    facade.shutdown().await.unwrap();
    drop(facade);
    drop(services);
    config.runtime.resources.max_item_bytes = 128 * 1024;
    let (_, reopened) = open(&config, vec![tool.clone()], provider.clone()).await;
    // The complete Base64 reply exceeds the new host limit. A missing file must
    // not be read first, and the source request must remain unchanged.
    std::fs::remove_file(&media_path).unwrap();
    let overflow = reopened
        .get_failed_run_input(&original.thread_id, &accepted.run_id)
        .await;
    std::fs::write(&media_path, &image).unwrap();
    assert!(
        matches!(
            overflow,
            Err(RuntimeFacadeError::Claw(ClawError::ResourceLimit(_)))
        ),
        "{overflow:?}"
    );
    assert_eq!(
        reopened
            .get_run_snapshot(&accepted.run_id)
            .await
            .unwrap()
            .state,
        RunLifecycleState::Failed
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_missing_physical_identity_performs_no_io() {
    let root = tempfile::tempdir().unwrap();
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool {
        device: true,
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config(root.path()), vec![tool.clone()], provider.clone()).await;
    let request = request(&facade, &services, "unbound").await;
    assert!(matches!(
        facade
            .start_tool(request.clone(), call(TOOL, "valid"))
            .await,
        Err(RuntimeFacadeError::Claw(ClawError::PermissionDenied(_)))
    ));
    assert!(
        services
            .session_manager()
            .get_request("runtime", &request.thread_id, &request.request_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_tool_missing_context_never_falls_back_to_provider() {
    for missing in ["budget", "checkpoint tool", "pending action", "graph owner"] {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path());
        let provider = Arc::new(NoProvider::default());
        let tool = Arc::new(ProbeTool {
            confirmation: true,
            ..ProbeTool::new()
        });
        let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
        let accepted = facade
            .start_tool(
                request(&facade, &services, "lost-context").await,
                call(TOOL, "original"),
            )
            .await
            .unwrap();
        wait_state(
            &facade,
            &accepted.run_id,
            RunLifecycleState::WaitingConfirmation,
        )
        .await;
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        let database = if matches!(missing, "budget" | "graph owner") {
            config.memory.path.clone()
        } else {
            config.workspace.memory_dir.join("graph-checkpoints.db")
        };
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let mut db = sqlx::SqliteConnection::connect(&url).await.unwrap();
        if missing == "budget" {
            sqlx::query("UPDATE runtime_requests SET budget_json = NULL WHERE run_id = ?")
                .bind(&accepted.run_id)
                .execute(&mut db)
                .await
                .unwrap();
        } else if missing == "graph owner" {
            sqlx::query("UPDATE runtime_requests SET graph_gc = 0 WHERE run_id = ?")
                .bind(&accepted.run_id)
                .execute(&mut db)
                .await
                .unwrap();
        } else {
            let data: Vec<u8> =
                sqlx::query_scalar("SELECT data FROM checkpoints WHERE trace_id = ?")
                    .bind(&accepted.trace_id)
                    .fetch_one(&mut db)
                    .await
                    .unwrap();
            let mut checkpoint: Value = serde_json::from_slice(&data).unwrap();
            if missing == "checkpoint tool" {
                checkpoint.as_object_mut().unwrap().remove("tool_call");
            } else {
                checkpoint["pending_tool_calls"] = json!([]);
            }
            sqlx::query("UPDATE checkpoints SET data = ? WHERE trace_id = ?")
                .bind(serde_json::to_vec(&checkpoint).unwrap())
                .bind(&accepted.trace_id)
                .execute(&mut db)
                .await
                .unwrap();
        }
        db.close().await.unwrap();
        if missing == "graph owner" {
            let error = RuntimeServices::start_with_tools(
                &config,
                RuntimeProfile::PcAgent,
                vec![tool.clone()],
            )
            .await
            .err()
            .expect("startup must refuse an unowned existing request");
            assert!(
                error
                    .to_string()
                    .contains("requests owned by another graph database"),
                "{error}"
            );
            assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
            assert_eq!(provider.0.load(Ordering::SeqCst), 0);
            continue;
        }
        let (_, reopened) = open(&config, vec![tool.clone()], provider.clone()).await;
        let error = reopened
            .resume(&accepted.run_id, true)
            .await
            .expect_err(missing);
        assert!(
            matches!(
                error,
                RuntimeFacadeError::Claw(ClawError::ContextRecoveryRequired { .. })
            ),
            "{missing}: {error:?}"
        );
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0, "{missing}");
        assert_eq!(provider.0.load(Ordering::SeqCst), 0, "{missing}");
        reopened.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn explicit_tool_shutdown_retains_real_work_until_settlement() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.max_concurrent_runs = 1;
    config.runtime.resources.waiting_tasks = 0;
    let provider = Arc::new(NoProvider::default());
    let release = Arc::new(Semaphore::new(0));
    let tool = Arc::new(ProbeTool {
        hold: Some(release.clone()),
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let accepted = facade
        .start_tool(
            request(&facade, &services, "shutdown").await,
            call(TOOL, "actual"),
        )
        .await
        .unwrap();
    let entered = tokio::time::timeout(SETTLE, tool.entered.notified()).await;
    assert!(
        facade
            .get_failed_run_input("tools-shutdown", &accepted.run_id)
            .await
            .is_err()
    );
    let before = facade.resource_snapshot();
    let closing = {
        let facade = facade.clone();
        tokio::spawn(async move { facade.shutdown().await })
    };
    tokio::time::sleep(Duration::from_millis(40)).await;
    let returned_early = closing.is_finished();
    let active_during_close = facade.resource_snapshot().active;
    let finished_early = tool.finished.load(Ordering::SeqCst);
    release.add_permits(1);
    let closed = tokio::time::timeout(SETTLE, closing)
        .await
        .unwrap()
        .unwrap();
    assert!(entered.is_ok());
    assert_eq!(before.active, 1);
    assert!(
        !returned_early,
        "shutdown must keep the live leaf's admission"
    );
    assert_eq!(active_during_close, 1);
    assert_eq!(finished_early, 0);
    closed.unwrap();
    assert_eq!(tool.finished.load(Ordering::SeqCst), 1);
    assert_eq!(facade.resource_snapshot().active, 0);
    assert_eq!(facade.stop_resource_snapshot().active, 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert!(accepted.run_id.starts_with("agent:"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn embedded_single_slot_rejects_burst_before_claim_and_releases_after_ack() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.max_concurrent_runs = 1;
    config.runtime.resources.active_tasks = 1;
    config.runtime.resources.waiting_tasks = 0;
    let provider = Arc::new(NoProvider::default());
    let release = Arc::new(Semaphore::new(0));
    let tool = Arc::new(ProbeTool {
        hold: Some(release.clone()),
        ..ProbeTool::new()
    });
    let (services, facade) = open_profile(
        &config,
        vec![tool.clone()],
        provider.clone(),
        RuntimeProfile::EmbeddedAgent,
    )
    .await;
    let barrier = Arc::new(Barrier::new(4));
    let mut callers = tokio::task::JoinSet::new();
    for index in 0..4 {
        let request = request(&facade, &services, &format!("burst-{index}")).await;
        let facade = facade.clone();
        let barrier = barrier.clone();
        callers.spawn(async move {
            barrier.wait().await;
            let result = facade
                .start_tool(request.clone(), call(TOOL, "actual"))
                .await;
            (request, result)
        });
    }
    let mut replies = Vec::new();
    let joined = tokio::time::timeout(SETTLE, async {
        while let Some(reply) = callers.join_next().await {
            replies.push(reply);
        }
    })
    .await;
    callers.shutdown().await;
    let entered = tokio::time::timeout(SETTLE, tool.entered.notified()).await;
    let active = facade.resource_snapshot();
    let calls_while_held = tool.calls.load(Ordering::SeqCst);
    let mut claims = Vec::new();
    for (request, result) in replies.iter().flatten() {
        let claimed = services
            .session_manager()
            .get_request("runtime", &request.thread_id, &request.request_id)
            .await
            .unwrap()
            .is_some();
        claims.push((result.is_ok(), claimed));
    }
    release.add_permits(4);
    for reply in &replies {
        if let Ok((_, Ok(accepted))) = reply {
            wait_state(
                &facade,
                &accepted.run_id,
                RunLifecycleState::CompletedPendingAck,
            )
            .await;
            facade.acknowledge(&accepted.run_id).await.unwrap();
        }
    }
    facade.shutdown().await.unwrap();
    assert!(joined.is_ok());
    assert!(entered.is_ok());
    assert_eq!(replies.len(), 4);
    assert_eq!(
        replies
            .iter()
            .filter(|reply| matches!(reply, Ok((_, Ok(_)))))
            .count(),
        1
    );
    assert_eq!(
        claims
            .iter()
            .filter(|(accepted, claimed)| *accepted && *claimed)
            .count(),
        1
    );
    assert_eq!(
        claims
            .iter()
            .filter(|(accepted, claimed)| !*accepted && !*claimed)
            .count(),
        3
    );
    for reply in replies {
        let (_, result) = reply.unwrap();
        if let Err(error) = result {
            assert!(
                matches!(
                    error,
                    RuntimeFacadeError::Busy {
                        limit: 1,
                        active: 1,
                        ..
                    } | RuntimeFacadeError::Claw(ClawError::Busy {
                        limit: 1,
                        active: 1,
                        ..
                    })
                ),
                "{error:?}"
            );
        }
    }
    assert_eq!(active.active, 1);
    assert_eq!(calls_while_held, 1);
    assert_eq!(tool.finished.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(facade.resource_snapshot().active, 0);
    assert_eq!(facade.stop_resource_snapshot().active, 0);
}

#[tokio::test]
async fn external_safety_declaration_cannot_enter_stop_admission() {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(root.path());
    config.agent.max_concurrent_runs = 1;
    config.runtime.resources.waiting_tasks = 0;
    let provider = Arc::new(NoProvider::default());
    let release = Arc::new(Semaphore::new(0));
    let ordinary = Arc::new(ProbeTool {
        hold: Some(release.clone()),
        ..ProbeTool::new()
    });
    let external = Arc::new(ProbeTool {
        name: "microduck_motion",
        ..ProbeTool::new()
    });
    let (services, facade) = open(
        &config,
        vec![ordinary.clone(), external.clone()],
        provider.clone(),
    )
    .await;
    let first = facade
        .start_tool(
            request(&facade, &services, "ordinary").await,
            call(TOOL, "actual"),
        )
        .await
        .unwrap();
    let entered = tokio::time::timeout(SETTLE, ordinary.entered.notified()).await;
    let mut stop = call("microduck_motion", "actual");
    stop.function.arguments = json!({"value":"actual","action":"stop"}).to_string();
    let rejected = facade
        .start_tool(request(&facade, &services, "external-stop").await, stop)
        .await;
    let stop_admission = facade.stop_resource_snapshot();
    release.add_permits(1);
    wait_state(
        &facade,
        &first.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    facade.acknowledge(&first.run_id).await.unwrap();
    facade.shutdown().await.unwrap();
    assert!(entered.is_ok());
    assert!(
        matches!(
            rejected,
            Err(RuntimeFacadeError::Busy {
                limit: 1,
                active: 1,
                ..
            }) | Err(RuntimeFacadeError::Claw(ClawError::Busy {
                limit: 1,
                active: 1,
                ..
            }))
        ),
        "{rejected:?}"
    );
    assert_eq!(stop_admission.active, 0);
    assert_eq!(external.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}

#[cfg(all(feature = "robot", unix))]
#[tokio::test]
async fn stop_admission_exhaustion_does_not_release_live_worker() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let health_socket = root.path().join("robot.sock");
    let agent_socket = root.path().join("agent.sock");
    let _health = UnixListener::bind(&health_socket).unwrap();
    let agent = UnixListener::bind(&agent_socket).unwrap();
    let release = Arc::new(Semaphore::new(0));
    let stopped = Arc::new(Notify::new());
    let writes = Arc::new(AtomicUsize::new(0));
    let mut peer = {
        let release = release.clone();
        let stopped = stopped.clone();
        let writes = writes.clone();
        tokio::spawn(async move {
            let (stream, _) = agent.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut observation = 0;
            let mut line = String::new();
            loop {
                line.clear();
                if stream.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "agent.observe" => {
                        observation += 1;
                        json!({"session":"test-session","observation":observation,"captured_ms":1000 + observation,
                            "state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}})
                    }
                    "agent.acquire" => {
                        json!({"session":"test-session","lease":"test-lease","expires_ms":10_000})
                    }
                    "agent.stop" => {
                        writes.fetch_add(1, Ordering::SeqCst);
                        stopped.notify_one();
                        release.acquire().await.unwrap().forget();
                        json!({"accepted":true,"action_id":request["params"]["action_id"],"sequence":1})
                    }
                    method => panic!("unexpected real builtin RPC: {method}"),
                };
                let response = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
                stream
                    .get_mut()
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        })
    };
    let services = Arc::new(
        RuntimeServices::start_with_extension(
            &config,
            RuntimeProfile::PcAgent,
            Some(Arc::new(
                claw_microduck::MicroduckExtensionImpl::health_and_motion().unwrap(),
            )),
            ExtensionSockets {
                health: Some(health_socket),
                agent: Some(agent_socket),
            },
            vec!["device-read".into(), "device-write".into()],
            Vec::new(),
        )
        .await
        .unwrap(),
    );
    let provider = Arc::new(NoProvider::default());
    let factory_provider = provider.clone();
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config.clone(),
            provider.clone(),
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory_provider.clone())),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await.unwrap();
    let mut stop = call("microduck_motion", "unused");
    stop.function.arguments = json!({"action":"stop"}).to_string();
    let request = request(&facade, &services, "trusted-stop").await;
    let accepted = facade
        .start_tool(request.clone(), stop.clone())
        .await
        .unwrap();
    let entered = tokio::time::timeout(SETTLE, stopped.notified()).await;
    let caller_timed_out = tokio::time::timeout(
        Duration::from_millis(20),
        wait_state(
            &facade,
            &accepted.run_id,
            RunLifecycleState::CompletedPendingAck,
        ),
    )
    .await
    .is_err();
    let active_after_timeout = facade.stop_resource_snapshot();
    let mut second_request = request.clone();
    second_request.request_id = "second-stop".into();
    let mut second_call = stop.clone();
    second_call.id = "second-action".into();
    let rejected = facade.start_tool(second_request, second_call).await;
    let writes_while_held = writes.load(Ordering::SeqCst);
    release.add_permits(1);
    wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    let outcome = facade.tool_outcome(&accepted.run_id).await.unwrap();
    facade.acknowledge(&accepted.run_id).await.unwrap();
    assert!(facade.start_tool(request, stop).await.unwrap().replay);
    facade.shutdown().await.unwrap();
    let joined = tokio::time::timeout(SETTLE, &mut peer).await;
    if joined.is_err() {
        peer.abort();
        let _ = peer.await;
    }
    assert!(joined.is_ok(), "fake peer must be drained and joined");
    assert!(entered.is_ok());
    assert!(caller_timed_out);
    assert_eq!(active_after_timeout.active, 1);
    assert_eq!(active_after_timeout.waiting, 0);
    assert_eq!(active_after_timeout.available_active, 0);
    assert!(
        matches!(
            rejected,
            Err(RuntimeFacadeError::Claw(ClawError::Busy {
                limit: 1,
                active: 1,
                ..
            }))
        ),
        "{rejected:?}"
    );
    assert_eq!(writes_while_held, 1);
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert!(
        matches!(outcome, GraphOutcome::Completed(result) if result.state == ExecutionState::Succeeded)
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert_eq!(facade.stop_resource_snapshot().active, 0);
}

#[tokio::test]
async fn explicit_tool_cancel_registers_without_inventing_recovery_or_retiring_live_work() {
    for confirmation in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut config = config(root.path());
        config.agent.max_concurrent_runs = 1;
        config.runtime.resources.waiting_tasks = 0;
        let provider = Arc::new(NoProvider::default());
        let release = Arc::new(Semaphore::new(0));
        let tool = Arc::new(ProbeTool {
            effectful: true,
            confirmation,
            hold: Some(release.clone()),
            ..ProbeTool::new()
        });
        let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
        let original_request = request(&facade, &services, "cancel-live-tool").await;
        let accepted = facade
            .start_tool(original_request.clone(), call(TOOL, "actual"))
            .await
            .unwrap();
        let original_child = format!("agent:{}:tool:original-action", accepted.trace_id);
        let mut resume = if confirmation {
            let waiting = wait_state(
                &facade,
                &accepted.run_id,
                RunLifecycleState::WaitingConfirmation,
            )
            .await;
            assert_eq!(waiting.pending_action.unwrap().run_id, original_child);
            Some(tokio::spawn({
                let facade = facade.clone();
                let run_id = accepted.run_id.clone();
                async move { facade.resume(&run_id, true).await }
            }))
        } else {
            None
        };
        let entered = tokio::time::timeout(SETTLE, tool.entered.notified()).await;
        let resume_accepted_before_release = resume.as_ref().is_none_or(|task| task.is_finished());
        let cancelled = tokio::time::timeout(
            SETTLE,
            facade.cancel(&accepted.run_id, "operator cancellation"),
        )
        .await;
        let during = tokio::time::timeout(SETTLE, async {
            loop {
                let snapshot = facade.get_run_snapshot(&accepted.run_id).await?;
                if !matches!(
                    snapshot.state,
                    RunLifecycleState::Accepted | RunLifecycleState::Running
                ) {
                    return Ok::<_, RuntimeFacadeError>(snapshot);
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        let admission = facade.resource_snapshot();
        let finished_before_release = tool.finished.load(Ordering::SeqCst);
        let blocked = facade
            .start_tool(
                request(&facade, &services, "blocked-after-cancel").await,
                call(TOOL, "blocked"),
            )
            .await;
        release.add_permits(1);
        let resume_settled = if let Some(mut task) = resume.take() {
            let result = tokio::time::timeout(SETTLE, &mut task).await;
            if result.is_err() {
                task.abort();
                let _ = task.await;
            }
            matches!(result, Ok(Ok(Ok(_))))
        } else {
            true
        };
        let settled = tokio::time::timeout(SETTLE, async {
            while tool.finished.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let terminal = tokio::time::timeout(SETTLE, async {
            loop {
                let snapshot = facade.get_run_snapshot(&accepted.run_id).await?;
                if snapshot.recovery_required || snapshot.state.is_terminal() {
                    return Ok::<_, RuntimeFacadeError>(snapshot);
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        let durable = services
            .session_manager()
            .get_request(
                "runtime",
                &original_request.thread_id,
                &original_request.request_id,
            )
            .await;
        let (_, action) = read_graph(&config, &original_child).await;
        let closed = facade.shutdown().await;
        assert!(entered.is_ok());
        assert!(
            resume_accepted_before_release,
            "approval admission waited for the live tool"
        );
        assert!(resume_settled, "the resume caller did not settle");
        assert!(matches!(cancelled, Ok(Ok(()))), "{cancelled:?}");
        let during = during.unwrap().unwrap();
        assert_eq!(during.run_id, accepted.run_id);
        assert_eq!(during.state, RunLifecycleState::Cancelling);
        assert!(
            !during.recovery_required && during.pending_action.is_none(),
            "{during:?}"
        );
        assert_eq!(admission.active, 1);
        assert_eq!(finished_before_release, 0);
        assert!(
            matches!(
                blocked,
                Err(RuntimeFacadeError::Claw(ClawError::Busy { .. }))
                    | Err(RuntimeFacadeError::Busy { .. })
            ),
            "{blocked:?}"
        );
        assert!(settled.is_ok());
        closed.unwrap();
        assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
        assert_eq!(tool.finished.load(Ordering::SeqCst), 1);
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        assert_eq!(facade.resource_snapshot().active, 0);
        let terminal = terminal.unwrap().unwrap();
        assert_eq!(terminal.state, RunLifecycleState::RecoveryRequired);
        let durable = durable.unwrap().unwrap();
        assert_eq!(durable.lifecycle_state, RunLifecycleState::RecoveryRequired);
        let recovery = durable.recovery_action.unwrap();
        assert_eq!(recovery.run_id, original_child);
        assert_eq!(recovery.action_id, "original-action");
        assert_eq!(recovery.tool_name, TOOL);
        assert_eq!(action.phase, claw_runtime::ToolActionPhase::Uncertain);
        assert_eq!(
            tool.contexts.lock().unwrap()[0].run_id.as_ref(),
            Some(&original_child)
        );
        drop(facade);
        drop(services);
        let (_, reopened) = open(&config, vec![tool.clone()], provider.clone()).await;
        let restored = reopened.get_run_snapshot(&accepted.run_id).await.unwrap();
        assert_eq!(restored.state, RunLifecycleState::RecoveryRequired);
        assert_eq!(restored.pending_action.as_ref(), Some(&recovery));
        assert!(!restored.ack_required);
        assert!(reopened.resume(&accepted.run_id, true).await.is_err());
        let (_, restored_action) = read_graph(&config, &original_child).await;
        assert_eq!(
            restored_action.phase,
            claw_runtime::ToolActionPhase::Uncertain
        );
        assert_eq!(restored_action.action_id, action.action_id);
        assert_eq!(restored_action.idempotency_key, action.idempotency_key);
        reopened.shutdown().await.unwrap();
        assert_eq!(reopened.resource_snapshot().active, 0);
        assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn missing_graph_confirmation_is_durable_recovery_without_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let tool = Arc::new(ProbeTool {
        confirmation: true,
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let original_request = request(&facade, &services, "missing-graph-confirmation").await;
    let accepted = facade
        .start_tool(original_request.clone(), call(TOOL, "original"))
        .await
        .unwrap();
    let waiting = wait_state(
        &facade,
        &accepted.run_id,
        RunLifecycleState::WaitingConfirmation,
    )
    .await;
    let original_action = waiting.pending_action.unwrap();
    let original_budget = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap()
        .budget
        .unwrap();
    let url = format!(
        "sqlite://{}",
        config
            .workspace
            .memory_dir
            .join("graph-checkpoints.db")
            .to_string_lossy()
            .replace('\\', "/")
    );
    let mut db = sqlx::SqliteConnection::connect(&url).await.unwrap();
    let saved: Vec<u8> = sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
        .bind(&original_action.run_id)
        .fetch_one(&mut db)
        .await
        .unwrap();
    let mut graph: GraphCheckpoint = serde_json::from_slice(&saved).unwrap();
    let sequence = graph.sequence;
    graph.interrupt = None;
    sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
        .bind(serde_json::to_vec(&graph).unwrap())
        .bind(&original_action.run_id)
        .execute(&mut db)
        .await
        .unwrap();
    db.close().await.unwrap();
    let resumed = facade.resume(&accepted.run_id, true).await;
    let outcome = tokio::time::timeout(SETTLE, async {
        loop {
            let snapshot = facade.get_run_snapshot(&accepted.run_id).await?;
            if snapshot.recovery_required || snapshot.state.is_terminal() {
                break Ok::<_, RuntimeFacadeError>(snapshot);
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let durable = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    let mut db = sqlx::SqliteConnection::connect(&url).await.unwrap();
    let action_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM tool_actions WHERE run_id = ?")
            .bind(&original_action.run_id)
            .fetch_one(&mut db)
            .await
            .unwrap();
    let retained: Vec<u8> = sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
        .bind(&original_action.run_id)
        .fetch_one(&mut db)
        .await
        .unwrap();
    db.close().await.unwrap();
    let retained: GraphCheckpoint = serde_json::from_slice(&retained).unwrap();
    let closed = facade.shutdown().await;
    assert!(
        resumed.is_ok(),
        "valid request admission must remain asynchronous: {resumed:?}"
    );
    let snapshot = outcome.unwrap().unwrap();
    assert_eq!(snapshot.state, RunLifecycleState::RecoveryRequired);
    assert!(snapshot.recovery_required);
    assert_eq!(
        snapshot.error.as_ref().unwrap().code,
        "context_recovery_required",
        "{snapshot:?}"
    );
    assert_eq!(snapshot.pending_action.as_ref(), Some(&original_action));
    assert_eq!(durable.lifecycle_state, RunLifecycleState::RecoveryRequired);
    assert_eq!(durable.error.unwrap().code, "context_recovery_required");
    assert_eq!(
        durable.budget.unwrap().deadline_utc,
        original_budget.deadline_utc
    );
    assert_eq!(retained.sequence, sequence);
    assert!(retained.interrupt.is_none());
    assert_eq!(action_count, 0);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    closed.unwrap();
    drop(facade);
    drop(services);
    let (_, reopened) = open(&config, vec![tool.clone()], provider.clone()).await;
    let restored = reopened.get_run_snapshot(&accepted.run_id).await.unwrap();
    assert_eq!(restored.state, RunLifecycleState::RecoveryRequired);
    assert_eq!(restored.error.unwrap().code, "context_recovery_required");
    assert!(reopened.resume(&accepted.run_id, true).await.is_err());
    reopened.shutdown().await.unwrap();
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn legacy_graph_cancel_cannot_cancel_a_facade_owned_live_task() {
    let root = tempfile::tempdir().unwrap();
    let config = config(root.path());
    let provider = Arc::new(NoProvider::default());
    let release = Arc::new(Semaphore::new(0));
    let tool = Arc::new(ProbeTool {
        hold: Some(release.clone()),
        ..ProbeTool::new()
    });
    let (services, facade) = open(&config, vec![tool.clone()], provider.clone()).await;
    let accepted = facade
        .start_tool(
            request(&facade, &services, "legacy-cancel-redteam").await,
            call(TOOL, "original"),
        )
        .await
        .unwrap();
    let entered = tokio::time::timeout(SETTLE, tool.entered.notified()).await;
    let original_child = format!("agent:{}:tool:original-action", accepted.trace_id);
    let forbidden = services
        .graph_runner()
        .command(claw_runtime::GraphCommand::Cancel {
            run_id: original_child.clone(),
            reason: "unowned legacy caller".into(),
        })
        .await;
    release.add_permits(1);
    let terminal = tokio::time::timeout(SETTLE, async {
        loop {
            let snapshot = facade.get_run_snapshot(&accepted.run_id).await?;
            if snapshot.state == RunLifecycleState::CompletedPendingAck
                || snapshot.state.is_terminal()
                || snapshot.recovery_required
            {
                return Ok::<_, RuntimeFacadeError>(snapshot);
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let (_, action) = read_graph(&config, &original_child).await;
    let closed = facade.shutdown().await;
    assert!(entered.is_ok());
    assert!(
        matches!(forbidden, claw_runtime::GraphOutcome::Failed(_)),
        "{forbidden:?}"
    );
    let terminal = terminal.unwrap().unwrap();
    assert_eq!(
        terminal.state,
        RunLifecycleState::CompletedPendingAck,
        "{terminal:?}"
    );
    assert_eq!(action.phase, claw_runtime::ToolActionPhase::Committed);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    assert_eq!(tool.finished.load(Ordering::SeqCst), 1);
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    closed.unwrap();
    assert_eq!(facade.resource_snapshot().active, 0);
}
