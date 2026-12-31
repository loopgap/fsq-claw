#[path = "support/execution_recovery_fixture.rs"]
mod execution_recovery_fixture;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use claw_api::budget::{ResourceLimits, TaskBudget};
use claw_api::{Action, ActionKind, ClawError, ExecutionRequest, ExecutionState, Provider, Tool};
use claw_runtime::{
    CheckpointStore, ExecutionKernel, GraphCheckpoint, GraphCommand, GraphOutcome, GraphRunner,
    GraphStep, Interrupt, MemoryCheckpointStore, RuntimeController, RuntimeFacade,
    RuntimeFacadeError, RuntimeProfile, RuntimeServices, ToolActionPhase, ToolActionRecord,
};
use claw_tools::{AuditLogger, PolicyGate, ToolRegistry};
use execution_recovery_fixture::RecoveryFixture;
use tokio::sync::{Notify, Semaphore};

struct OneToolProvider;

struct WaitingProvider {
    started: Notify,
    release: Semaphore,
}

#[async_trait::async_trait]
impl Provider for OneToolProvider {
    fn name(&self) -> &'static str {
        "facade-recovery-provider"
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, _: &claw_api::ChatRequest) -> claw_api::Result<claw_api::Response> {
        Ok(claw_api::Response {
            content: None,
            tool_calls: Some(vec![claw_api::ToolCall {
                id: "blocked-call".to_string(),
                function: claw_api::FunctionCall {
                    name: "facade_blocked_effect".to_string(),
                    arguments: "{}".to_string(),
                },
            }]),
            finish_reason: Some("tool_calls".to_string()),
            usage: None,
        })
    }
    async fn stream_chat(
        &self,
        _: &claw_api::ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<claw_api::StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider(
            "streaming is not used by this test".to_string(),
        ))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(vec![])
    }
}

#[async_trait::async_trait]
impl Provider for WaitingProvider {
    fn name(&self) -> &'static str {
        "facade-waiting-provider"
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, _: &claw_api::ChatRequest) -> claw_api::Result<claw_api::Response> {
        self.started.notify_one();
        let permit = self
            .release
            .acquire()
            .await
            .map_err(|error| ClawError::Provider(error.to_string()))?;
        drop(permit);
        Ok(claw_api::Response {
            content: Some("finished".to_string()),
            tool_calls: None,
            finish_reason: None,
            usage: None,
        })
    }
    async fn stream_chat(
        &self,
        _: &claw_api::ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<claw_api::StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider(
            "streaming is not used by this test".to_string(),
        ))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(vec![])
    }
}

async fn facade_with_provider_and_tools(
    provider: Arc<dyn Provider>,
    tools: Vec<Arc<dyn Tool>>,
) -> (Arc<RuntimeFacade>, Arc<RuntimeServices>, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_path_buf();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
            .await
            .unwrap(),
    );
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
        .ensure_session("facade-graph-thread", "recovery")
        .await
        .unwrap();
    (facade, services, directory)
}

async fn start_facade_test(
    facade: &Arc<RuntimeFacade>,
    request_id: &str,
) -> claw_runtime::RunAccepted {
    facade
        .start(claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "facade-graph-thread".to_string(),
            request_id: request_id.to_string(),
            user_message: "perform the test action".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        })
        .await
        .unwrap()
}

struct PreparedBarrierStore {
    inner: MemoryCheckpointStore,
    prepared: Notify,
    release: Semaphore,
}

impl Default for PreparedBarrierStore {
    fn default() -> Self {
        Self {
            inner: MemoryCheckpointStore::default(),
            prepared: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}

#[async_trait::async_trait]
impl CheckpointStore for PreparedBarrierStore {
    async fn save(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        guard: Option<Arc<claw_runtime::GraphWriteGuard>>,
    ) -> claw_api::Result<()> {
        self.inner.save(checkpoint, step, guard).await
    }
    async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
        self.inner.load(run_id).await
    }
    async fn cancel(
        &self,
        run_id: &str,
        reason: &str,
        guard: Option<Arc<claw_runtime::GraphWriteGuard>>,
    ) -> claw_api::Result<Option<GraphCheckpoint>> {
        self.inner.cancel(run_id, reason, guard).await
    }
    async fn save_action(&self, action: &ToolActionRecord) -> claw_api::Result<()> {
        self.inner.save_action(action).await?;
        if action.phase == ToolActionPhase::Prepared {
            self.prepared.notify_one();
            let permit =
                self.release.acquire().await.map_err(|_| {
                    claw_api::ClawError::ResourceLimit("fixture barrier closed".into())
                })?;
            drop(permit);
        }
        Ok(())
    }
    async fn load_action(
        &self,
        run_id: &str,
        action_id: &str,
    ) -> claw_api::Result<Option<ToolActionRecord>> {
        self.inner.load_action(run_id, action_id).await
    }
}

struct IndependentRead;

struct UnknownEffect(Arc<std::sync::atomic::AtomicUsize>);

struct SafetyFixture {
    name: &'static str,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    confirm: bool,
}

#[async_trait::async_trait]
impl Tool for SafetyFixture {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "fake safety stop"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    fn semantics(&self) -> claw_api::ToolSemantics {
        claw_api::ToolSemantics {
            safety_action: true,
            ..Default::default()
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
    fn requires_confirmation(&self) -> bool {
        self.confirm
    }
    async fn execute(&self, _: serde_json::Value) -> claw_api::Result<String> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok("stopped".to_string())
    }
}

struct NonPhysicalFixture(Arc<RecoveryFixture>);

#[async_trait::async_trait]
impl Tool for NonPhysicalFixture {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    fn parameters(&self) -> serde_json::Value {
        self.0.parameters()
    }
    fn limits(&self) -> claw_api::ToolLimits {
        self.0.limits()
    }
    fn semantics_for(&self, arguments: &serde_json::Value) -> claw_api::ToolSemantics {
        self.0.semantics_for(arguments)
    }
    fn recovery_capabilities_for(
        &self,
        arguments: &serde_json::Value,
    ) -> claw_api::ToolRecoveryCapabilities {
        self.0.recovery_capabilities_for(arguments)
    }
    async fn execute(&self, arguments: serde_json::Value) -> claw_api::Result<String> {
        self.0.execute(arguments).await
    }
    async fn execute_output_with_context(
        &self,
        arguments: serde_json::Value,
        context: &claw_api::ToolExecutionContext,
    ) -> claw_api::Result<claw_api::ToolOutput> {
        self.0.execute_output_with_context(arguments, context).await
    }
}

#[async_trait::async_trait]
impl Tool for UnknownEffect {
    fn name(&self) -> &str {
        "unknown_effect"
    }
    fn description(&self) -> &str {
        "effect with no work-lifetime declaration"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        self.0.fetch_add(1, Ordering::AcqRel);
        Ok("unexpected-effect".to_string())
    }
}

#[async_trait::async_trait]
impl Tool for IndependentRead {
    fn name(&self) -> &str {
        "independent_read"
    }
    fn description(&self) -> &str {
        "independent diagnostic"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object"})
    }
    fn semantics(&self) -> claw_api::ToolSemantics {
        claw_api::ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..Default::default()
        }
    }
    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        Ok("diagnostic-ok".to_string())
    }
}

fn budget() -> TaskBudget {
    TaskBudget::new(ResourceLimits::default(), Instant::now()).expect("valid fixture budget")
}

fn start(run_id: &str, tool: &str, action_id: &str) -> GraphCommand {
    GraphCommand::Start {
        run_id: run_id.to_string(),
        thread_id: "fixture-thread".to_string(),
        goal: "test executor recovery".to_string(),
        action: Action::new(
            action_id,
            ActionKind::Custom(tool.to_string()),
            tool,
            serde_json::json!({}),
        ),
    }
}

async fn wait_for_work_to_finish(budget: &TaskBudget) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while budget.snapshot().active_work != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("fixture work did not finish");
}

#[tokio::test]
async fn global_quarantine_preserves_reads_and_policy_checked_safety_actions() {
    let fixture = RecoveryFixture::new("quarantined_effect", "unused", false);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tool: Arc<dyn Tool> = Arc::new(NonPhysicalFixture(Arc::clone(&fixture)));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![
            tool,
            Arc::new(IndependentRead),
            Arc::new(SafetyFixture {
                name: "allowed_stop",
                calls: Arc::clone(&calls),
                confirm: false,
            }),
            Arc::new(SafetyFixture {
                name: "confirm_stop",
                calls: Arc::clone(&calls),
                confirm: true,
            }),
        ],
        PolicyGate::default(),
    ));
    kernel.restore_global_effect_quarantine();
    assert!(kernel.recovery_status().effects_unavailable);
    let runner = GraphRunner::new(
        Arc::clone(&kernel),
        Arc::new(MemoryCheckpointStore::default()),
    );
    assert!(matches!(
        runner
            .command(start("effect", "quarantined_effect", "a"))
            .await,
        GraphOutcome::Failed(_)
    ));
    assert_eq!(fixture.calls.load(Ordering::Acquire), 0);
    assert!(matches!(
        runner.command(start("read", "independent_read", "a")).await,
        GraphOutcome::Completed(_)
    ));
    assert!(matches!(
        runner.command(start("stop", "allowed_stop", "a")).await,
        GraphOutcome::Completed(_)
    ));
    assert!(matches!(
        runner.command(start("confirm", "confirm_stop", "a")).await,
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
    ));
    assert_eq!(calls.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn rejecting_idle_confirmation_preserves_only_uncancelled_parent_budget() {
    for parent_cancelled in [false, true] {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tool = Arc::new(SafetyFixture {
            name: "confirm_only",
            calls: Arc::clone(&calls),
            confirm: true,
        });
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![tool],
            PolicyGate::default(),
        ));
        let active = Arc::new(
            kernel
                .admission_budget()
                .try_enter()
                .unwrap()
                .start()
                .await
                .unwrap(),
        );
        let task_budget = budget();
        task_budget
            .attach_work_lifetime(Arc::clone(&active) as Arc<dyn Send + Sync>)
            .unwrap();
        let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
        assert!(matches!(
            runner
                .command_with_budget(
                    start("confirm-run", "confirm_only", "action-1"),
                    task_budget.clone()
                )
                .await,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        if parent_cancelled {
            task_budget.cancel();
        }
        assert!(matches!(
            runner
                .command_with_budget(
                    GraphCommand::Cancel {
                        run_id: "confirm-run".to_string(),
                        reason: "rejected".to_string()
                    },
                    task_budget.clone()
                )
                .await,
            GraphOutcome::Cancelled
        ));
        assert_eq!(task_budget.is_cancelled(), parent_cancelled);
        assert_eq!(
            task_budget
                .try_begin_work(claw_api::budget::BudgetPhase::Ordinary)
                .is_err(),
            parent_cancelled
        );
        assert_eq!(calls.load(Ordering::Acquire), 0);
    }
}

#[tokio::test]
async fn fixture_effect_log_appends_across_reopen_without_overwrite() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("effects.jsonl");
    for (resume, run_id) in [(false, "first-run"), (true, "second-run")] {
        let fixture = RecoveryFixture::new("persistent_fake", "fake-resource", false);
        fixture.open_effect_log(&path, resume).unwrap();
        assert!(
            RecoveryFixture::new("other", "other", false)
                .open_effect_log(&path, false)
                .is_err()
        );
        fixture.release_one();
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![fixture as Arc<dyn Tool>],
            PolicyGate::default(),
        ));
        let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
        assert!(matches!(
            runner
                .command(start(run_id, "persistent_fake", "action-1"))
                .await,
            GraphOutcome::Completed(_)
        ));
    }
    let log = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<serde_json::Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["run_id"], "first-run");
    assert_eq!(rows[1]["run_id"], "second-run");
    assert!(
        RecoveryFixture::new("missing", "other", false)
            .open_effect_log(&directory.path().join("missing"), true)
            .is_err()
    );
}

#[tokio::test]
async fn cancelled_direct_and_graph_requests_leave_the_queue_before_a_slot_opens() {
    let admission = Arc::new(claw_runtime::AdmissionBudget::new(1, 2).unwrap());
    let held = admission.try_enter().unwrap().start().await.unwrap();
    let kernel = Arc::new(
        ExecutionKernel::with_tools(vec![Arc::new(IndependentRead)], PolicyGate::default())
            .with_admission(Arc::clone(&admission)),
    );
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = GraphRunner::new(Arc::clone(&kernel), store.clone());
    let task = budget();
    let request = ExecutionRequest::new(
        "fixture-thread",
        "diagnostic",
        Action::new(
            "direct",
            ActionKind::Custom("independent_read".into()),
            "independent_read",
            serde_json::json!({}),
        ),
    );
    let mut direct = std::pin::pin!(kernel.dispatch_with_budget(request, task.clone()));
    let mut graph = std::pin::pin!(runner.command_with_budget(
        start("queued-run", "independent_read", "queued"),
        task.clone(),
    ));
    assert!(futures::poll!(&mut direct).is_pending());
    assert!(futures::poll!(&mut graph).is_pending());
    assert_eq!(admission.snapshot().waiting, 2);
    task.cancel();
    let direct = futures::poll!(&mut direct);
    let graph = futures::poll!(&mut graph);
    assert_eq!(admission.snapshot().waiting, 0);
    assert_eq!(admission.snapshot().active, 1);
    assert!(
        matches!(direct, std::task::Poll::Ready(result) if result.state == ExecutionState::Denied)
    );
    assert!(matches!(
        graph,
        std::task::Poll::Ready(GraphOutcome::Failed(_))
    ));
    assert!(store.load("queued-run").await.unwrap().is_none());
    drop(held);
}

#[tokio::test]
async fn repeated_start_reads_original_after_entry_and_rejects_when_queue_is_full() {
    let admission = Arc::new(claw_runtime::AdmissionBudget::new(8, 16).unwrap());
    let kernel = Arc::new(
        ExecutionKernel::with_tools(vec![Arc::new(IndependentRead)], PolicyGate::default())
            .with_admission(Arc::clone(&admission)),
    );
    let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
    let original = start("replay-run", "independent_read", "replay-action");
    assert!(matches!(
        runner.command(original.clone()).await,
        GraphOutcome::Completed(_)
    ));
    let mut active = Vec::new();
    for _ in 0..8 {
        active.push(admission.try_enter().unwrap().start().await.unwrap());
    }
    let mut waiting = Vec::new();
    for _ in 0..15 {
        waiting.push(admission.try_enter().unwrap());
    }
    let replay = tokio::time::timeout(Duration::from_millis(300), runner.command(original.clone()))
        .await
        .expect("replay waited for an execution slot");
    assert!(
        matches!(replay, GraphOutcome::Recovered(ref output) if output.text_projection() == "diagnostic-ok")
    );
    assert_eq!(admission.snapshot().waiting, 15);
    waiting.push(admission.try_enter().unwrap());
    assert!(matches!(
        runner.command(original).await,
        GraphOutcome::Failed(_)
    ));
    assert_eq!(admission.snapshot().waiting, 16);
    drop(waiting);
    drop(active);
}

#[tokio::test]
async fn nonphysical_uncertain_action_isolates_its_tool_across_restart() {
    let fixture = RecoveryFixture::new("fake_effect", "unused", false);
    let tool: Arc<dyn Tool> = Arc::new(NonPhysicalFixture(Arc::clone(&fixture)));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::clone(&tool), Arc::new(IndependentRead)],
        PolicyGate::default(),
    ));
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = GraphRunner::new(Arc::clone(&kernel), store.clone());
    let task_budget = budget();
    let worker = tokio::spawn({
        let runner = runner.clone();
        let task_budget = task_budget.clone();
        async move {
            runner
                .command_with_budget(start("effect-run", "fake_effect", "effect-1"), task_budget)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), fixture.started.notified())
        .await
        .unwrap();
    assert!(matches!(
        worker.await.unwrap(),
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    fixture.release_one();
    wait_for_work_to_finish(&task_budget).await;
    assert_eq!(kernel.recovery_status().isolated_effect_tools, 1);
    assert!(matches!(
        runner
            .command(start("effect-next", "fake_effect", "effect-2"))
            .await,
        GraphOutcome::Failed(_)
    ));
    assert!(matches!(
        runner
            .command(start("read-independent", "independent_read", "read-1"))
            .await,
        GraphOutcome::Completed(_)
    ));
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    let checkpoint = store.load("effect-run").await.unwrap().unwrap();
    let record = store
        .load_action("effect-run", "effect-1")
        .await
        .unwrap()
        .unwrap();
    let restarted = ExecutionKernel::with_tools(vec![Arc::clone(&tool)], PolicyGate::default());
    let request = ExecutionRequest::new(
        checkpoint.thread_id,
        checkpoint.state.goal,
        checkpoint.state.action,
    );
    restarted
        .restore_resource_quarantine("effect-run", &request, record.recovery.as_ref())
        .unwrap();
    assert_eq!(restarted.recovery_status().isolated_effect_tools, 1);
    let legacy = ExecutionKernel::with_tools(vec![tool], PolicyGate::default());
    legacy
        .restore_resource_quarantine("effect-run", &request, None)
        .unwrap();
    assert!(legacy.recovery_status().physical_unavailable);
    assert_eq!(legacy.recovery_status().isolated_effect_tools, 1);
}

async fn same_production_contract(queryable: bool) {
    let fixture = RecoveryFixture::new("fake_action", "fixture-robot", queryable);
    let alias = RecoveryFixture::new("fake_alias", "fixture-robot", queryable);
    let admission = Arc::new(claw_runtime::AdmissionBudget::new(2, 0).unwrap());
    let kernel = Arc::new(
        ExecutionKernel::with_tools(
            vec![
                fixture.clone() as Arc<dyn Tool>,
                alias.clone() as Arc<dyn Tool>,
                Arc::new(IndependentRead),
            ],
            PolicyGate::default(),
        )
        .with_admission(Arc::clone(&admission)),
    );
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = GraphRunner::new(Arc::clone(&kernel), store.clone());
    let task_budget = budget();
    let first_runner = runner.clone();
    let first_budget = task_budget.clone();
    let first = tokio::spawn(async move {
        first_runner
            .command_with_budget(
                start("run-original", "fake_action", "action-1"),
                first_budget,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), fixture.started.notified())
        .await
        .expect("first action never started");
    let while_running = tokio::time::timeout(
        Duration::from_secs(2),
        runner.command_with_budget(
            start("run-while-running", "fake_alias", "action-2"),
            budget(),
        ),
    )
    .await
    .expect("same physical resource waited instead of rejecting");
    assert!(matches!(while_running, GraphOutcome::Failed(_)));
    assert_eq!(fixture.finished_calls.load(Ordering::Acquire), 0);
    assert_eq!(alias.calls.load(Ordering::Acquire), 0);
    let outcome = tokio::time::timeout(Duration::from_secs(3), first)
        .await
        .expect("caller did not time out")
        .expect("graph task");
    assert!(matches!(
        outcome,
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
    ));
    assert_eq!(task_budget.snapshot().active_work, 1);
    assert_eq!(task_budget.snapshot().retained_work, 1);
    assert_eq!(admission.snapshot().active, 1);
    assert_eq!(kernel.recovery_status().isolated_physical_resources, 1);

    let other = admission.try_enter().unwrap().start().await.unwrap();
    let independent = start("independent-run", "independent_read", "read-1");
    assert!(matches!(
        runner.command_with_budget(independent.clone(), budget()).await,
        GraphOutcome::Failed(ref error) if error.contains("runtime is busy")
    ));
    assert!(store.load("independent-run").await.unwrap().is_none());
    drop(other);

    let second = runner
        .command_with_budget(
            start("run-after-timeout", "fake_alias", "action-2"),
            budget(),
        )
        .await;
    assert!(matches!(second, GraphOutcome::Failed(_)));
    assert_eq!(
        fixture.calls.load(Ordering::Acquire),
        1,
        "an isolated resource must not start a second action"
    );
    assert_eq!(
        alias.calls.load(Ordering::Acquire),
        0,
        "another tool name must not bypass the physical resource"
    );
    assert_eq!(fixture.effects().len(), 1);
    assert_eq!(fixture.effects()[0].run_id.as_deref(), Some("run-original"));

    fixture.release_one();
    tokio::time::timeout(Duration::from_secs(2), fixture.finished.notified())
        .await
        .expect("first action did not finish");
    wait_for_work_to_finish(&task_budget).await;
    assert_eq!(admission.snapshot().active, 0);
    assert!(matches!(
        runner.command_with_budget(independent, budget()).await,
        GraphOutcome::Completed(ref result) if result.output.text_projection() == "diagnostic-ok"
    ));
    assert_eq!(
        kernel.recovery_status().isolated_physical_resources,
        1,
        "local exit alone does not settle an unknown action"
    );

    let resumed = runner
        .command_with_budget(
            GraphCommand::Resume {
                run_id: "run-original".to_string(),
                approved: true,
            },
            task_budget.clone(),
        )
        .await;
    if queryable {
        assert!(
            matches!(resumed, GraphOutcome::Recovered(ref text) if text.text_projection() == "finished")
        );
        assert_eq!(kernel.recovery_status().isolated_physical_resources, 0);
        assert!(fixture.queries.load(Ordering::Acquire) > 0);
    } else {
        assert!(matches!(
            resumed,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ));
        assert_eq!(kernel.recovery_status().isolated_physical_resources, 1);
        assert_eq!(fixture.queries.load(Ordering::Acquire), 0);
    }
    assert_eq!(
        fixture.calls.load(Ordering::Acquire),
        1,
        "recovery must not resend the action"
    );
    assert_eq!(fixture.effects().len(), 1);
    assert_eq!(fixture.dropped_effects.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn queryable_and_unqueryable_executors_share_the_graph_contract() {
    same_production_contract(true).await;
    same_production_contract(false).await;
}

#[tokio::test]
async fn mismatched_original_identity_or_session_never_releases_resource() {
    let fixture = RecoveryFixture::new("fake_identity", "fixture-identity-robot", true);
    fixture.wrong_identity.store(true, Ordering::Release);
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![fixture.clone() as Arc<dyn Tool>],
        PolicyGate::default(),
    ));
    let runner = GraphRunner::new(
        Arc::clone(&kernel),
        Arc::new(MemoryCheckpointStore::default()),
    );
    let task_budget = budget();
    let first_runner = runner.clone();
    let first_budget = task_budget.clone();
    let first = tokio::spawn(async move {
        first_runner
            .command_with_budget(
                start("identity-run", "fake_identity", "same-action"),
                first_budget,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), fixture.started.notified())
        .await
        .expect("action never started");
    assert!(matches!(
        first.await.expect("graph task"),
        GraphOutcome::Interrupted(_)
    ));
    fixture.release_one();
    tokio::time::timeout(Duration::from_secs(2), fixture.finished.notified())
        .await
        .expect("action never finished");
    wait_for_work_to_finish(&task_budget).await;

    let resume = || GraphCommand::Resume {
        run_id: "identity-run".to_string(),
        approved: true,
    };
    assert!(matches!(
        runner
            .command_with_budget(resume(), task_budget.clone())
            .await,
        GraphOutcome::Interrupted(_)
    ));
    fixture.wrong_identity.store(false, Ordering::Release);
    fixture.set_scope("replacement-session");
    let queries_before = fixture.queries.load(Ordering::Acquire);
    assert!(matches!(
        runner
            .command_with_budget(resume(), task_budget.clone())
            .await,
        GraphOutcome::Interrupted(_)
    ));
    assert_eq!(
        fixture.queries.load(Ordering::Acquire),
        queries_before,
        "a different session must not be queried as the original"
    );
    assert_eq!(kernel.recovery_status().isolated_physical_resources, 1);
    fixture.set_scope("fake-session-1");
    assert!(matches!(
        runner.command_with_budget(resume(), task_budget).await,
        GraphOutcome::Recovered(_)
    ));
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    assert_eq!(fixture.effects().len(), 1);
}

#[tokio::test]
async fn cancellation_registers_without_waiting_for_the_running_graph() {
    let fixture = RecoveryFixture::new("fake_cancel", "fixture-cancel-robot", false);
    fixture.timeout_ms.store(2_000, Ordering::Release);
    let temp = tempfile::tempdir().expect("audit directory");
    let audit_path = temp.path().join("audit.jsonl");
    let registry = ToolRegistry::with_tools(vec![fixture.clone() as Arc<dyn Tool>])
        .with_audit_logger(Arc::new(
            AuditLogger::new(audit_path.clone()).expect("audit logger"),
        ));
    let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
    let store = Arc::new(MemoryCheckpointStore::default());
    let runner = GraphRunner::new(Arc::clone(&kernel), store.clone());
    let task_budget = budget();
    let first_runner = runner.clone();
    let first_budget = task_budget.clone();
    let first = tokio::spawn(async move {
        first_runner
            .command_with_budget(start("cancel-run", "fake_cancel", "action-1"), first_budget)
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), fixture.started.notified())
        .await
        .expect("action never started");
    let cancel = tokio::time::timeout(
        Duration::from_millis(300),
        runner.command(GraphCommand::Cancel {
            run_id: "cancel-run".to_string(),
            reason: "test cancellation".to_string(),
        }),
    )
    .await
    .expect("cancellation waited for in-flight work");
    let cancel_reply = match &cancel {
        GraphOutcome::Interrupted(interrupt) => serde_json::to_value(interrupt).unwrap(),
        other => panic!("cancellation must report its unsettled work: {other:?}"),
    };
    let repeated = tokio::time::timeout(
        Duration::from_millis(300),
        runner.command(GraphCommand::Cancel {
            run_id: "cancel-run".to_string(),
            reason: "repeated cancellation".to_string(),
        }),
    )
    .await
    .expect("repeated cancellation registration");
    let repeated_reply = match &repeated {
        GraphOutcome::Interrupted(interrupt) => serde_json::to_value(interrupt).unwrap(),
        other => panic!("cancellation must report its unsettled work: {other:?}"),
    };
    assert!(task_budget.is_cancelled());
    assert!(task_budget.snapshot().active_work >= 1);
    assert!(task_budget.snapshot().retained_work >= 1);
    assert_eq!(fixture.effects().len(), 1);
    first.abort();
    assert!(
        first
            .await
            .expect_err("caller should be aborted")
            .is_cancelled()
    );
    fixture.release_one();
    wait_for_work_to_finish(&task_budget).await;
    let audit = std::fs::read_to_string(audit_path).expect("cancellation audit");
    let checkpoint = store.load("cancel-run").await.unwrap();
    let action = store.load_action("cancel-run", "action-1").await.unwrap();
    assert_eq!(
        audit.matches("run_cancelled").count(),
        1,
        "one cancellation must produce one audit entry: {audit}; checkpoint={checkpoint:?}; action={action:?}"
    );
    let expected =
        serde_json::json!({"type":"busy", "scope":"graph_run:cancel-run", "active":1, "limit":1});
    assert_eq!(
        cancel_reply, expected,
        "cancellation acknowledgement must not ask for input"
    );
    assert_eq!(repeated_reply, expected);
}

#[tokio::test]
async fn cancellation_before_tool_start_prevents_any_side_effect() {
    let fixture = RecoveryFixture::new("fake_before_start", "fixture-before-start", false);
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![fixture.clone() as Arc<dyn Tool>],
        PolicyGate::default(),
    ));
    let store = Arc::new(PreparedBarrierStore::default());
    let runner = GraphRunner::new(kernel, store.clone());
    let task_budget = budget();
    let first_runner = runner.clone();
    let first_budget = task_budget.clone();
    let first = tokio::spawn(async move {
        first_runner
            .command_with_budget(
                start("before-run", "fake_before_start", "action-1"),
                first_budget,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), store.prepared.notified())
        .await
        .expect("prepared barrier");
    let cancelled = tokio::time::timeout(
        Duration::from_secs(1),
        runner.command(GraphCommand::Cancel {
            run_id: "before-run".to_string(),
            reason: "cancel before start".to_string(),
        }),
    )
    .await
    .expect("cancellation registration");
    assert!(matches!(
        cancelled,
        GraphOutcome::Interrupted(Interrupt::Busy {
            limit: 1,
            active: 1,
            ..
        })
    ));
    store.release.add_permits(1);
    let outcome = first.await.expect("graph task");
    assert!(matches!(outcome, GraphOutcome::Cancelled), "{outcome:?}");
    assert_eq!(fixture.calls.load(Ordering::Acquire), 0);
    assert!(fixture.effects().is_empty());
    assert_eq!(
        store
            .load_action("before-run", "action-1")
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::FailedBeforeEffect
    );
}

#[tokio::test]
async fn global_quarantine_before_claim_blocks_prepared_effect() {
    let fixture = RecoveryFixture::new("quarantine_before_claim", "unused", false);
    let tool: Arc<dyn Tool> = Arc::new(NonPhysicalFixture(Arc::clone(&fixture)));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![tool],
        PolicyGate::default(),
    ));
    let store = Arc::new(PreparedBarrierStore::default());
    let runner = GraphRunner::new(Arc::clone(&kernel), store.clone());
    let worker = tokio::spawn(async move {
        runner
            .command(start(
                "quarantine-run",
                "quarantine_before_claim",
                "action-1",
            ))
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), store.prepared.notified())
        .await
        .expect("prepared barrier");
    kernel.restore_global_effect_quarantine();
    store.release.add_permits(1);
    let outcome = worker.await.unwrap();
    assert_eq!(
        fixture.calls.load(Ordering::Acquire),
        0,
        "quarantine must prevent the actual effect"
    );
    assert!(matches!(outcome, GraphOutcome::Failed(_)));
    assert!(fixture.effects().is_empty());
    assert_eq!(
        store
            .load_action("quarantine-run", "action-1")
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::FailedBeforeEffect
    );
}

#[tokio::test]
async fn readonly_budget_rejects_effectful_tool_and_allows_diagnostic() {
    let fixture = RecoveryFixture::new("readonly_effect", "unused", false);
    let tool: Arc<dyn Tool> = Arc::new(NonPhysicalFixture(Arc::clone(&fixture)));
    let kernel =
        ExecutionKernel::with_tools(vec![tool, Arc::new(IndependentRead)], PolicyGate::default());
    let task_budget = budget();
    task_budget.restrict_to_read_only();
    let request = |name: &str| {
        ExecutionRequest::new(
            "readonly",
            "diagnostic",
            Action::new(
                "action",
                ActionKind::Custom(name.to_string()),
                name,
                serde_json::json!({}),
            ),
        )
    };
    let effect = kernel
        .dispatch_with_budget(request("readonly_effect"), task_budget.clone())
        .await;
    assert_ne!(effect.state, ExecutionState::Succeeded);
    assert!(
        effect
            .error
            .as_deref()
            .is_some_and(|error| error.contains("read-only"))
    );
    assert_eq!(fixture.calls.load(Ordering::Acquire), 0);
    let read = kernel
        .dispatch_with_budget(request("independent_read"), task_budget)
        .await;
    assert_eq!(read.state, ExecutionState::Succeeded);
    assert_eq!(read.output, claw_api::ToolOutput::text("diagnostic-ok"));
}

#[tokio::test]
async fn readonly_restriction_after_prepared_blocks_tool_claim() {
    let fixture = RecoveryFixture::new("readonly_before_claim", "unused", false);
    let tool: Arc<dyn Tool> = Arc::new(NonPhysicalFixture(Arc::clone(&fixture)));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![tool],
        PolicyGate::default(),
    ));
    let store = Arc::new(PreparedBarrierStore::default());
    let runner = GraphRunner::new(kernel, store.clone());
    let task_budget = budget();
    let worker = tokio::spawn({
        let task_budget = task_budget.clone();
        async move {
            runner
                .command_with_budget(
                    start("readonly-run", "readonly_before_claim", "action-1"),
                    task_budget,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), store.prepared.notified())
        .await
        .expect("prepared barrier");
    task_budget.restrict_to_read_only();
    store.release.add_permits(1);
    assert!(matches!(worker.await.unwrap(), GraphOutcome::Failed(_)));
    assert_eq!(fixture.calls.load(Ordering::Acquire), 0);
    assert_eq!(
        store
            .load_action("readonly-run", "action-1")
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::FailedBeforeEffect
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn facade_cancel_keeps_original_graph_identity_and_durable_recovery() {
    let fixture = RecoveryFixture::new("facade_blocked_effect", "facade-test-resource", false);
    fixture.timeout_ms.store(5_000, Ordering::Release);
    let (facade, services, _directory) = facade_with_provider_and_tools(
        Arc::new(OneToolProvider),
        vec![fixture.clone() as Arc<dyn Tool>],
    )
    .await;
    let mut events = facade.subscribe();
    let accepted = start_facade_test(&facade, "facade-graph-request").await;
    tokio::time::timeout(Duration::from_secs(5), fixture.started.notified())
        .await
        .expect("tool did not start");
    let expected_run = format!("agent:{}:tool:blocked-call", accepted.trace_id);
    for _ in 0..2 {
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            facade.cancel(&accepted.run_id, "test cancellation"),
        )
        .await
        .expect("cancel waited for the tool");
        result.expect("in-flight cancellation must durably register without waiting for the tool");
    }
    let cancelling = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cancelling.lifecycle_state,
        claw_api::RunLifecycleState::Cancelling
    );
    assert_eq!(cancelling.trace_id, accepted.trace_id);
    assert!(cancelling.budget.unwrap().cancelled);
    assert!(cancelling.recovery_action.is_none());
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    fixture.release_one();
    tokio::time::timeout(Duration::from_secs(5), fixture.finished.notified())
        .await
        .expect("tool did not finish");
    let record = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let record = services
                .session_manager()
                .get_request_by_run("runtime", &accepted.run_id)
                .await
                .unwrap()
                .unwrap();
            if record.lifecycle_state == claw_api::RunLifecycleState::RecoveryRequired
                && record.recovery_action.is_some()
            {
                break record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("recovery was not durably projected");
    let action = record.recovery_action.unwrap();
    assert_eq!(action.run_id, expected_run);
    assert_eq!(action.action_id, "blocked-call");
    assert!(record.budget.unwrap().cancelled);
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    let repeated = facade
        .cancel(&accepted.run_id, "repeat after recovery")
        .await;
    assert!(
        matches!(repeated,
        Err(RuntimeFacadeError::Claw(ClawError::RecoveryRequired { ref run_id, ref action_id, .. }))
            if run_id == &expected_run && action_id == "blocked-call"),
        "{repeated:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if matches!(
                event.kind,
                claw_api::RuntimeEventKind::RecoveryRequired { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("late agent outcome did not retain recovery");
    let record = services
        .session_manager()
        .get_request_by_run("runtime", &accepted.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        record.lifecycle_state,
        claw_api::RunLifecycleState::RecoveryRequired
    );
    assert_eq!(record.recovery_action.unwrap().run_id, expected_run);
    assert_eq!(fixture.calls.load(Ordering::Acquire), 1);
    facade.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn facade_repeated_provider_only_cancel_is_accepted() {
    let provider = Arc::new(WaitingProvider {
        started: Notify::new(),
        release: Semaphore::new(0),
    });
    let (facade, _services, _directory) =
        facade_with_provider_and_tools(provider.clone(), vec![]).await;
    let accepted = start_facade_test(&facade, "provider-only-request").await;
    tokio::time::timeout(Duration::from_secs(5), provider.started.notified())
        .await
        .expect("provider did not start");
    for _ in 0..2 {
        tokio::time::timeout(
            Duration::from_secs(2),
            facade.cancel(&accepted.run_id, "test cancellation"),
        )
        .await
        .expect("provider cancellation waited")
        .expect("repeated provider cancel was rejected");
    }
    provider.release.add_permits(1);
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn transient_read_failure_is_retried_boundedly_then_probed() {
    let fixture = RecoveryFixture::new("fake_read", "fixture-read-robot", false);
    fixture.read_fault.store(true, Ordering::Release);
    let kernel = ExecutionKernel::with_tools(
        vec![fixture.clone() as Arc<dyn Tool>],
        PolicyGate::default(),
    );
    let request = ExecutionRequest::new(
        "read-trace",
        "read",
        Action::new(
            "read-action",
            ActionKind::Custom("fake_read".into()),
            "fake_read",
            serde_json::json!({"read":true}),
        ),
    );
    let task_budget = budget();
    let result = kernel
        .dispatch_with_budget(request, task_budget.clone())
        .await;
    assert_eq!(result.state, ExecutionState::Failed);
    assert_eq!(fixture.calls.load(Ordering::Acquire), 3);
    assert_eq!(task_budget.snapshot().usage.tool_calls, 3);
    assert_eq!(kernel.recovery_status().isolated_tools, 1);
    assert_eq!(kernel.recovery_status().failures, 3);
    fixture.probe_fault.store(true, Ordering::Release);
    assert!(kernel.probe_tool("fake_read", budget()).await.is_err());
    fixture.probe_fault.store(false, Ordering::Release);
    fixture.read_fault.store(false, Ordering::Release);
    assert!(
        !kernel
            .probe_tool("fake_read", budget())
            .await
            .expect("healthy probe")
    );
    assert_eq!(fixture.probes.load(Ordering::Acquire), 2);
    assert_eq!(
        kernel.recovery_status().isolated_tools,
        1,
        "one healthy probe is not 60 seconds of stability"
    );
}

#[tokio::test]
async fn legacy_unknown_action_isolates_physical_work_but_not_independent_diagnostics() {
    let fixture = RecoveryFixture::new("fake_legacy", "fixture-legacy-robot", false);
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![fixture.clone() as Arc<dyn Tool>, Arc::new(IndependentRead)],
        PolicyGate::default(),
    ));
    let old = ExecutionRequest::new(
        "old-thread",
        "old action",
        Action::new(
            "old-action",
            ActionKind::Custom("fake_legacy".into()),
            "fake_legacy",
            serde_json::json!({}),
        ),
    );
    kernel
        .restore_resource_quarantine("old-run", &old, None)
        .expect("restore old isolation");
    assert!(kernel.recovery_status().physical_unavailable);
    let runner = GraphRunner::new(
        Arc::clone(&kernel),
        Arc::new(MemoryCheckpointStore::default()),
    );
    assert!(matches!(
        runner
            .command_with_budget(start("new-run", "fake_legacy", "new-action"), budget())
            .await,
        GraphOutcome::Failed(_)
    ));
    assert_eq!(fixture.calls.load(Ordering::Acquire), 0);
    let diagnostic = ExecutionRequest::new(
        "diagnostic-thread",
        "diagnostic",
        Action::new(
            "diagnostic-action",
            ActionKind::Custom("independent_read".into()),
            "independent_read",
            serde_json::json!({}),
        ),
    );
    assert_eq!(
        kernel.dispatch(diagnostic).await.state,
        ExecutionState::Succeeded
    );
}

#[tokio::test]
async fn unknown_local_lifetime_rejects_effect_before_it_starts() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let kernel = Arc::new(ExecutionKernel::with_tools(
        vec![Arc::new(UnknownEffect(Arc::clone(&calls)))],
        PolicyGate::default(),
    ));
    let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
    let outcome = runner
        .command_with_budget(start("unknown-run", "unknown_effect", "action-1"), budget())
        .await;
    assert!(matches!(outcome, GraphOutcome::Failed(_)));
    assert_eq!(calls.load(Ordering::Acquire), 0);
}
