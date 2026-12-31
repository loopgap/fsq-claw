//! Concurrent workflows through the shared RuntimeFacade lifecycle.
//!
//! Fixed SOP sources compile into executable skills. Explicit serial, branch
//! and contention requests inherit their original scope and budget, perform
//! zero provider calls, and inspect durable results and terminal states.
//! Model-backed requests exercise replay, isolated cancellation, ACK races,
//! reconnection and shutdown through the same facade.
//!
//! Read-only model correction and fixed-skill failure have separate contracts.
//! Literal parent-child task hierarchy and private writer/handoff cases require
//! separate core tests; this matrix does not add production scheduling rules.
//!
//! Stress scenarios keep two phases of fifty iterations. Fixed watches,
//! semaphores and admission counters establish race windows. Storage, execution
//! and settle limits remain enforced; failures preserve their fixture and report
//! maintenance counters instead of increasing capacity or hiding rejected work.
//!
//! Set `FSQ_WORKFLOW_SQL_TRACE=1` only when running
//! `contended_executor_permit_never_double_occupied -- --exact --nocapture`;
//! its SQL subscriber applies to the whole test process.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, FunctionCall, LifecyclePhase, MessageContent, Provider,
    Response, Role, RunLifecycleState, RunSnapshot, RuntimeEventKind, StreamChunk, Tool, ToolCall,
    ToolLimits, ToolSemantics,
};
use claw_config::Config;
use claw_runtime::{
    RuntimeController, RuntimeFacade, RuntimeFacadeError, RuntimeProfile, RuntimeServices,
};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

/// Read-only probe step that always succeeds (scenarios 1 and 2's success leg).
const MATRIX_PROBE_TOOL: &str = "matrix_probe";
/// Read-only step that always fails: provably applies nothing (scenarios 1,
/// 2 and 9's failure leg).
const MATRIX_FAIL_RO_TOOL: &str = "matrix_fail_ro";
/// Parked parallel branch tool for scenario 3: parks on a per-branch permit.
const MATRIX_BRANCH_TOOL: &str = "matrix_branch_parked";
/// Contended tool for scenario 7: one per-tool permit only.
const MATRIX_CONTENDED_TOOL: &str = "matrix_contended";
const MATRIX_PARALLEL_REPORT: &str = "matrix report: the read-only branch failed";

/// Internal loop length per phase; two phases give the required >= 100
/// iterations while each phase stays on a fresh short-lived runtime.
const ITERATIONS_PER_PHASE: usize = 50;
const PHASES: usize = 2;
/// Ack/cancel/maintenance scenario: four phases of 25 records = 100 records.
const RECORD_PHASES: usize = 4;
const RECORDS_PER_PHASE: usize = 25;
/// Shutdown scenario: 20 phases of 5 held runs = 100 bounded-exit units.
const SHUTDOWN_PHASES: usize = 20;
const RUNS_PER_SHUTDOWN: usize = 5;
/// Parallel branches per iteration in scenario 3.
const BRANCHES: usize = 3;
/// Bounded backstops; correctness never depends on their duration.
/// SETTLE_DEADLINE 10s→30s（2026-11-17）：本测试每轮 300 次派发，全套件并行
/// 负载下 10s 窗把正常的有界结算挤超时（两轮套件内 1-3 次违规、二进制单独
/// 跑全绿），30s 三倍裕量；期限是测试基础设施预算，断言语义不变。
const SETTLE_DEADLINE: Duration = Duration::from_secs(30);
const SYNC_DEADLINE: Duration = Duration::from_secs(5);

fn trace_sql_if_requested() {
    if std::env::var("FSQ_WORKFLOW_SQL_TRACE").as_deref() != Ok("1") {
        return;
    }
    struct SqlTrace;
    impl tracing::Subscriber for SqlTrace {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.target() == "sqlx::query"
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            eprintln!("workflow SQL {:?}: {event:?}", std::thread::current().id());
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    tracing::subscriber::set_global_default(SqlTrace)
        .expect("requested workflow SQL diagnostics must install their subscriber");
    assert!(
        tracing::enabled!(target: "sqlx::query", tracing::Level::DEBUG),
        "SQL trace preflight must be enabled"
    );
}

/// Fixed-seed xorshift64*: every interleaving choice in the tests is
/// reproducible from these constants, never from wall-clock time.
struct FixedRandom(u64);

impl FixedRandom {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn coin(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
}

/// One short-lived runtime assembly, mirroring the facade_estop_under_load
/// and storage_reservation_accumulation fixtures.
struct Harness {
    directory: Option<tempfile::TempDir>,
    services: Arc<RuntimeServices>,
    facade: Arc<RuntimeFacade>,
}

async fn assemble(
    provider: Arc<dyn Provider>,
    tools: Vec<Arc<dyn Tool>>,
    max_concurrent_runs: usize,
    max_terminal_requests: usize,
) -> Harness {
    let directory = tempfile::tempdir().expect("test workspace should be created");
    let root = directory.path().to_path_buf();
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = max_concurrent_runs;
    // 千次竞争测试的教训（facade.rs:8693-8697）：终态保留额度必须远大于本
    // 批次的终态记录数，否则图 GC 清扫持锁超过有界重试窗口。
    config.runtime.max_terminal_requests = max_terminal_requests;
    let mut workflow = String::new();
    if tools.iter().any(|tool| tool.name() == MATRIX_PROBE_TOOL)
        && tools.iter().any(|tool| tool.name() == MATRIX_FAIL_RO_TOOL)
    {
        workflow.push_str(&serial_sequence_toml());
    }
    if tools.iter().any(|tool| tool.name() == MATRIX_BRANCH_TOOL) {
        for branch in 0..BRANCHES {
            workflow.push_str(&format!("\n[sop.matrix_branch_{branch}]\ntrigger = {{ type = \"event\", event_type = \"test\" }}\nsteps = [{{ action = \"{MATRIX_BRANCH_TOOL}\", args = {{ branch = {branch} }} }}]\n"));
        }
    }
    if tools
        .iter()
        .any(|tool| tool.name() == MATRIX_CONTENDED_TOOL)
    {
        workflow.push_str(&format!("\n[sop.matrix_contended]\ntrigger = {{ type = \"event\", event_type = \"test\" }}\nsteps = [{{ action = \"{MATRIX_CONTENDED_TOOL}\", args = {{}} }}]\n"));
    }
    if !workflow.is_empty() {
        let path = root.join("workflow.toml");
        std::fs::write(&path, workflow).unwrap();
        config
            .extensions
            .skills
            .push(claw_config::SkillSourceConfig {
                path,
                required: true,
                timeout_ms: None,
            });
    }

    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
            .await
            .expect("test runtime should start"),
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
    facade
        .initialize()
        .await
        .expect("test facade should initialize");
    Harness {
        directory: Some(directory),
        services,
        facade,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "workflow maintenance: {:?}",
                self.facade.maintenance_status()
            );
            if let Some(directory) = self.directory.take() {
                eprintln!(
                    "preserved failed workflow fixture: {}",
                    directory.keep().display()
                );
            }
        }
    }
}

impl Harness {
    async fn acknowledge(&self, run_id: &str) {
        tokio::time::timeout(SETTLE_DEADLINE, async {
            loop {
                match self.facade.acknowledge(run_id).await {
                    Ok(()) => return,
                    Err(
                        RuntimeFacadeError::Claw(ClawError::Busy { .. })
                        | RuntimeFacadeError::Busy { .. },
                    ) => {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    Err(error) => panic!("original acknowledgment failed: {error:?}"),
                }
            }
        })
        .await
        .expect("original acknowledgment must remain bounded");
    }

    async fn start_request(&self, request: CommandRequest) -> claw_runtime::RunAccepted {
        tokio::time::timeout(SETTLE_DEADLINE, async {
            loop {
                match self.facade.start(request.clone()).await {
                    Ok(accepted) => return accepted,
                    Err(
                        RuntimeFacadeError::Claw(ClawError::Busy { .. })
                        | RuntimeFacadeError::Busy { .. },
                    ) => {
                        // Retry the same identity after admission contention, never an action.
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    Err(error) => panic!("request admission failed: {error:?}"),
                }
            }
        })
        .await
        .expect("request admission must remain bounded")
    }

    async fn ensure_session(&self, thread_id: &str) {
        self.services
            .session_manager()
            .ensure_session(thread_id, "concurrent workflow matrix")
            .await
            .expect("test session should exist");
    }

    /// Standard teardown: close the shared runtime, then the TempDir drops.
    async fn teardown(self) {
        self.facade
            .shutdown()
            .await
            .expect("test runtime should stop");
    }
}

fn command_request(
    harness: &Harness,
    thread_id: &str,
    request_id: &str,
    user_message: &str,
) -> CommandRequest {
    CommandRequest {
        skill_invocations: None,
        thread_id: thread_id.to_string(),
        request_id: request_id.to_string(),
        user_message: user_message.to_string(),
        snapshot_fingerprint: harness.facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    }
}

/// Bounded state poll; `None` means the run never reached a target state in
/// time and the caller counts one invariant violation.
async fn wait_for_state(
    facade: &Arc<RuntimeFacade>,
    run_id: &str,
    targets: &[RunLifecycleState],
) -> Option<RunSnapshot> {
    tokio::time::timeout(SETTLE_DEADLINE, async {
        loop {
            match facade.get_run_snapshot(run_id).await {
                Ok(snapshot) if targets.contains(&snapshot.state) => return snapshot,
                Ok(snapshot) if snapshot.state.is_terminal() || snapshot.recovery_required => {
                    panic!("unexpected terminal while waiting for {targets:?}: run={run_id} state={:?} error={:?} pending={:?}", snapshot.state, snapshot.error, snapshot.pending_action);
                }
                Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .ok()
}

/// Shared counters for the held-answer providers.
struct ProviderCounters {
    calls: Arc<AtomicU64>,
    entered: Arc<AtomicUsize>,
    finished: Arc<AtomicUsize>,
}

/// Answer provider with a watch-held gate: the fixed synchronization point
/// for "the model call is parked inside the provider". `held == false`
/// answers immediately.
struct HeldAnswerProvider {
    held: Arc<watch::Sender<bool>>,
    counters: ProviderCounters,
}

/// 挂起答案通道与计数器四元组：`held_answer_channel` 的返回类型。
type HeldAnswerChannels = (
    Arc<watch::Sender<bool>>,
    Arc<AtomicU64>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
);

fn held_answer_channel() -> HeldAnswerChannels {
    let (sender, _receiver) = watch::channel(false);
    (
        Arc::new(sender),
        Arc::default(),
        Arc::default(),
        Arc::default(),
    )
}

#[async_trait]
impl Provider for HeldAnswerProvider {
    fn name(&self) -> &'static str {
        "matrix-held-answer"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        let mut held = self.held.subscribe();
        self.counters.calls.fetch_add(1, Ordering::AcqRel);
        self.counters.entered.fetch_add(1, Ordering::AcqRel);
        while *held.borrow_and_update() {
            if held.changed().await.is_err() {
                break;
            }
        }
        self.counters.finished.fetch_add(1, Ordering::AcqRel);
        Ok(Response {
            content: Some("matrix-answer".to_string()),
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
            "matrix tests drive the non-streaming chat path only".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["matrix-answer-model".to_string()])
    }
}

/// Provider for scenario 2: one model response carries two parallel tool
/// calls, one succeeding and one failing.
struct ParallelToolCallsProvider {
    calls: Arc<AtomicU64>,
}

#[async_trait]
impl Provider for ParallelToolCallsProvider {
    fn name(&self) -> &'static str {
        "matrix-parallel-tool-calls"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        let user = request
            .messages
            .iter()
            .rposition(|message| message.role == Role::User)
            .expect("the current user request should reach the provider");
        let turn = &request.messages[user + 1..];
        if !turn.is_empty() {
            assert_eq!(turn.len(), 3, "the current tool group stays atomic");
            assert_eq!(turn[0].role, Role::Assistant);
            let calls = turn[0].tool_calls.as_ref().unwrap();
            assert_eq!(calls.len(), 2);
            for (index, id, tool, is_error, text) in [
                (
                    0,
                    "matrix-merge-ok-call",
                    MATRIX_PROBE_TOOL,
                    false,
                    "matrix probe done",
                ),
                (
                    1,
                    "matrix-merge-fail-call",
                    MATRIX_FAIL_RO_TOOL,
                    true,
                    "matrix read-only step failed",
                ),
            ] {
                assert_eq!(calls[index].id, id);
                assert_eq!(calls[index].function.name, tool);
                let message = &turn[index + 1];
                assert_eq!(message.role, Role::Tool);
                assert_eq!(message.tool_call_id.as_deref(), Some(id));
                let MessageContent::Tool(output) = &message.content else {
                    panic!("a real structured tool result must reach the provider");
                };
                assert_eq!(output.is_error, is_error);
                assert!(output.text_projection().contains(text));
            }
            return Ok(Response {
                content: Some(MATRIX_PARALLEL_REPORT.into()),
                tool_calls: None,
                finish_reason: Some("stop".into()),
                usage: None,
            });
        }
        Ok(Response {
            content: None,
            tool_calls: Some(vec![
                ToolCall {
                    id: "matrix-merge-ok-call".to_string(),
                    function: FunctionCall {
                        name: MATRIX_PROBE_TOOL.to_string(),
                        arguments: "{}".to_string(),
                    },
                },
                ToolCall {
                    id: "matrix-merge-fail-call".to_string(),
                    function: FunctionCall {
                        name: MATRIX_FAIL_RO_TOOL.to_string(),
                        arguments: "{}".to_string(),
                    },
                },
            ]),
            finish_reason: Some("tool_calls".to_string()),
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
            "matrix merge provider does not stream".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["matrix-parallel-model".to_string()])
    }
}

/// Read-only tool that always succeeds and counts executions.
struct CountingOkTool {
    name: &'static str,
    executions: Arc<AtomicU64>,
}

#[async_trait]
impl Tool for CountingOkTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "matrix read-only probe step that always succeeds"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        self.executions.fetch_add(1, Ordering::AcqRel);
        Ok("matrix probe done".to_string())
    }
}

/// Read-only tool that always fails: nothing can have been applied, so both
/// the sequence engine and the agent merge rule treat it as a plain failure.
struct CountingFailTool {
    name: &'static str,
    executions: Arc<AtomicU64>,
}

#[async_trait]
impl Tool for CountingFailTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "matrix read-only step that always fails"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        self.executions.fetch_add(1, Ordering::AcqRel);
        Err(ClawError::Execution(
            "matrix read-only step failed".to_string(),
        ))
    }
}

/// Scenario 3's parked branch tool: enters, parks on its branch permit, then
/// completes. Read-only so a cancelled registration never leaves an uncertain
/// side effect behind.
struct ParkedBranchTool {
    name: &'static str,
    entered: Arc<AtomicUsize>,
    executions: Arc<AtomicU64>,
    releases: [Arc<Semaphore>; BRANCHES],
}

#[async_trait]
impl Tool for ParkedBranchTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "matrix branch tool that parks on its per-branch permit"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {"branch": {"type": "integer"}}})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits {
            max_concurrency: BRANCHES,
            ..ToolLimits::default()
        }
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..ToolSemantics::default()
        }
    }

    fn recovery_capabilities_for(&self, _: &Value) -> claw_api::ToolRecoveryCapabilities {
        claw_api::ToolRecoveryCapabilities {
            local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
            completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
            ..claw_api::ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, arguments: Value) -> claw_api::Result<String> {
        let branch = arguments.get("branch").and_then(Value::as_u64).unwrap_or(0) as usize;
        let index = branch.min(self.releases.len() - 1);
        self.entered.fetch_add(1, Ordering::AcqRel);
        let permit = self.releases[index]
            .acquire()
            .await
            .map_err(|_| ClawError::ResourceLimit("matrix branch release closed".to_string()))?;
        permit.forget();
        self.executions.fetch_add(1, Ordering::AcqRel);
        Ok("matrix branch applied".to_string())
    }
}

/// Scenario 7's contended tool: one per-tool permit, measured with the
/// active/peak pattern from facade_estop_under_load.rs:147-211.
struct ContendedTool {
    name: &'static str,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    executions: Arc<AtomicU64>,
    release: Arc<Semaphore>,
}

impl ContendedTool {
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
impl Tool for ContendedTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "matrix contended tool with a single per-tool permit"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits {
            max_concurrency: 1,
            ..ToolLimits::default()
        }
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.record_peak(active);
        let permit = self
            .release
            .acquire()
            .await
            .map_err(|_| ClawError::ResourceLimit("contended release closed".into()))?;
        permit.forget();
        self.active.fetch_sub(1, Ordering::AcqRel);
        self.executions.fetch_add(1, Ordering::AcqRel);
        Ok("matrix contended applied".to_string())
    }
}

fn serial_sequence_toml() -> String {
    format!(
        r#"
[sop.matrix_serial]
trigger = {{ type = "event", event_type = "test" }}
steps = [
    {{ action = "{MATRIX_PROBE_TOOL}", args = {{ label = "first" }} }},
    {{ action = "{MATRIX_FAIL_RO_TOOL}", args = {{}} }},
    {{ action = "{MATRIX_PROBE_TOOL}", args = {{ label = "never" }} }},
]
"#
    )
}

// 场景 1：串行工作流中间步骤失败后，后续步骤不得执行。
//
// 固定 SOP 在装配时编译为技能；dispatch_skill_sequence 经 facade.start
// 和同一冻结步骤派发执行。100 次循环分两个短命 runtime 阶段，统计
// 不变量违反次数为 0。
#[tokio::test]
async fn serial_workflow_mid_step_failure_stops_later_steps() {
    for phase in 0..PHASES {
        let probe_executions = Arc::new(AtomicU64::new(0));
        let fail_executions = Arc::new(AtomicU64::new(0));
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held,
            counters: ProviderCounters {
                calls,
                entered,
                finished,
            },
        });
        let harness = assemble(
            provider,
            vec![
                Arc::new(CountingOkTool {
                    name: MATRIX_PROBE_TOOL,
                    executions: Arc::clone(&probe_executions),
                }),
                Arc::new(CountingFailTool {
                    name: MATRIX_FAIL_RO_TOOL,
                    executions: Arc::clone(&fail_executions),
                }),
            ],
            4,
            2048,
        )
        .await;
        harness
            .facade
            .load_skill_sequences(&serial_sequence_toml())
            .await
            .expect("sequence definitions should load");

        let mut violations = 0usize;
        for _iteration in 0..ITERATIONS_PER_PHASE {
            let accepted = harness
                .facade
                .dispatch_skill_sequence("matrix_serial")
                .await
                .expect("sequence should dispatch");
            let snapshot = tokio::time::timeout(SETTLE_DEADLINE, async {
                loop {
                    let snapshot = harness
                        .facade
                        .get_run_snapshot(&accepted.run_id)
                        .await
                        .unwrap();
                    if snapshot.state.is_terminal() || snapshot.recovery_required {
                        break snapshot;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("sequence must settle within its original lifecycle");
            assert_eq!(snapshot.state, RunLifecycleState::Failed, "{snapshot:?}");
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(harness.services.data_root().join("graph-checkpoints.db"))
                .read_only(true);
            let mut reader = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&options)
                .await
                .unwrap();
            let data: Vec<u8> = sqlx::query_scalar(
                "SELECT data FROM tool_actions WHERE run_id = ? AND action_id = 'explicit-skill'",
            )
            .bind(format!("agent:{}:tool:explicit-skill", accepted.trace_id))
            .fetch_one(&mut reader)
            .await
            .unwrap();
            let record: claw_runtime::ToolActionRecord = serde_json::from_slice(&data).unwrap();
            let output = record
                .output
                .expect("failed skill keeps its durable result");
            assert!(output.is_error);
            let report: Value = serde_json::from_str(&output.text_projection()).unwrap();
            sqlx::Connection::close(reader).await.unwrap();
            if report["outcome"] != "failed" {
                violations += 1;
            }
            let steps = report["skills"][0]["steps"]
                .as_array()
                .expect("sequence report contains steps");
            if steps.len() != 2 {
                violations += 1;
            }
            if steps.first().is_none_or(|step| step["outcome"] != "done")
                || steps
                    .get(1)
                    .is_none_or(|step| step["outcome"] != "failed_before_effect")
            {
                violations += 1;
            }
            if steps
                .last()
                .and_then(|step| step["message"].as_str())
                .is_none_or(|message| !message.contains("matrix read-only step failed"))
            {
                violations += 1;
            }
            assert!(
                !snapshot.ack_required,
                "a failed explicit skill does not await acknowledgment"
            );
            assert!(harness.facade.acknowledge(&accepted.run_id).await.is_err());
        }

        assert_eq!(
            violations, 0,
            "phase {phase}: serial workflow invariants violated {violations} times"
        );
        assert_eq!(
            probe_executions.load(Ordering::Acquire),
            ITERATIONS_PER_PHASE as u64,
            "失败步骤之前的第一步每轮恰好执行一次"
        );
        assert_eq!(
            fail_executions.load(Ordering::Acquire),
            ITERATIONS_PER_PHASE as u64,
            "失败步骤本身每轮恰好执行一次"
        );
        harness.teardown().await;
    }
}

// 场景 2：并行分支一成功一失败的合流规则。
//
// 两个只读结果必须按原 call ID 和顺序返回模型，第二次调用读取真实错误
// 并报告失败分支；不得重复叶子工具或丢失结构化错误标志。
#[tokio::test]
async fn parallel_readonly_error_returns_to_model_without_repeating_tools() {
    for phase in 0..PHASES {
        let ok_executions = Arc::new(AtomicU64::new(0));
        let fail_executions = Arc::new(AtomicU64::new(0));
        let provider_calls = Arc::new(AtomicU64::new(0));
        let provider: Arc<dyn Provider> = Arc::new(ParallelToolCallsProvider {
            calls: Arc::clone(&provider_calls),
        });
        let harness = assemble(
            provider,
            vec![
                Arc::new(CountingOkTool {
                    name: MATRIX_PROBE_TOOL,
                    executions: Arc::clone(&ok_executions),
                }),
                Arc::new(CountingFailTool {
                    name: MATRIX_FAIL_RO_TOOL,
                    executions: Arc::clone(&fail_executions),
                }),
            ],
            4,
            2048,
        )
        .await;
        let thread_id = format!("matrix-merge-{phase}");
        harness.ensure_session(&thread_id).await;

        let mut violations = 0usize;
        for iteration in 0..ITERATIONS_PER_PHASE {
            let request_id = format!("matrix-merge-{phase}-{iteration}");
            let accepted = harness
                .facade
                .start(command_request(
                    &harness,
                    &thread_id,
                    &request_id,
                    "run the parallel branch merge",
                ))
                .await
                .expect("merge run should be accepted");
            let Some(snapshot) = wait_for_state(
                &harness.facade,
                &accepted.run_id,
                &[RunLifecycleState::CompletedPendingAck],
            )
            .await
            else {
                violations += 1;
                continue;
            };
            if snapshot.state != RunLifecycleState::CompletedPendingAck
                || snapshot.messages.last().is_none_or(|message| {
                    message.role != Role::Assistant
                        || message.content.text_projection() != MATRIX_PARALLEL_REPORT
                })
            {
                violations += 1;
            }
            harness.acknowledge(&accepted.run_id).await;
        }
        assert_eq!(
            violations, 0,
            "phase {phase}: parallel merge invariants violated {violations} times"
        );
        let iterations = ITERATIONS_PER_PHASE as u64;
        assert_eq!(
            ok_executions.load(Ordering::Acquire),
            iterations,
            "只读成功分支每个迭代恰好执行一次"
        );
        assert_eq!(
            fail_executions.load(Ordering::Acquire),
            iterations,
            "失败分支每个迭代恰好执行一次"
        );
        assert_eq!(
            provider_calls.load(Ordering::Acquire),
            iterations * 2,
            "每轮一次工具选择和一次真实结果报告，不重复工具"
        );
        harness.teardown().await;
    }
}

// 场景 3：多分支一条取消，其余分支按契约处理。
//
// 三个显式技能请求通过 facade.start 取得各自的受信 scope；取消被接受后
// 释放真实叶子，再检查原运行取消、兄弟成功和零重发。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_one_branch_other_branches_settle_per_contract() {
    for phase in 0..PHASES {
        let entered = Arc::new(AtomicUsize::new(0));
        let executions = Arc::new(AtomicU64::new(0));
        let releases = [
            Arc::new(Semaphore::new(0)),
            Arc::new(Semaphore::new(0)),
            Arc::new(Semaphore::new(0)),
        ];
        let (held, calls, provider_entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held,
            counters: ProviderCounters {
                calls: calls.clone(),
                entered: provider_entered,
                finished,
            },
        });
        let harness = assemble(
            provider,
            vec![Arc::new(ParkedBranchTool {
                name: MATRIX_BRANCH_TOOL,
                entered: entered.clone(),
                executions: executions.clone(),
                releases: releases.clone(),
            })],
            8,
            2048,
        )
        .await;
        for branch in 0..BRANCHES {
            harness
                .ensure_session(&format!("matrix-branch-{branch}"))
                .await;
        }
        for iteration in 0..ITERATIONS_PER_PHASE {
            let entered_before = entered.load(Ordering::Acquire);
            let mut runs = Vec::with_capacity(BRANCHES);
            for branch in 0..BRANCHES {
                let mut request = command_request(
                    &harness,
                    &format!("matrix-branch-{branch}"),
                    &format!("matrix-branch-{phase}-{iteration}-{branch}"),
                    "independent fixed branch",
                );
                request.skill_invocations = Some(vec![claw_api::SkillInvocation {
                    skill: format!("matrix_branch_{branch}"),
                    arguments: json!({}),
                }]);
                runs.push(harness.start_request(request).await.run_id);
            }
            tokio::time::timeout(SYNC_DEADLINE, async {
                while entered.load(Ordering::Acquire) < entered_before + BRANCHES {
                    for run in &runs {
                        let snapshot = harness.facade.get_run_snapshot(run).await.unwrap();
                        assert!(
                            !snapshot.state.is_terminal() && !snapshot.recovery_required,
                            "branch failed before leaf entry: phase={phase} iteration={iteration} run={run} state={:?} error={:?} pending={:?}",
                            snapshot.state, snapshot.error, snapshot.pending_action
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("all owned branches must enter their parked leaves");
            tokio::time::timeout(
                SETTLE_DEADLINE,
                harness
                    .facade
                    .cancel(&runs[0], "cancel only the first branch"),
            )
            .await
            .expect("cancellation must not wait for the parked leaf")
            .unwrap();
            // Accepted cancellation must drain owned work before the request settles.
            for release in &releases {
                release.add_permits(1);
            }
            assert!(
                wait_for_state(&harness.facade, &runs[0], &[RunLifecycleState::Cancelled])
                    .await
                    .is_some()
            );
            for run in runs.iter().skip(1) {
                let snapshot = wait_for_state(
                    &harness.facade,
                    run,
                    &[RunLifecycleState::CompletedPendingAck],
                )
                .await
                .expect("siblings must finish independently");
                let report: Value = serde_json::from_str(
                    &snapshot.messages.last().unwrap().content.text_projection(),
                )
                .unwrap();
                assert_eq!(report["outcome"], "succeeded");
                harness.acknowledge(run).await;
            }
            assert!(harness.facade.resume(&runs[0], true).await.is_err());
            assert_eq!(
                executions.load(Ordering::Acquire),
                ((iteration + 1) * BRANCHES) as u64,
                "each owned leaf finishes once; cancellation never resends it"
            );
        }
        assert_eq!(
            entered.load(Ordering::Acquire),
            ITERATIONS_PER_PHASE * BRANCHES
        );
        assert_eq!(
            calls.load(Ordering::Acquire),
            0,
            "explicit branches must never call a model"
        );
        harness.teardown().await;
    }
}

// 场景 4（可构造代理）：取消按 run_id 隔离，取消一个运行不泄漏到并发运行。
//
// 字面场景"父子任务层级 + 父取消子不越权"登记为能力缺口（见下方忽略存
// 根：运行模型没有父子任务字段）。这里用既有语义构造其下的真实不变量：
// 两个并发运行（同 runtime、不同线程），取消其中一个，另一个照常完成并
// 可确认。取消链按 run_id 隔离（facade.rs:2745，graph.rs:437）。
/// 原 2026-11-17 压力失败来自未回收的 WAL。当前运行时已有按实际文件及
/// 预约触发的维护检查点，仍禁用 SQLite 自动检查点以保留空间台账约束。
/// 本用例保留每阶段 100 个运行，验证维护在持续写入及锁竞争下及时回收，
/// 不能以独立检查点通过或增加空间额度替代原压力场景。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_of_one_run_does_not_leak_into_concurrent_run() {
    for phase in 0..PHASES {
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held: Arc::clone(&held),
            counters: ProviderCounters {
                calls: Arc::clone(&calls),
                entered: Arc::clone(&entered),
                finished,
            },
        });
        let harness = assemble(provider, Vec::new(), 4, 2048).await;
        let parent_thread = format!("matrix-parent-{phase}");
        let child_thread = format!("matrix-child-{phase}");
        harness.ensure_session(&parent_thread).await;
        harness.ensure_session(&child_thread).await;

        let mut violations = 0usize;
        for iteration in 0..ITERATIONS_PER_PHASE {
            held.send_replace(true);
            let parent_request = command_request(
                &harness,
                &parent_thread,
                &format!("matrix-cancel-parent-{phase}-{iteration}"),
                "parent proxy run",
            );
            let child_request = command_request(
                &harness,
                &child_thread,
                &format!("matrix-cancel-child-{phase}-{iteration}"),
                "child proxy run",
            );
            let facade_parent = Arc::clone(&harness.facade);
            let facade_child = Arc::clone(&harness.facade);
            // Capture before admission so an early provider entry is counted.
            let entered_snapshot = entered.load(Ordering::Acquire);
            let (parent, child) = tokio::join!(
                facade_parent.start(parent_request),
                facade_child.start(child_request)
            );
            let parent = parent.expect("parent proxy run should start");
            let child = child.expect("child proxy run should start");

            // 同步点：两个运行都已进入挂起的模型调用。
            let provider_entry = tokio::time::timeout(SYNC_DEADLINE, async {
                while entered.load(Ordering::Acquire) < entered_snapshot + 2 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await;
            if provider_entry.is_err() {
                let maintenance = harness.facade.maintenance_status();
                let snapshots = tokio::time::timeout(SYNC_DEADLINE, async {
                    let (parent, child) = tokio::join!(
                        harness.facade.get_run_snapshot(&parent.run_id),
                        harness.facade.get_run_snapshot(&child.run_id)
                    );
                    (
                        parent.map(|snapshot| (snapshot.state, snapshot.error)),
                        child.map(|snapshot| (snapshot.state, snapshot.error)),
                    )
                })
                .await;
                let storage =
                    tokio::time::timeout(SYNC_DEADLINE, harness.facade.storage_status()).await;
                let actual = entered.load(Ordering::Acquire);
                held.send_replace(false);
                let cleanup = harness.facade.shutdown().await;
                panic!(
                    "both runs should park inside the model call: phase={phase} iteration={iteration} expected={} actual={actual} parent={} child={} snapshots={snapshots:?} maintenance={maintenance:?} storage={storage:?} cleanup={cleanup:?}",
                    entered_snapshot + 2,
                    parent.run_id,
                    child.run_id
                );
            }

            harness
                .facade
                .cancel(&parent.run_id, "matrix parent cancel")
                .await
                .expect("cancelling one run must be accepted");
            if wait_for_state(
                &harness.facade,
                &parent.run_id,
                &[RunLifecycleState::Cancelled],
            )
            .await
            .is_none()
            {
                violations += 1;
            }

            // 被取消运行的兄弟运行完全不受影响：照常完成并确认。
            held.send_replace(false);
            let Some(child_snapshot) = wait_for_state(
                &harness.facade,
                &child.run_id,
                &[RunLifecycleState::CompletedPendingAck],
            )
            .await
            else {
                violations += 1;
                continue;
            };
            if child_snapshot.state != RunLifecycleState::CompletedPendingAck {
                violations += 1;
            }
            if let Err(error) = harness.facade.acknowledge(&child.run_id).await {
                violations += 1;
                eprintln!("sibling run acknowledgment failed unexpectedly: {error}");
            }
            if wait_for_state(
                &harness.facade,
                &child.run_id,
                &[RunLifecycleState::Completed],
            )
            .await
            .is_none()
            {
                violations += 1;
            }
        }
        assert_eq!(
            violations, 0,
            "phase {phase}: cancel isolation invariants violated {violations} times"
        );
        assert_eq!(
            calls.load(Ordering::Acquire),
            (ITERATIONS_PER_PHASE * 2) as u64,
            "每个运行恰好一次模型调用：取消不引发重入"
        );
        harness.teardown().await;
    }
}

// 场景 5：重复任务相同请求重复提交无重复副作用。
//
// 真实入口：并发提交同一 CommandRequest。per-identity claim gate（64 个分
// 片互斥，facade.rs:1048-1050）加持久重放（facade.rs:2238-2265 与
// RequestStart::Existing，facade.rs:2376-2390）保证恰好一次新鲜接受、同一
// run/trace 身份、恰好一次模型调用。固定种子决定提交顺序。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_identity_concurrent_submission_runs_side_effect_once() {
    let mut random = FixedRandom::new(0x5EED_2026_1117_0001);
    for phase in 0..PHASES {
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held,
            counters: ProviderCounters {
                calls: Arc::clone(&calls),
                entered,
                finished,
            },
        });
        let harness = assemble(provider, Vec::new(), 4, 2048).await;
        let thread_id = format!("matrix-dup-{phase}");
        harness.ensure_session(&thread_id).await;

        let mut violations = 0usize;
        for iteration in 0..ITERATIONS_PER_PHASE {
            let request_id = format!("matrix-dup-{phase}-{iteration}");
            let message = format!("matrix duplicate submission {phase}-{iteration}");
            let facade_a = Arc::clone(&harness.facade);
            let facade_b = Arc::clone(&harness.facade);
            let request_a = command_request(&harness, &thread_id, &request_id, &message);
            let request_b = command_request(&harness, &thread_id, &request_id, &message);
            // 固定随机种子选择并发提交的书写顺序；接受结果由 claim gate 裁决。
            let (first, second) = if random.coin() {
                tokio::join!(facade_a.start(request_a), facade_b.start(request_b))
            } else {
                let (b, a) = tokio::join!(facade_b.start(request_b), facade_a.start(request_a));
                (a, b)
            };
            let accepted_a = first.expect("duplicate submission a should be accepted");
            let accepted_b = second.expect("duplicate submission b should be accepted");
            if accepted_a.replay == accepted_b.replay {
                violations += 1;
            }
            if accepted_a.run_id != accepted_b.run_id || accepted_a.trace_id != accepted_b.trace_id
            {
                violations += 1;
            }

            let Some(pending) = wait_for_state(
                &harness.facade,
                &accepted_a.run_id,
                &[RunLifecycleState::CompletedPendingAck],
            )
            .await
            else {
                violations += 1;
                continue;
            };
            if pending.state != RunLifecycleState::CompletedPendingAck {
                violations += 1;
            }
            if let Err(error) = harness.facade.acknowledge(&accepted_a.run_id).await {
                violations += 1;
                eprintln!("deduplicated run acknowledgment failed: {error}");
            }
            if wait_for_state(
                &harness.facade,
                &accepted_a.run_id,
                &[RunLifecycleState::Completed],
            )
            .await
            .is_none()
            {
                violations += 1;
            }
        }
        assert_eq!(
            violations, 0,
            "phase {phase}: duplicate submission invariants violated {violations} times"
        );
        assert_eq!(
            calls.load(Ordering::Acquire),
            ITERATIONS_PER_PHASE as u64,
            "同一身份只能产生一次模型调用：重复提交不得重复副作用"
        );
        harness.teardown().await;
    }
}

// 场景 6（可构造主体）：重试与旧任务完成竞争时，旧结果不覆盖新结果。
//
// 真实入口：重试解析原始持久请求后再执行（facade.rs:2134-2142）。旧任务
// 在跑（模型挂起）期间的重试与终态写入后的重试都重放同一 run/trace 身份
// （facade.rs:2238-2265），不创建第二个运行，不重入提供者；终态一旦落地
// 不会被打开或覆盖（session.rs:3258 的终态守卫）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_racing_old_run_completion_never_creates_second_result() {
    for phase in 0..PHASES {
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held: Arc::clone(&held),
            counters: ProviderCounters {
                calls: Arc::clone(&calls),
                entered: Arc::clone(&entered),
                finished,
            },
        });
        let harness = assemble(provider, Vec::new(), 4, 2048).await;
        let thread_id = format!("matrix-retry-{phase}");
        harness.ensure_session(&thread_id).await;

        let mut violations = 0usize;
        for iteration in 0..ITERATIONS_PER_PHASE {
            let request_id = format!("matrix-retry-{phase}-{iteration}");
            let message = format!("matrix retry race {phase}-{iteration}");
            held.send_replace(true);
            let entered_snapshot = entered.load(Ordering::Acquire);
            let accepted = harness
                .facade
                .start(command_request(&harness, &thread_id, &request_id, &message))
                .await
                .expect("original run should start");
            if accepted.replay {
                violations += 1;
            }

            // 同步点：旧任务的模型调用停在提供者闸门上。
            tokio::time::timeout(SYNC_DEADLINE, async {
                while entered.load(Ordering::Acquire) < entered_snapshot + 1 {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("the old run should park inside the model call");
            if calls.load(Ordering::Acquire) != entered_snapshot as u64 + 1 {
                violations += 1;
            }

            // 竞争窗口一：旧任务在跑时重试同身份。
            let facade_one = Arc::clone(&harness.facade);
            let facade_two = Arc::clone(&harness.facade);
            let retry_one = command_request(&harness, &thread_id, &request_id, &message);
            let retry_two = command_request(&harness, &thread_id, &request_id, &message);
            let (first, second) =
                tokio::join!(facade_one.start(retry_one), facade_two.start(retry_two));
            for retry in [first, second] {
                let retry = retry.expect("retry during a running run should replay");
                if !retry.replay
                    || retry.run_id != accepted.run_id
                    || retry.trace_id != accepted.trace_id
                {
                    violations += 1;
                }
            }

            // 竞争窗口二：释放旧任务让其完成，终态写入后再重试。
            held.send_replace(false);
            let Some(pending) = wait_for_state(
                &harness.facade,
                &accepted.run_id,
                &[RunLifecycleState::CompletedPendingAck],
            )
            .await
            else {
                violations += 1;
                continue;
            };
            if let Err(error) = harness.facade.acknowledge(&accepted.run_id).await {
                violations += 1;
                eprintln!("raced run acknowledgment failed: {error}");
            }
            let Some(completed) = wait_for_state(
                &harness.facade,
                &accepted.run_id,
                &[RunLifecycleState::Completed],
            )
            .await
            else {
                violations += 1;
                continue;
            };
            if completed.sequence < pending.sequence {
                violations += 1;
            }
            let post_terminal = harness
                .facade
                .start(command_request(&harness, &thread_id, &request_id, &message))
                .await
                .expect("post-terminal retry should replay");
            if !post_terminal.replay
                || post_terminal.run_id != accepted.run_id
                || post_terminal.trace_id != accepted.trace_id
            {
                violations += 1;
            }
            let reopened = harness
                .facade
                .get_run_snapshot(&accepted.run_id)
                .await
                .expect("raced record should stay readable");
            if reopened.state != RunLifecycleState::Completed || reopened.ack_required {
                violations += 1;
            }
        }
        assert_eq!(
            violations, 0,
            "phase {phase}: retry race invariants violated {violations} times"
        );
        assert_eq!(
            calls.load(Ordering::Acquire),
            ITERATIONS_PER_PHASE as u64,
            "旧任务的模型调用恰好一次：重试不重入提供者"
        );
        harness.teardown().await;
    }
}

// 场景 7：多任务争用同一执行器不双重占用。
//
// 真实入口：四个显式技能请求争用同一工具，per-tool 许可
// （ToolLimits.max_concurrency == 1）串行化执行；active/peak 计数模式与
// facade_estop_under_load.rs:147-211 相同。
#[tokio::test]
async fn contended_executor_permit_never_double_occupied() {
    trace_sql_if_requested();
    for phase in 0..PHASES {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let executions = Arc::new(AtomicU64::new(0));
        let release = Arc::new(Semaphore::new(0));
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held,
            counters: ProviderCounters {
                calls: calls.clone(),
                entered,
                finished,
            },
        });
        let harness = assemble(
            provider,
            vec![Arc::new(ContendedTool {
                name: MATRIX_CONTENDED_TOOL,
                active: active.clone(),
                peak: peak.clone(),
                executions: executions.clone(),
                release: release.clone(),
            })],
            8,
            2048,
        )
        .await;
        for worker in 0..4 {
            harness
                .ensure_session(&format!("matrix-contend-{worker}"))
                .await;
        }
        for iteration in 0..ITERATIONS_PER_PHASE {
            let requests = (0..4).map(|worker| {
                let mut request = command_request(
                    &harness,
                    &format!("matrix-contend-{worker}"),
                    &format!("matrix-contend-{phase}-{iteration}-{worker}"),
                    "contend for one leaf permit",
                );
                request.skill_invocations = Some(vec![claw_api::SkillInvocation {
                    skill: "matrix_contended".into(),
                    arguments: json!({}),
                }]);
                harness.start_request(request)
            });
            let runs = futures::future::join_all(requests)
                .await
                .into_iter()
                .map(|result| result.run_id)
                .collect::<Vec<_>>();
            tokio::time::timeout(SYNC_DEADLINE, async {
                while active.load(Ordering::Acquire) != 1
                    || harness.facade.resource_snapshot().active != 4
                {
                    for run in &runs {
                        let snapshot = harness.facade.get_run_snapshot(run).await.unwrap();
                        assert!(
                            !snapshot.state.is_terminal() && !snapshot.recovery_required,
                            "contended request failed before release: phase={phase} iteration={iteration} run={run} state={:?} error={:?} pending={:?}",
                            snapshot.state, snapshot.error, snapshot.pending_action
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("four requests must contend while one leaf holds its permit");
            assert_eq!(executions.load(Ordering::Acquire), (iteration * 4) as u64);
            release.add_permits(4);
            for run in runs {
                assert!(
                    wait_for_state(
                        &harness.facade,
                        &run,
                        &[RunLifecycleState::CompletedPendingAck]
                    )
                    .await
                    .is_some()
                );
                harness.acknowledge(&run).await;
            }
            assert_eq!(
                peak.load(Ordering::Acquire),
                1,
                "no two leaves may hold the one tool permit"
            );
            assert_eq!(active.load(Ordering::Acquire), 0);
            assert_eq!(
                executions.load(Ordering::Acquire),
                ((iteration + 1) * 4) as u64
            );
        }
        assert_eq!(
            calls.load(Ordering::Acquire),
            0,
            "explicit contention must never call a model"
        );
        harness.teardown().await;
    }
}

// 场景 8：ack/cancel/维护并发无错误持久化。
//
// 真实入口：facade.acknowledge（托管路径内建 5 次 100ms 有界重试，
// facade.rs:3646-3677）+ facade.cancel + services.maintenance_once
// （services.rs:1161）三方并发。不变量：每条记录的终态与 ack_required 配
// 对一致（facade.rs:3766-3768 规则）；ack/cancel 失败只以类型化错误呈现，
// 绝不出现持久化不完整（Incomplete 会把 phase 打到 Quiescing，
// facade.rs:3691-3701，因此 phase 停留在 Running 也是不变量之一）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ack_cancel_maintenance_concurrency_keeps_durable_records_consistent() {
    let mut random = FixedRandom::new(0x5EED_2026_1117_0008);
    let mut violations = 0usize;
    let mut maintenance_failures = 0u64;
    for phase in 0..RECORD_PHASES {
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held: Arc::clone(&held),
            counters: ProviderCounters {
                calls,
                entered: Arc::clone(&entered),
                finished,
            },
        });
        let harness = assemble(provider, Vec::new(), 4, 2048).await;
        let thread_id = format!("matrix-ackcancel-{phase}");
        harness.ensure_session(&thread_id).await;

        // 并发维护负载：与千次竞争测试相同的 maintenance_once 循环。
        let maintenance_stop = Arc::new(AtomicBool::new(false));
        let phase_maintenance_failures = Arc::new(AtomicU64::new(0));
        let maintenance_worker = {
            let services = Arc::clone(&harness.services);
            let stop = Arc::clone(&maintenance_stop);
            let failures = Arc::clone(&phase_maintenance_failures);
            tokio::spawn(async move {
                while !stop.load(Ordering::Acquire) {
                    if services.maintenance_once().await.is_err() {
                        failures.fetch_add(1, Ordering::AcqRel);
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            })
        };

        for index in 0..RECORDS_PER_PHASE {
            let n = phase * RECORDS_PER_PHASE + index;
            let request_id = format!("matrix-ackcancel-{n}");
            let message = format!("matrix ack/cancel/maintenance race {n}");
            let cancel_first = random.coin();
            let accepted = if n.is_multiple_of(2) {
                // 完成腿：终态后 ack 与 cancel 并发。
                held.send_replace(false);
                harness
                    .facade
                    .start(command_request(&harness, &thread_id, &request_id, &message))
                    .await
                    .expect("settling record should start")
            } else {
                // 取消腿：Running 中 cancel 与 ack 并发。
                held.send_replace(true);
                let entered_snapshot = entered.load(Ordering::Acquire);
                let accepted = harness
                    .facade
                    .start(command_request(&harness, &thread_id, &request_id, &message))
                    .await
                    .expect("held record should start");
                if tokio::time::timeout(SYNC_DEADLINE, async {
                    while entered.load(Ordering::Acquire) < entered_snapshot + 1 {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                })
                .await
                .is_err()
                {
                    violations += 1;
                    continue;
                }
                accepted
            };
            let run_id = accepted.run_id.clone();
            if !n.is_multiple_of(2) {
                // 取消腿的固定同步点已在上面的 entered 等待中完成；完成腿按
                // 本场景注释（"终态后 ack 与 cancel 并发"）先等终态落定，再
                // 并发提交 ack 与 cancel。
            } else if tokio::time::timeout(
                SYNC_DEADLINE,
                wait_for_state(
                    &harness.facade,
                    &run_id,
                    &[RunLifecycleState::CompletedPendingAck],
                ),
            )
            .await
            .is_err()
            {
                violations += 1;
                continue;
            }

            let (ack, cancel) = if cancel_first {
                let (cancel, ack) = tokio::join!(
                    harness.facade.cancel(&run_id, "matrix race cancel"),
                    harness.facade.acknowledge(&run_id)
                );
                (ack, cancel)
            } else {
                tokio::join!(
                    harness.facade.acknowledge(&run_id),
                    harness.facade.cancel(&run_id, "matrix race cancel")
                )
            };
            if n.is_multiple_of(2) {
                // 完成腿：ack 成功，cancel 得到类型化"已终态"拒绝。
                if ack.is_err() {
                    violations += 1;
                    eprintln!(
                        "DIAG-ACKC[complete] n={n} ack err: {:?}",
                        ack.as_ref().unwrap_err()
                    );
                }
                match cancel {
                    Err(RuntimeFacadeError::Claw(ClawError::Config(_))) => {}
                    _ => violations += 1,
                }
                match wait_for_state(&harness.facade, &run_id, &[RunLifecycleState::Completed])
                    .await
                {
                    Some(snapshot)
                        if snapshot.state == RunLifecycleState::Completed
                            && !snapshot.ack_required => {}
                    _ => violations += 1,
                }
            } else {
                // 取消腿：cancel 成功，ack 得到类型化"未在等待确认"拒绝。
                if cancel.is_err() {
                    violations += 1;
                    eprintln!(
                        "DIAG-ACKC[cancel] n={n} cancel err: {:?}",
                        cancel.as_ref().unwrap_err()
                    );
                }
                match ack {
                    Err(RuntimeFacadeError::Claw(ClawError::Config(_))) => {}
                    _ => violations += 1,
                }
                match wait_for_state(&harness.facade, &run_id, &[RunLifecycleState::Cancelled])
                    .await
                {
                    Some(snapshot) if snapshot.state == RunLifecycleState::Cancelled => {}
                    _ => violations += 1,
                }
                held.send_replace(false);
            }

            // 无错误持久化：phase 停留在 Running（Incomplete 持久化会把
            // phase 打到 Quiescing）。
            match harness.facade.lifecycle().await {
                Ok(lifecycle) if lifecycle.phase == LifecyclePhase::Running => {}
                other => {
                    violations += 1;
                    eprintln!("unexpected lifecycle phase after concurrent ack/cancel: {other:?}");
                }
            }
        }
        maintenance_stop.store(true, Ordering::Release);
        let _ = maintenance_worker.await;
        maintenance_failures += phase_maintenance_failures.load(Ordering::Acquire);
        harness.teardown().await;
    }
    assert_eq!(
        violations, 0,
        "ack/cancel/maintenance 并发不变量违反 {violations} 次"
    );
    assert_eq!(maintenance_failures, 0, "并发维护不得报错");
}

// 场景 9：成功/失败/取消并发终态只有一个持久化裁决。
//
// 真实入口：终态守卫在持久层（session.rs:3258）与 terminal_claimed
// （facade.rs:2472，facade.rs:2794 检查）。三种终态来源按固定次序轮转，
// 并发 ack/cancel 竞争，每个运行记录唯一且稳定的终态。
/// 待设计裁决：失败腿要求运行 Failed、一次 provider 调用，
/// 与当前结构化只读工具错误允许预算内纠错的语义冲突。
/// 2026-11-17 历史复测失败腿为两次 provider 调用、CompletedPendingAck；
/// 每失败迭代三项违反（17×3=51），该历史结果不作为本轮测量。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_terminal_adjudication_persists_exactly_one_verdict() {
    for phase in 0..PHASES {
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held: Arc::clone(&held),
            counters: ProviderCounters {
                calls: Arc::clone(&calls),
                entered: Arc::clone(&entered),
                finished,
            },
        });
        let probe_executions = Arc::new(AtomicU64::new(0));
        let fail_executions = Arc::new(AtomicU64::new(0));
        let harness = assemble(
            provider,
            vec![
                Arc::new(CountingOkTool {
                    name: MATRIX_PROBE_TOOL,
                    executions: Arc::clone(&probe_executions),
                }),
                Arc::new(CountingFailTool {
                    name: MATRIX_FAIL_RO_TOOL,
                    executions: Arc::clone(&fail_executions),
                }),
            ],
            4,
            2048,
        )
        .await;
        harness
            .facade
            .load_skill_sequences(&serial_sequence_toml())
            .await
            .unwrap();
        let thread_id = format!("matrix-verdict-{phase}");
        harness.ensure_session(&thread_id).await;

        let mut violations = 0usize;
        for iteration in 0..ITERATIONS_PER_PHASE {
            let request_id = format!("matrix-verdict-{phase}-{iteration}");
            let leg = iteration % 3;
            let message = format!("matrix verdict {phase}-{iteration}");
            held.send_replace(leg == 2);
            let calls_before = calls.load(Ordering::Acquire);
            let entered_snapshot = entered.load(Ordering::Acquire);
            let accepted = if leg == 1 {
                harness
                    .facade
                    .dispatch_skill_sequence("matrix_serial")
                    .await
                    .unwrap()
            } else {
                harness
                    .facade
                    .start(command_request(&harness, &thread_id, &request_id, &message))
                    .await
                    .expect("verdict run should start")
            };
            let run_id = accepted.run_id.clone();
            if leg == 2 {
                // 取消腿的固定同步点：模型调用停在提供者闸门上。
                if tokio::time::timeout(SYNC_DEADLINE, async {
                    while entered.load(Ordering::Acquire) < entered_snapshot + 1 {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                })
                .await
                .is_err()
                {
                    violations += 1;
                }
            }
            match leg {
                0 => {
                    // 成功裁决：终态后 ack 与 cancel 并发，终态唯一且稳定。
                    if wait_for_state(
                        &harness.facade,
                        &run_id,
                        &[RunLifecycleState::CompletedPendingAck],
                    )
                    .await
                    .is_none()
                    {
                        violations += 1;
                    }
                    let (ack, cancel) = tokio::join!(
                        harness.facade.acknowledge(&run_id),
                        harness.facade.cancel(&run_id, "matrix verdict cancel")
                    );
                    if ack.is_err() {
                        violations += 1;
                    }
                    match cancel {
                        Err(RuntimeFacadeError::Claw(ClawError::Config(_))) => {}
                        _ => violations += 1,
                    }
                    match wait_for_state(&harness.facade, &run_id, &[RunLifecycleState::Completed])
                        .await
                    {
                        Some(snapshot)
                            if snapshot.state == RunLifecycleState::Completed
                                && !snapshot.ack_required => {}
                        _ => violations += 1,
                    }
                }
                1 => {
                    // 失败裁决：失败后 cancel 与 ack 都只给出类型化拒绝。
                    if wait_for_state(&harness.facade, &run_id, &[RunLifecycleState::Failed])
                        .await
                        .is_none()
                    {
                        violations += 1;
                    }
                    match harness
                        .facade
                        .cancel(&run_id, "matrix verdict cancel")
                        .await
                    {
                        Err(RuntimeFacadeError::Claw(ClawError::Config(_))) => {}
                        _ => violations += 1,
                    }
                    match harness.facade.acknowledge(&run_id).await {
                        Err(RuntimeFacadeError::Claw(ClawError::Config(_))) => {}
                        _ => violations += 1,
                    }
                }
                _ => {
                    // 取消裁决：Running 中取消，ack 给出类型化拒绝。
                    if let Err(error) = harness
                        .facade
                        .cancel(&run_id, "matrix verdict cancel")
                        .await
                    {
                        violations += 1;
                        eprintln!("cancel leg was refused: {error}");
                    }
                    match harness.facade.acknowledge(&run_id).await {
                        Err(RuntimeFacadeError::Claw(ClawError::Config(_))) => {}
                        _ => violations += 1,
                    }
                    held.send_replace(false);
                    if wait_for_state(&harness.facade, &run_id, &[RunLifecycleState::Cancelled])
                        .await
                        .is_none()
                    {
                        violations += 1;
                    }
                }
            }
            // 终态唯一且稳定：连续两次读取给出同一终态。
            let first_read = harness.facade.get_run_snapshot(&run_id).await;
            let second_read = harness.facade.get_run_snapshot(&run_id).await;
            match (first_read, second_read) {
                (Ok(first), Ok(second))
                    if first.state == second.state && second.state.is_terminal() => {}
                _ => violations += 1,
            }
            if calls.load(Ordering::Acquire) != calls_before + u64::from(leg != 1) {
                violations += 1;
            }
        }
        assert_eq!(
            violations, 0,
            "phase {phase}: terminal adjudication invariants violated {violations} times"
        );
        // 失败腿的工具调用数：0..50 中 n % 3 == 1 的迭代共 17 个。
        assert_eq!(
            fail_executions.load(Ordering::Acquire),
            17,
            "失败腿每个迭代恰好一次失败工具调用"
        );
        assert_eq!(
            probe_executions.load(Ordering::Acquire),
            17,
            "失败腿的首步执行一次，后续步零执行"
        );
        harness.teardown().await;
    }
}

// 场景 10（可构造主体）：服务关闭时存在 Running 任务要有界退出。
//
// 真实入口：facade.shutdown 的 drain 把每个非终态运行经
// cancel_run(.., "runtime shutdown drain") 在共享预算内取消
// （facade.rs:4616-4621）。20 个短命 runtime 阶段 × 每阶段 5 个挂起运行
// = 100 个有界退出单元。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_with_running_runs_exits_bounded_and_settles_cancelled() {
    let mut violations = 0usize;
    let mut preserved_failure = false;
    for phase in 0..SHUTDOWN_PHASES {
        let phase_start_violations = violations;
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held: Arc::clone(&held),
            counters: ProviderCounters {
                calls,
                entered: Arc::clone(&entered),
                finished,
            },
        });
        let mut harness = assemble(provider, Vec::new(), 8, 2048).await;
        let thread_id = format!("matrix-shutdown-{phase}");
        harness.ensure_session(&thread_id).await;
        held.send_replace(true);

        let mut run_ids = Vec::with_capacity(RUNS_PER_SHUTDOWN);
        for index in 0..RUNS_PER_SHUTDOWN {
            let accepted = harness
                .facade
                .start(command_request(
                    &harness,
                    &thread_id,
                    &format!("matrix-shutdown-{phase}-{index}"),
                    "held run for bounded shutdown",
                ))
                .await
                .expect("held run should start before shutdown");
            run_ids.push(accepted.run_id);
        }
        // 固定同步点：所有模型调用都停在提供者闸门上。
        tokio::time::timeout(SYNC_DEADLINE, async {
            while entered.load(Ordering::Acquire) < RUNS_PER_SHUTDOWN {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("all held runs should park inside the model call");

        let shutdown_started = Instant::now();
        let facade_for_shutdown = Arc::clone(&harness.facade);
        let shutdown_task = tokio::spawn(async move {
            let body_entry_offset = shutdown_started.elapsed();
            let result = facade_for_shutdown.shutdown().await;
            (result, body_entry_offset, shutdown_started.elapsed())
        });
        let mut observations = Vec::with_capacity(RUNS_PER_SHUTDOWN);
        let mut observation_failures = 0usize;

        // 有界观察：每个 Running 任务必须在存储关闭前先落地 Cancelled。
        for run_id in &run_ids {
            let facade_for_poll = Arc::clone(&harness.facade);
            let run_id_for_poll = run_id.clone();
            let mut polls = 0usize;
            let mut last_snapshot = None;
            let mut read_error = None;
            let observed = tokio::time::timeout(SETTLE_DEADLINE, async {
                loop {
                    polls += 1;
                    match facade_for_poll.get_run_snapshot(&run_id_for_poll).await {
                        Ok(snapshot) => {
                            let cancelled = snapshot.state == RunLifecycleState::Cancelled;
                            last_snapshot =
                                Some((snapshot.state, snapshot.sequence, snapshot.updated_at));
                            if cancelled {
                                return true;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        Err(error) => {
                            read_error = Some(error.to_string());
                            return false;
                        }
                    }
                }
            })
            .await;
            let timed_out = observed.is_err();
            let observed = observed.unwrap_or(false);
            if !observed {
                violations += 1;
                observation_failures += 1;
            }
            observations.push(json!({
                "run_id": run_id, "observed": observed, "polls": polls,
                "last_snapshot": last_snapshot, "read_error": read_error,
                "timed_out": timed_out, "observed_end_ms": shutdown_started.elapsed().as_millis()
            }));
        }
        let observe_end = shutdown_started.elapsed();
        // 释放挂起的提供者工作器：取消后的分离工作器得以收尾。
        held.send_replace(false);
        let provider_release = shutdown_started.elapsed();
        let returned = tokio::time::timeout(Duration::from_secs(10), shutdown_task).await;
        let join_end = shutdown_started.elapsed();
        let body_offsets = returned.as_ref().ok().and_then(|joined| {
            joined
                .as_ref()
                .ok()
                .map(|(_, entry, returned)| (entry.as_millis(), returned.as_millis()))
        });
        let returned_diagnostic = format!("{returned:?}");
        let mut shutdown_failures = 0usize;
        match returned {
            Ok(Ok((Ok(()), _, _))) => {}
            other => {
                violations += 1;
                shutdown_failures += 1;
                eprintln!("bounded shutdown returned an unexpected result: {other:?}");
            }
        }
        let mut elapsed_failures = 0usize;
        if shutdown_started.elapsed() > Duration::from_secs(9) {
            violations += 1;
            elapsed_failures += 1;
        }
        eprintln!(
            "workflow_shutdown_phase={}",
            json!({
                "phase": phase, "observations": observations,
                "observation_failed": observation_failures != 0,
                "shutdown_unexpected": shutdown_failures != 0,
                "elapsed_over_9s": elapsed_failures != 0,
                "observation_failures": observation_failures,
                "shutdown_failures": shutdown_failures, "elapsed_failures": elapsed_failures,
                "phase_violations": violations - phase_start_violations,
                "returned": returned_diagnostic, "body_offsets_ms": body_offsets,
                "observe_end_ms": observe_end.as_millis(),
                "provider_release_ms": provider_release.as_millis(),
                "join_end_ms": join_end.as_millis()
            })
        );
        if violations != phase_start_violations && !preserved_failure {
            eprintln!(
                "workflow shutdown phase {phase} maintenance: {:?}",
                harness.facade.maintenance_status()
            );
            if let Some(directory) = harness.directory.take() {
                eprintln!(
                    "preserved first shutdown fixture for phase {phase}: {}",
                    directory.keep().display()
                );
                preserved_failure = true;
            }
        }
        // facade.shutdown 已通过 shutdown_with_snapshot 关闭共享运行时
        // （facade.rs:4860-4871），此处不再重复调用 services.shutdown。
        drop(harness);
    }
    assert_eq!(
        violations, 0,
        "shutdown bounded-exit invariants violated {violations} times"
    );
}

// 场景 11：SSE 断线后重连可获取已提交终态。
//
// 真实入口：subscribe（facade.rs:2095）后立刻丢弃接收端模拟断线；重连时
// get_run_snapshot（facade.rs:3873）给终态，runtime_events_page
// （facade.rs:3894-3920）给连续持久事件页（页内连续性由 session.rs:3884
// 起的查询强制）。ack 之后事件细节被清理（facade.rs:3816-3824），重连契
// 约变为 resync_required + 快照终态（session.rs:332-340）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_after_disconnect_reads_committed_terminal_state() {
    for phase in 0..PHASES {
        let (held, calls, entered, finished) = held_answer_channel();
        let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
            held,
            counters: ProviderCounters {
                calls: Arc::clone(&calls),
                entered,
                finished,
            },
        });
        let harness = assemble(provider, Vec::new(), 4, 2048).await;
        let thread_id = format!("matrix-reconnect-{phase}");
        harness.ensure_session(&thread_id).await;

        let mut violations = 0usize;
        for iteration in 0..ITERATIONS_PER_PHASE {
            let request_id = format!("matrix-reconnect-{phase}-{iteration}");
            // 断线：订阅后立刻丢弃。
            drop(harness.facade.subscribe());
            let mut committed_events = harness.facade.subscribe();
            let accepted = harness
                .facade
                .start(command_request(
                    &harness,
                    &thread_id,
                    &request_id,
                    "run for reconnect reading",
                ))
                .await
                .expect("reconnect run should start");
            let Some(pending) = wait_for_state(
                &harness.facade,
                &accepted.run_id,
                &[RunLifecycleState::CompletedPendingAck],
            )
            .await
            else {
                violations += 1;
                continue;
            };
            if pending.state != RunLifecycleState::CompletedPendingAck {
                violations += 1;
            }

            // Completed and AckRequired commit separately; compare readers after the final marker.
            let (completion_sequence, terminal_sequence) =
                tokio::time::timeout(SETTLE_DEADLINE, async {
                    let mut completion_sequence = None;
                    loop {
                        let event = committed_events
                            .recv()
                            .await
                            .expect("terminal durability observer must remain available");
                        if event.run_id.as_deref() != Some(accepted.run_id.as_str()) {
                            continue;
                        }
                        match event.kind {
                            RuntimeEventKind::Completed { .. } => {
                                assert_eq!(event.state, RunLifecycleState::CompletedPendingAck);
                                completion_sequence = Some(event.sequence);
                            }
                            RuntimeEventKind::AckRequired => {
                                assert_eq!(event.state, RunLifecycleState::CompletedPendingAck);
                                break (
                                    completion_sequence
                                        .expect("completion must commit before AckRequired"),
                                    event.sequence,
                                );
                            }
                            _ => {}
                        }
                    }
                })
                .await
                .expect("the final terminal marker must settle within the original deadline");
            assert_eq!(completion_sequence.checked_add(1), Some(terminal_sequence));
            assert!(pending.sequence <= terminal_sequence);
            drop(committed_events);

            // 重连：重新订阅 + 快照 + 持久事件页。
            let _reconnected = harness.facade.subscribe();
            let snapshot = harness
                .facade
                .get_run_snapshot(&accepted.run_id)
                .await
                .expect("reconnected snapshot should read");
            if snapshot.state != RunLifecycleState::CompletedPendingAck {
                violations += 1;
            }
            assert_eq!(snapshot.sequence, terminal_sequence);
            let page = harness
                .facade
                .runtime_events_page(&accepted.run_id, 0, 16, 64 * 1024)
                .await
                .expect("reconnected event page should read");
            if page.resync_required || page.has_more {
                violations += 1;
            }
            match (page.events.first(), page.events.last()) {
                (Some(first), Some(last)) => {
                    if last.state != RunLifecycleState::CompletedPendingAck {
                        violations += 1;
                    }
                    if page.next_sequence != snapshot.sequence {
                        violations += 1;
                    }
                    let contiguous = page
                        .events
                        .windows(2)
                        .all(|pair| pair[1].sequence == pair[0].sequence + 1);
                    if !contiguous || first.sequence + page.events.len() as u64 - 1 != last.sequence
                    {
                        violations += 1;
                    }
                }
                _ => violations += 1,
            }

            // ack 后再重连：事件细节已清理，重连契约变为快照重同步。
            if let Err(error) = harness.facade.acknowledge(&accepted.run_id).await {
                violations += 1;
                eprintln!("reconnect run acknowledgment failed: {error}");
            }
            let completed = harness
                .facade
                .get_run_snapshot(&accepted.run_id)
                .await
                .expect("post-ack snapshot should read");
            if completed.state != RunLifecycleState::Completed {
                violations += 1;
            }
            let page_after = harness
                .facade
                .runtime_events_page(&accepted.run_id, 0, 16, 64 * 1024)
                .await
                .expect("post-ack event page should read");
            if !page_after.resync_required {
                violations += 1;
            }
        }
        assert_eq!(
            violations, 0,
            "phase {phase}: reconnect invariants violated {violations} times"
        );
        assert_eq!(
            calls.load(Ordering::Acquire),
            ITERATIONS_PER_PHASE as u64,
            "每个断线前的运行恰好一次模型调用"
        );
        harness.teardown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_agents_pause_resume_and_run_cancellation_are_isolated() {
    let (held, calls, entered, finished) = held_answer_channel();
    held.send_replace(true);
    let provider: Arc<dyn Provider> = Arc::new(HeldAnswerProvider {
        held: Arc::clone(&held),
        counters: ProviderCounters {
            calls: Arc::clone(&calls),
            entered: Arc::clone(&entered),
            finished: Arc::clone(&finished),
        },
    });
    let harness = assemble(provider, Vec::new(), 4, 32).await;
    let agent_a = harness
        .facade
        .create_agent(Some("matrix-agent-a".into()), Some("Agent A".into()), None)
        .await
        .expect("first named agent should be created");
    let agent_b = harness
        .facade
        .create_agent(Some("matrix-agent-b".into()), Some("Agent B".into()), None)
        .await
        .expect("second named agent should be created");
    for thread_id in ["named-a", "named-b", "named-paused", "named-peer"] {
        harness.ensure_session(thread_id).await;
    }
    let mut request_a = command_request(&harness, "named-a", "named-request-a", "first A task");
    request_a.agent_id = Some(agent_a.id.clone());
    let mut request_b = command_request(&harness, "named-b", "named-request-b", "first B task");
    request_b.agent_id = Some(agent_b.id.clone());
    let (first_a, first_b) = tokio::join!(
        harness.facade.start(request_a),
        harness.facade.start(request_b)
    );
    let first_a = first_a.expect("first named agent should accept work");
    let first_b = first_b.expect("second named agent should accept concurrent work");
    assert_eq!(first_a.agent_id, agent_a.id);
    assert_eq!(first_b.agent_id, agent_b.id);
    assert_ne!(first_a.run_id, first_b.run_id);
    assert_ne!(first_a.trace_id, first_b.trace_id);
    tokio::time::timeout(SYNC_DEADLINE, async {
        while entered.load(Ordering::Acquire) != 2 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("both named agents should park in their provider calls");
    for run in [&first_a, &first_b] {
        wait_for_state(&harness.facade, &run.run_id, &[RunLifecycleState::Running])
            .await
            .expect("each parked run should be running");
    }

    harness
        .facade
        .pause_agent(&agent_a.id)
        .await
        .expect("pausing an agent should preserve its active run");
    assert_eq!(
        harness
            .facade
            .get_run_snapshot(&first_a.run_id)
            .await
            .unwrap()
            .state,
        RunLifecycleState::Running,
        "pausing must not cancel a request already inside the provider"
    );
    let agents = harness.facade.try_list_agents().await.unwrap();
    for (id, status) in [
        (&agent_a.id, claw_runtime::RuntimeAgentStatus::Paused),
        (&agent_b.id, claw_runtime::RuntimeAgentStatus::Running),
    ] {
        let agent = agents.iter().find(|agent| &agent.id == id).unwrap();
        assert_eq!(agent.status, status);
        assert_eq!(agent.active_runs, 1);
    }
    let mut paused_request = command_request(
        &harness,
        "named-paused",
        "named-request-paused",
        "new task for paused agent",
    );
    paused_request.agent_id = Some(agent_a.id.clone());
    let rejected = harness
        .facade
        .start(paused_request.clone())
        .await
        .expect_err("a paused agent must reject new requests");
    assert!(matches!(
        rejected,
        RuntimeFacadeError::Claw(ClawError::Config(message))
            if message.contains("is not accepting new requests")
    ));
    assert!(
        harness
            .services
            .session_manager()
            .get_request("runtime", "named-paused", "named-request-paused")
            .await
            .unwrap()
            .is_none(),
        "a paused-agent rejection must not create a durable claim"
    );
    assert_eq!(calls.load(Ordering::Acquire), 2);
    assert!(matches!(
        harness.facade.archive_agent(&agent_a.id).await,
        Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
            if message.contains("agent has active runs")
    ));

    let mut peer_request = command_request(
        &harness,
        "named-peer",
        "named-request-peer",
        "second B task while A is paused",
    );
    peer_request.agent_id = Some(agent_b.id.clone());
    let second_b = harness
        .facade
        .start(peer_request)
        .await
        .expect("pausing A must not stop B from accepting work");
    assert_eq!(second_b.agent_id, agent_b.id);
    harness.facade.resume_agent(&agent_a.id).await.unwrap();
    let resumed_a = harness
        .facade
        .start(paused_request)
        .await
        .expect("resuming A should admit the previously rejected identity");
    assert!(!resumed_a.replay);
    assert_eq!(resumed_a.agent_id, agent_a.id);
    tokio::time::timeout(SYNC_DEADLINE, async {
        while entered.load(Ordering::Acquire) != 4 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("peer and resumed runs should also park in the provider");
    for run in [&first_a, &first_b, &second_b, &resumed_a] {
        wait_for_state(&harness.facade, &run.run_id, &[RunLifecycleState::Running])
            .await
            .expect("pause/resume must preserve every parked run");
    }
    let active = harness.facade.try_lifecycle().await.unwrap();
    assert_eq!(active.active_runs.len(), 4);
    harness
        .facade
        .cancel(&first_a.run_id, "cancel one named-agent task")
        .await
        .expect("the original named-agent run should cancel");
    let cancelled = wait_for_state(
        &harness.facade,
        &first_a.run_id,
        &[RunLifecycleState::Cancelled],
    )
    .await
    .expect("the original run must durably cancel");
    assert_eq!(cancelled.agent_id, agent_a.id);
    assert_eq!(cancelled.request_id, first_a.request_id);
    assert_eq!(cancelled.thread_id, first_a.thread_id);
    let cancelled_record = harness
        .services
        .session_manager()
        .get_request_by_run("runtime", &first_a.run_id)
        .await
        .unwrap()
        .expect("the cancelled request must remain durably addressable");
    assert_eq!(
        cancelled_record.lifecycle_state,
        RunLifecycleState::Cancelled
    );
    for run in [&first_b, &second_b, &resumed_a] {
        wait_for_state(&harness.facade, &run.run_id, &[RunLifecycleState::Running])
            .await
            .expect("cancelling one run must preserve peers, including the same agent");
    }
    assert_eq!(finished.load(Ordering::Acquire), 0);

    held.send_replace(false);
    for run in [&first_b, &second_b, &resumed_a] {
        let snapshot = wait_for_state(
            &harness.facade,
            &run.run_id,
            &[RunLifecycleState::CompletedPendingAck],
        )
        .await
        .expect("each surviving run should complete with its original identity");
        assert_eq!(snapshot.agent_id, run.agent_id);
        assert_eq!(snapshot.thread_id, run.thread_id);
        assert_eq!(snapshot.request_id, run.request_id);
        assert_eq!(snapshot.trace_id, run.trace_id);
        assert_eq!(snapshot.snapshot_fingerprint, run.snapshot_fingerprint);
        assert!(snapshot.ack_required);
    }
    let lifecycle = harness.facade.try_lifecycle().await.unwrap();
    assert!(lifecycle.active_runs.is_empty());
    assert_eq!(lifecycle.ack_pending_runs.len(), 3);
    harness
        .facade
        .archive_agent(&agent_a.id)
        .await
        .expect("ACK backlog is terminal and must not block archival");
    let mut archived_request = command_request(
        &harness,
        "named-paused",
        "named-request-archived",
        "new task for archived agent",
    );
    archived_request.agent_id = Some(agent_a.id);
    assert!(matches!(
        harness.facade.start(archived_request).await,
        Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
            if message.contains("is not accepting new requests")
    ));
    for run in [&first_b, &second_b, &resumed_a] {
        harness.acknowledge(&run.run_id).await;
    }
    // Cancellation stops the waiter; owned provider work settles after release.
    tokio::time::timeout(SETTLE_DEADLINE, async {
        while finished.load(Ordering::Acquire) != 4
            || harness.facade.controller().active_lease_count() != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all original provider workers and their leases must settle");
    assert_eq!(calls.load(Ordering::Acquire), 4);
    let settled_cancelled = harness
        .services
        .session_manager()
        .get_request_by_run("runtime", &first_a.run_id)
        .await
        .unwrap()
        .expect("provider settlement must preserve the cancelled request");
    assert_eq!(
        settled_cancelled.lifecycle_state,
        RunLifecycleState::Cancelled
    );
    assert_eq!(
        settled_cancelled.last_sequence,
        cancelled_record.last_sequence
    );
    assert_eq!(settled_cancelled.messages, cancelled_record.messages);
    assert!(!settled_cancelled.ack_required);
    let events = harness
        .services
        .session_manager()
        .runtime_events_since("runtime", &first_a.thread_id, &first_a.request_id, 0)
        .await
        .unwrap();
    let terminal = events
        .iter()
        .filter(|event| event.state.is_terminal())
        .collect::<Vec<_>>();
    assert_eq!(
        terminal.len(),
        1,
        "the cancelled run must have one terminal"
    );
    assert_eq!(terminal[0].state, RunLifecycleState::Cancelled);
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.kind, RuntimeEventKind::Completed { .. })),
        "the released provider must not deliver a result after cancellation"
    );
    assert!(
        harness
            .facade
            .try_lifecycle()
            .await
            .unwrap()
            .ack_pending_runs
            .is_empty()
    );
    harness.teardown().await;
}
