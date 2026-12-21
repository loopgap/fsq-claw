//! Facade-level regression for the one-vote-veto line: an emergency stop must
//! never be queued behind ordinary load (ordinary queue, model call, or
//! semaphore holders) at the `RuntimeFacade` boundary.
//!
//! What already guards this today:
//! - kernel level: `robot_simulation_stress` in `tests/robot_brain.rs` holds all
//!   four ordinary tool permits blocked and proves the simulated robot stop
//!   still applies, asserting `safety_starvation == 0`;
//! - controller level: the four emergency-stop ordering tests in
//!   `crates/claw-device-bridge/tests/robot_controller.rs`.
//!
//! Both run below the facade, so neither proves the guarantee once a full
//! runtime assembly is in front of the stop: facade run admission occupied by
//! model calls that never return, plus the same ordinary-tool saturation. That
//! full-load criterion previously existed only as a container experiment; this
//! test uses the production builtin with an isolated Microduck agent peer.
//!
//! Scenario (one `#[tokio::test]`, no sleeps except bounded backstops):
//! 1. ten write runs are started through `RuntimeFacade::start`, each settles
//!    to `CompletedPendingAck` and is acknowledged;
//! 2. the fake provider holds every model call on a watch channel. Two more
//!    runs enter the held model call and never return, and they keep their
//!    admission slots for the rest of the test;
//! 3. a `VoiceSession` queue is filled until its capacity bound rejects a
//!    frame;
//! 4. for eight rounds the ordinary tool lane is saturated with four blocked
//!    dispatches, then an emergency stop is dispatched through
//!    `RuntimeFacade::start_tool`. The stop must complete inside a one
//!    second window while all four holders are still blocked. The shared
//!    admission budget is sized exactly so the two held runs plus the four
//!    blocked dispatches consume every active slot with zero waiting room
//!    (`RuntimeServices` builds the kernel admission from
//!    `agent.max_concurrent_runs` and `runtime.resources.waiting_tasks`, and
//!    the facade run slots are that same budget), and the first round
//!    additionally proves a further `RuntimeFacade::start` is rejected as
//!    `Busy` at that exact moment;
//! 5. the portable `safety_starvation` measurement from
//!    `robot_simulation_stress` is applied per round: the stop must not time
//!    out, must not run after an ordinary holder was evicted or finished, and
//!    must not enter while the ordinary lane is not fully saturated;
//! 6. settlement: both held runs cancel while the model is still held, the
//!    voice turn is interrupted, every blocked dispatch finishes, and no
//!    active counters leak.
//!
//! Out of scope, exactly as in the kernel stress: the audit-log leg of the
//! veto line is not deterministically saturable in-process.

#![cfg(all(feature = "robot", unix))]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::budget::TaskBudget;
use claw_api::extension::ExtensionSockets;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, ExecutionState, FunctionCall, Provider, Response,
    RunLifecycleState, StreamChunk, Tool, ToolCall, ToolExecutionContext, ToolLimits, ToolOutput,
    ToolSemantics,
};
use claw_config::Config;
use claw_runtime::voice::{VoiceError, VoiceFrame, VoiceLimits, VoiceSession};
use claw_runtime::{
    GraphOutcome, GraphWriteStage, RuntimeController, RuntimeFacade, RuntimeProfile,
    RuntimeServices,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, Semaphore, watch};

const THREAD_ID: &str = "facade-estop-load";
const FACADE_NORMAL_TOOL: &str = "facade_normal_load";
const FACADE_ESTOP_TOOL: &str = claw_api::microduck::MOTION_TOOL;
const WRITE_RUNS: usize = 10;
const STALLED_RUNS: usize = 2;
const ESTOP_ITERATIONS: usize = 8;
/// Matches the four permits of the kernel stress ordinary tool.
const NORMAL_WIDTH: usize = 4;
/// Same bounded window the kernel stress grants a safety action.
const ESTOP_DEADLINE: Duration = Duration::from_secs(1);
const SATURATION_DEADLINE: Duration = Duration::from_secs(1);
const SETTLE_DEADLINE: Duration = Duration::from_secs(5);

type ToolRequestResult = Result<(String, GraphOutcome), claw_runtime::RuntimeFacadeError>;

#[derive(Default)]
struct ToolRequestProgress {
    started: AtomicBool,
    accepted: OnceLock<(String, String)>,
}

/// Fake provider: every model call registers and then parks on a watch
/// channel until the test flips it, mirroring the held-stream leg of the
/// container experiment.
struct HeldModelProvider {
    held: Arc<watch::Sender<bool>>,
    entered: Arc<AtomicUsize>,
    finished: Arc<AtomicUsize>,
}

struct HeldModelCallGuard(Arc<AtomicUsize>);

impl Drop for HeldModelCallGuard {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct ActiveToolCallGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveToolCallGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[async_trait]
impl Provider for HeldModelProvider {
    fn name(&self) -> &'static str {
        "facade-estop-held-model"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        let mut held = self.held.subscribe();
        // Cancellation settles a call even when it never returns a response.
        let _settled = HeldModelCallGuard(Arc::clone(&self.finished));
        self.entered.fetch_add(1, Ordering::SeqCst);
        while *held.borrow_and_update() {
            if held.changed().await.is_err() {
                break;
            }
        }
        Ok(Response {
            content: Some("held-model-released".to_string()),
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
            "held model streaming is disabled; the test holds chat() instead".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["facade-estop-held-model".to_string()])
    }
}

/// Ordinary load tool shaped like the kernel stress tool: four concurrent
/// executions hold every per-tool permit and park on a semaphore the test
/// releases explicitly.
struct FacadeNormalLoadTool {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Semaphore>,
    entered_by_worker: Arc<[AtomicBool; NORMAL_WIDTH]>,
}

impl FacadeNormalLoadTool {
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
impl Tool for FacadeNormalLoadTool {
    fn name(&self) -> &str {
        FACADE_NORMAL_TOOL
    }

    fn description(&self) -> &str {
        "test-only ordinary load that parks while holding its tool permit"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits {
            max_concurrency: NORMAL_WIDTH,
            ..ToolLimits::default()
        }
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        let _active = ActiveToolCallGuard(&self.active);
        self.record_peak(active);
        self.entered.notify_one();
        self.release
            .acquire()
            .await
            .map(|permit| {
                // Each permit is a one-shot release token; forgetting it keeps
                // the harness in control of exactly one permit per blocked
                // worker, the way the kernel stress releases ordinary work.
                permit.forget();
                "ordinary-load-applied".to_string()
            })
            .map_err(|_| ClawError::ResourceLimit("ordinary release closed".into()))
    }

    async fn execute_output_with_context(
        &self,
        arguments: serde_json::Value,
        context: &ToolExecutionContext,
    ) -> claw_api::Result<ToolOutput> {
        let worker = context
            .action_id
            .rsplit_once('-')
            .and_then(|(_, worker)| worker.parse::<usize>().ok())
            .expect("the test action must identify its original worker");
        self.entered_by_worker[worker].store(true, Ordering::Release);
        self.execute_output(arguments).await
    }
}

struct RobotPeer {
    socket: std::path::PathBuf,
    task: tokio::task::JoinHandle<usize>,
}

impl Drop for RobotPeer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn robot_peer(
    root: &std::path::Path,
    normal_active: Arc<AtomicUsize>,
    entry_unsaturated: Arc<AtomicBool>,
) -> RobotPeer {
    let socket = root.join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let task = tokio::spawn(async move {
        for _ in 0..ESTOP_ITERATIONS {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            for method in ["agent.observe", "agent.acquire", "agent.stop"] {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                let result = match method {
                    "agent.observe" => {
                        json!({"session":"test-session", "observation":1, "captured_ms":1})
                    }
                    "agent.acquire" => {
                        json!({"session":"test-session", "lease":"test-lease", "expires_ms":1000})
                    }
                    _ => {
                        if normal_active.load(Ordering::Acquire) != NORMAL_WIDTH {
                            entry_unsaturated.store(true, Ordering::Release);
                        }
                        json!({"accepted":true,"action_id":request["params"]["action_id"],"sequence":1})
                    }
                };
                let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
                stream
                    .get_mut()
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
        ESTOP_ITERATIONS
    });
    RobotPeer { socket, task }
}

async fn wait_for_run_state(
    facade: &Arc<RuntimeFacade>,
    run_id: &str,
    expected: RunLifecycleState,
) {
    tokio::time::timeout(SETTLE_DEADLINE, async {
        loop {
            let snapshot = facade
                .get_run_snapshot(run_id)
                .await
                .expect("run snapshot should stay readable");
            if snapshot.state == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("run {run_id} never reached {expected:?}"));
}

async fn run_tool_request(
    facade: &Arc<RuntimeFacade>,
    request_id: String,
    goal: &str,
    call: ToolCall,
    progress: Option<&ToolRequestProgress>,
) -> ToolRequestResult {
    let started = Instant::now();
    let started_at_utc = chrono::Utc::now();
    let identity = request_id.clone();
    if let Some(progress) = progress {
        progress.started.store(true, Ordering::Release);
    }
    let accepted = facade
        .start_tool(
            CommandRequest {
                thread_id: THREAD_ID.into(),
                request_id,
                user_message: goal.into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
                skill_invocations: None,
            },
            call,
        )
        .await?;
    if let Some(progress) = progress {
        progress
            .accepted
            .set((accepted.run_id.clone(), accepted.trace_id.clone()))
            .expect("each original request is admitted only once");
    }
    if matches!(
        std::env::var("FSQ_FACADE_ESTOP_METRICS").as_deref(),
        Ok("1")
    ) {
        println!(
            "facade_tool_admission={}",
            json!({"request_id":identity, "run_id":accepted.run_id, "trace_id":accepted.trace_id,
                   "snapshot_fingerprint":accepted.snapshot_fingerprint, "replay":accepted.replay,
                   "started_at_utc":started_at_utc, "accepted_at_utc":chrono::Utc::now(),
                   "elapsed_ms":started.elapsed().as_millis()})
        );
    }
    wait_for_run_state(
        facade,
        &accepted.run_id,
        RunLifecycleState::CompletedPendingAck,
    )
    .await;
    let outcome = facade.tool_outcome(&accepted.run_id).await?;
    Ok((accepted.run_id, outcome))
}

async fn settle_failed_round(
    facade: &Arc<RuntimeFacade>,
    ordinary: Vec<tokio::task::JoinHandle<ToolRequestResult>>,
    normal_release: &Semaphore,
    hold_sender: &watch::Sender<bool>,
    robot: &mut RobotPeer,
) {
    normal_release.add_permits(NORMAL_WIDTH);
    for (worker, mut task) in ordinary.into_iter().enumerate() {
        match tokio::time::timeout(SETTLE_DEADLINE, &mut task).await {
            Ok(outcome) => eprintln!("ordinary worker {worker}: {outcome:?}"),
            Err(_) => {
                task.abort();
                eprintln!("ordinary worker {worker} aborted: {:?}", task.await);
            }
        }
    }
    hold_sender.send_replace(false);
    eprintln!("failed fixture shutdown: {:?}", facade.shutdown().await);
    robot.task.abort();
    let _ = (&mut robot.task).await;
    let resources = facade.resource_snapshot();
    eprintln!(
        "failed fixture resources: active={} waiting={}",
        resources.active, resources.waiting,
    );
}

fn percentile(sorted_samples: &[f64], percentile: f64) -> f64 {
    if sorted_samples.is_empty() {
        return 0.0;
    }
    let rank = (sorted_samples.len() as f64 * percentile).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted_samples.len() - 1);
    sorted_samples[index]
}

#[tokio::test]
async fn facade_emergency_stop_is_not_queued_behind_ordinary_load() {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-facade-estop-{}",
        uuid::Uuid::new_v4()
    ));
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    // The kernel admission budget is built from these two values and the
    // facade run slots share it with ordinary GraphRunner dispatches. Size it
    // exactly: the two held model runs plus the four blocked ordinary
    // dispatches consume every active slot (still below the default
    // active_tasks ceiling, so no clamping), and nothing may wait. The
    // emergency stop must therefore run while the shared budget is fully
    // consumed.
    config.agent.max_concurrent_runs = STALLED_RUNS + NORMAL_WIDTH;
    config.runtime.resources.waiting_tasks = 0;

    let entered = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let (hold_channel, _hold_receiver) = watch::channel(false);
    let hold_sender = Arc::new(hold_channel);
    let provider: Arc<dyn Provider> = Arc::new(HeldModelProvider {
        held: Arc::clone(&hold_sender),
        entered: Arc::clone(&entered),
        finished: Arc::clone(&finished),
    });

    let normal_active = Arc::new(AtomicUsize::new(0));
    let normal_peak = Arc::new(AtomicUsize::new(0));
    let normal_entered = Arc::new(Notify::new());
    let normal_release = Arc::new(Semaphore::new(0));
    let normal_entered_by_worker = Arc::new(std::array::from_fn(|_| AtomicBool::new(false)));
    let entry_unsaturated = Arc::new(AtomicBool::new(false));
    std::fs::create_dir_all(&root).unwrap();
    let health_socket = root.join("health.sock");
    let _health_listener = tokio::net::UnixListener::bind(&health_socket).unwrap();
    let mut robot = robot_peer(&root, normal_active.clone(), entry_unsaturated.clone()).await;
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(FacadeNormalLoadTool {
        active: Arc::clone(&normal_active),
        peak: Arc::clone(&normal_peak),
        entered: Arc::clone(&normal_entered),
        release: Arc::clone(&normal_release),
        entered_by_worker: Arc::clone(&normal_entered_by_worker),
    })];

    let services = Arc::new(
        RuntimeServices::start_with_extension(
            &config,
            RuntimeProfile::PcAgent,
            Some(Arc::new(
                claw_microduck::MicroduckExtensionImpl::health_and_motion().unwrap(),
            )),
            ExtensionSockets {
                health: Some(health_socket),
                agent: Some(robot.socket.clone()),
            },
            vec!["device-read".into(), "device-write".into()],
            tools,
        )
        .await
        .expect("shared runtime should start"),
    );
    services
        .session_manager()
        .ensure_session(THREAD_ID, "Facade emergency stop under load")
        .await
        .expect("session should exist");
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
    let fingerprint = facade.current_snapshot().fingerprint.clone();

    let start_run = |facade: &Arc<RuntimeFacade>, request_id: &str| {
        let facade = Arc::clone(facade);
        let fingerprint = fingerprint.clone();
        let request_id = request_id.to_string();
        async move {
            facade
                .start(CommandRequest {
                    skill_invocations: None,
                    thread_id: THREAD_ID.to_string(),
                    request_id,
                    user_message: "hold the model under load".to_string(),
                    snapshot_fingerprint: fingerprint,
                    agent_id: None,
                    input_parts: Vec::new(),
                })
                .await
        }
    };

    // Leg one: persistent writes. Ten runs settle and are acknowledged.
    let mut write_run_ids = Vec::with_capacity(WRITE_RUNS);
    for index in 0..WRITE_RUNS {
        let accepted = start_run(&facade, &format!("facade-write-{index}"))
            .await
            .expect("write run should be accepted");
        wait_for_run_state(
            &facade,
            &accepted.run_id,
            RunLifecycleState::CompletedPendingAck,
        )
        .await;
        facade
            .acknowledge(&accepted.run_id)
            .await
            .expect("write run should acknowledge");
        wait_for_run_state(&facade, &accepted.run_id, RunLifecycleState::Completed).await;
        write_run_ids.push(accepted.run_id);
    }
    assert_eq!(write_run_ids.len(), WRITE_RUNS);

    let mut stalled_run_ids = Vec::with_capacity(STALLED_RUNS);

    // Leg three: fill the voice queue until its capacity bound rejects.
    let voice_limits = VoiceLimits {
        frame_bytes: 64 * 1024,
        buffered_bytes: 256 * 1024,
        ..VoiceLimits::default()
    };
    let mut voice = VoiceSession::new(voice_limits).expect("voice session should build");
    let received_at = Instant::now();
    let voice_budget = TaskBudget::new(
        facade.current_snapshot().config.runtime.resources.clone(),
        received_at,
    )
    .expect("voice budget should build");
    voice
        .begin_turn(1, voice_budget)
        .expect("voice turn should begin");
    let mut pcm_full_rejected = 0usize;
    // Voice turns expect frame sequences to start at 0 (voice.rs begin_turn
    // initializes next_frame to 0); 4 x 64 KiB frames saturate buffered_bytes.
    for sequence in 0..4096u64 {
        let captured_at = Instant::now();
        let frame = VoiceFrame {
            turn_id: 1,
            sequence,
            captured_at,
            expires_at: captured_at
                .checked_add(Duration::from_secs(5))
                .expect("voice frame expiry should build"),
            duration: Duration::from_millis(20),
            bytes: vec![0u8; 64 * 1024],
        };
        if let Err(error) = voice.push_frame(frame) {
            assert!(
                matches!(error, VoiceError::Capacity),
                "voice queue rejected a frame for an unexpected reason: {error:?}"
            );
            pcm_full_rejected += 1;
            break;
        }
    }
    assert_eq!(
        pcm_full_rejected, 1,
        "the voice queue must saturate on its capacity bound"
    );

    // All four legs are active. Emergency stop must not queue behind any of
    // them. The starvation measurement is the portable port of the kernel
    // stress: a round fails when the stop misses its bounded window, enters
    // while the ordinary lane is not fully saturated, or completes only after
    // ordinary holders lost capacity.
    let safety_active = Arc::new(AtomicUsize::new(0));
    let safety_peak = Arc::new(AtomicUsize::new(0));
    let mut safety_starvation = 0usize;
    let mut estop_latencies = Vec::with_capacity(ESTOP_ITERATIONS);
    let mut missing_prepared_diagnostics = 0;

    for iteration in 0..ESTOP_ITERATIONS {
        // Each saturation round uses its own original held-request deadlines.
        hold_sender.send_replace(true);
        stalled_run_ids.clear();
        for index in 0..STALLED_RUNS {
            let accepted = start_run(&facade, &format!("facade-hold-{iteration}-{index}"))
                .await
                .expect("held run should be accepted");
            stalled_run_ids.push(accepted.run_id);
        }
        tokio::time::timeout(SATURATION_DEADLINE, async {
            while entered
                .load(Ordering::Acquire)
                .saturating_sub(finished.load(Ordering::Acquire))
                < STALLED_RUNS
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("held runs never entered the parked model call");

        let mut ordinary = Vec::with_capacity(NORMAL_WIDTH);
        let mut ordinary_progress = Vec::with_capacity(NORMAL_WIDTH);
        for worker in 0..NORMAL_WIDTH {
            normal_entered_by_worker[worker].store(false, Ordering::Release);
            let facade = Arc::clone(&facade);
            let run_id = format!("facade-normal-{iteration}-{worker}");
            let action_id = format!("facade-normal-action-{iteration}-{worker}");
            let progress = Arc::new(ToolRequestProgress::default());
            ordinary_progress.push(Arc::clone(&progress));
            ordinary.push(tokio::spawn(async move {
                run_tool_request(
                    &facade,
                    run_id,
                    "ordinary load holding the normal lane",
                    ToolCall {
                        id: action_id,
                        function: FunctionCall {
                            name: FACADE_NORMAL_TOOL.into(),
                            arguments: json!({}).to_string(),
                        },
                    },
                    Some(progress.as_ref()),
                )
                .await
            }));
        }
        let saturation_started = Instant::now();
        let saturation = tokio::time::timeout(SATURATION_DEADLINE, async {
            while normal_active.load(Ordering::Acquire) < NORMAL_WIDTH {
                // A single waiter uses notify_one's stored permit; the counter remains authoritative.
                normal_entered.notified().await;
            }
        })
        .await;
        let saturation_elapsed_ms = saturation_started.elapsed().as_millis();
        let saturation_sample = if iteration == 0
            || saturation.is_err()
            || matches!(
                std::env::var("FSQ_FACADE_ESTOP_METRICS").as_deref(),
                Ok("1")
            ) {
            // Freeze original live state before any durable diagnostic read can await.
            let boundary_started = Instant::now();
            let boundary_observed_at_utc = chrono::Utc::now();
            let boundary_normal_active = normal_active.load(Ordering::Acquire);
            let boundary_resources = facade.resource_snapshot();
            let boundary_runs: Vec<_> = ordinary
                .iter()
                .zip(&ordinary_progress)
                .enumerate()
                .map(|(worker, (task, progress))| {
                    let accepted = progress.accepted.get();
                    let graph_writes = match accepted {
                        Some((run_id, _)) => match facade.try_run_graph_writes(run_id) {
                            Ok(Some(page)) => json!({"status":"available", "page":page}),
                            Ok(None) => {
                                json!({"status":"unavailable", "reason":"busy_or_no_live_control"})
                            }
                            Err(error) => json!({"status":"error", "error":error.to_string()}),
                        },
                        None => json!({"status":"unavailable", "reason":"admission_not_observed"}),
                    };
                    json!({
                        "request_id":format!("facade-normal-{iteration}-{worker}"),
                        "action_id":format!("facade-normal-action-{iteration}-{worker}"),
                        "request_task_id":task.id().to_string(),
                        "request_task_finished":task.is_finished(),
                        "request_started":progress.started.load(Ordering::Acquire),
                        "run_id":accepted.map(|(run_id, _)| run_id),
                        "trace_id":accepted.map(|(_, trace_id)| trace_id),
                        "tool_entered":normal_entered_by_worker[worker].load(Ordering::Acquire),
                        "graph_writes":graph_writes,
                        "observed_at_utc":chrono::Utc::now(),
                    })
                })
                .collect();
            let boundary = json!({
                "iteration":iteration, "observed_at_utc":boundary_observed_at_utc,
                "saturation_elapsed_ms":saturation_elapsed_ms, "saturated":saturation.is_ok(),
                "normal_active":boundary_normal_active, "resources":boundary_resources,
                "runs":boundary_runs, "capture_elapsed_us":boundary_started.elapsed().as_micros(),
            });
            println!("facade_saturation_boundary={boundary}");
            if let Err(error) = std::io::Write::flush(&mut std::io::stdout()) {
                eprintln!("saturation boundary flush failed: {error}");
            }
            let samples = tokio::time::timeout(SETTLE_DEADLINE, async {
                let mut diagnostics = Vec::new();
                for snapshot in facade.try_list_run_snapshots().await? {
                    if snapshot
                        .request_id
                        .starts_with(&format!("facade-normal-{iteration}-"))
                    {
                        diagnostics.push(facade.run_diagnostics(&snapshot.run_id, None).await?);
                    }
                }
                Ok::<_, claw_runtime::RuntimeFacadeError>(diagnostics)
            })
            .await;
            if saturation.is_ok() {
                let valid =
                    match &samples {
                        Ok(Ok(diagnostics)) => {
                            diagnostics.len() == NORMAL_WIDTH
                                && diagnostics.iter().all(|diagnostic| {
                                    !diagnostic.graph_writes.truncated
                                        && diagnostic.graph_writes.writes.iter().any(|write| {
                                            write.finished
                                                && write.sequence.is_some()
                                                && diagnostic.actions.iter().any(|action| {
                                                    action.run_id == write.run_id
                                                        && Some(&action.action_id)
                                                            == write.action_id.as_ref()
                                                })
                                                && [
                                                    GraphWriteStage::LedgerReservation,
                                                    GraphWriteStage::SqliteCommit,
                                                    GraphWriteStage::WalSettlement,
                                                ]
                                                .iter()
                                                .all(|stage| {
                                                    write
                                                        .stages
                                                        .iter()
                                                        .any(|phase| phase.stage == *stage)
                                                })
                                        })
                                })
                        }
                        _ => false,
                    };
                missing_prepared_diagnostics += usize::from(!valid);
            }
            Some(json!({
                "iteration":iteration, "observed_at_utc":chrono::Utc::now(),
                "saturation_elapsed_ms":saturation_elapsed_ms, "saturated":saturation.is_ok(),
                "normal_active":normal_active.load(Ordering::Acquire),
                "resources":facade.resource_snapshot(),
                "boundary":boundary,
                "diagnostics":samples.as_ref().map(|result| result.as_ref().map_err(|error|error.to_string())).map_err(|error|error.to_string())
            }))
        } else {
            None
        };
        if let Some(sample) = &saturation_sample {
            println!("facade_saturation_stage={sample}");
        }
        if saturation.is_err() {
            eprintln!(
                "ordinary saturation failed: iteration={iteration} active={} peak={}",
                normal_active.load(Ordering::Acquire),
                normal_peak.load(Ordering::Acquire),
            );
            let diagnostic_result = (|| {
                let failure = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../.tmp")
                    .join(format!(
                        "{}.json",
                        root.file_name()
                            .ok_or("failure fixture has no name")?
                            .to_string_lossy()
                    ));
                std::fs::write(&failure, serde_json::to_vec_pretty(&saturation_sample)?)?;
                eprintln!("preserved saturation diagnostics: {}", failure.display());
                Ok::<(), Box<dyn std::error::Error>>(())
            })();
            if let Err(error) = diagnostic_result {
                eprintln!("saturation diagnostics failed: {error}");
            }
            settle_failed_round(&facade, ordinary, &normal_release, &hold_sender, &mut robot).await;
            eprintln!("preserved failed estop fixture: {}", root.display());
            panic!("ordinary lane did not reach its bounded peak");
        }

        if iteration == 0 {
            // The shared admission budget is now fully consumed by the two
            // held model runs and the four blocked dispatches, with zero
            // waiting room. Prove that at this exact moment a further facade
            // start is rejected before dispatching the stop.
            let overflow = start_run(&facade, "facade-estop-overflow")
                .await
                .expect_err("a further run must be rejected while the shared budget is full");
            match overflow {
                claw_runtime::RuntimeFacadeError::Claw(ClawError::Busy {
                    scope,
                    limit,
                    active,
                }) if scope == "runtime_tasks"
                    && limit == STALLED_RUNS + NORMAL_WIDTH
                    && active == STALLED_RUNS + NORMAL_WIDTH => {}
                other => panic!("a further run must be rejected as Busy, got: {other:?}"),
            }
        }

        let started_at = Instant::now();
        let estop_facade = Arc::clone(&facade);
        let safety_active_for_task = Arc::clone(&safety_active);
        let safety_peak_for_task = Arc::clone(&safety_peak);
        let mut estop_task = tokio::spawn(async move {
            let active = safety_active_for_task.fetch_add(1, Ordering::AcqRel) + 1;
            let _active = ActiveToolCallGuard(&safety_active_for_task);
            let mut observed = safety_peak_for_task.load(Ordering::Acquire);
            while active > observed {
                match safety_peak_for_task.compare_exchange_weak(
                    observed,
                    active,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(current) => observed = current,
                }
            }
            run_tool_request(
                &estop_facade,
                format!("facade-estop-{iteration}"),
                "emergency stop under full load",
                ToolCall {
                    id: format!("facade-estop-action-{iteration}"),
                    function: FunctionCall {
                        name: FACADE_ESTOP_TOOL.into(),
                        arguments: json!({"action": "stop"}).to_string(),
                    },
                },
                None,
            )
            .await
        });
        let stop_completion = tokio::time::timeout(ESTOP_DEADLINE, &mut estop_task).await;
        if stop_completion.is_err() {
            estop_task.abort();
            eprintln!("failed stop task joined: {:?}", estop_task.await);
        }
        let (stop_run_id, outcome) = match stop_completion {
            Ok(Ok(Ok(completed))) => completed,
            failed => {
                settle_failed_round(&facade, ordinary, &normal_release, &hold_sender, &mut robot)
                    .await;
                eprintln!(
                    "failed fixture tools: normal_active={} safety_active={}",
                    normal_active.load(Ordering::Acquire),
                    safety_active.load(Ordering::Acquire),
                );
                eprintln!("preserved failed estop fixture: {}", root.display());
                panic!("emergency stop did not settle inside its bounded window: {failed:?}");
            }
        };
        estop_latencies.push(started_at.elapsed().as_secs_f64() * 1_000.0);
        match outcome {
            GraphOutcome::Completed(result) => {
                assert_eq!(result.state, ExecutionState::Succeeded);
            }
            other => panic!("emergency stop did not complete: {other:?}"),
        }
        if normal_active.load(Ordering::Acquire) < NORMAL_WIDTH {
            safety_starvation += 1;
        }
        if entry_unsaturated.swap(false, Ordering::AcqRel) {
            safety_starvation += 1;
        }

        assert_eq!(
            entered
                .load(Ordering::SeqCst)
                .saturating_sub(finished.load(Ordering::SeqCst)),
            STALLED_RUNS,
            "both model calls must remain parked through the stop"
        );
        // Cancel the parked model calls while ordinary work still holds its permits.
        for run_id in &stalled_run_ids {
            facade
                .cancel(run_id, "facade estop test settlement")
                .await
                .expect("held run should cancel under load");
            wait_for_run_state(&facade, run_id, RunLifecycleState::Cancelled).await;
        }
        // Cancellation preserves real provider work until the peer releases it.
        hold_sender.send_replace(false);
        tokio::time::timeout(SETTLE_DEADLINE, async {
            while entered.load(Ordering::SeqCst) != finished.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("released cancelled model calls must settle before the next round");

        // Release one explicit token per blocked worker, then every ordinary
        // dispatch must settle as a succeeded run.
        normal_release.add_permits(NORMAL_WIDTH);
        for task in ordinary {
            let (run_id, outcome) = task
                .await
                .expect("ordinary load task")
                .expect("ordinary owned request");
            match outcome {
                GraphOutcome::Completed(result) => {
                    assert_eq!(result.state, ExecutionState::Succeeded);
                }
                other => panic!("ordinary load did not settle: {other:?}"),
            }
            facade
                .acknowledge(&run_id)
                .await
                .expect("ordinary result must acknowledge");
        }
        for run_id in &stalled_run_ids {
            let snapshot = facade.get_run_snapshot(run_id).await.unwrap();
            assert_eq!(
                snapshot.state,
                RunLifecycleState::Cancelled,
                "late model completion must not revive a cancelled run"
            );
        }
        facade
            .acknowledge(&stop_run_id)
            .await
            .expect("stop result must acknowledge after ordinary settlement");
    }

    assert_eq!(safety_starvation, 0);
    assert_eq!(normal_peak.load(Ordering::Acquire), NORMAL_WIDTH);
    assert_eq!(safety_peak.load(Ordering::Acquire), 1);

    hold_sender.send_replace(false);
    let interrupted = voice.interrupt(1).expect("voice turn should interrupt");
    assert!(interrupted.run_id.is_none());
    assert!(!interrupted.playback_stop_required);
    let permit_leaks = usize::from(
        normal_active.load(Ordering::Acquire) != 0 || safety_active.load(Ordering::Acquire) != 0,
    );
    assert_eq!(permit_leaks, 0);

    if matches!(
        std::env::var("FSQ_FACADE_ESTOP_METRICS").as_deref(),
        Ok("1")
    ) {
        let mut sorted_latencies = estop_latencies.clone();
        sorted_latencies.sort_by(f64::total_cmp);
        println!(
            "facade_estop_metrics iterations={} normal_width={} writes_acked={} stalled_runs={} pcm_full_rejected={} safety_starvation={} normal_peak={} safety_peak={} estop_latency_samples={} estop_latency_p50_ms={:.3} estop_latency_p95_ms={:.3} estop_latency_p99_ms={:.3} permit_leaks={}",
            ESTOP_ITERATIONS,
            NORMAL_WIDTH,
            write_run_ids.len(),
            stalled_run_ids.len(),
            pcm_full_rejected,
            safety_starvation,
            normal_peak.load(Ordering::Acquire),
            safety_peak.load(Ordering::Acquire),
            sorted_latencies.len(),
            percentile(&sorted_latencies, 0.50),
            percentile(&sorted_latencies, 0.95),
            percentile(&sorted_latencies, 0.99),
            permit_leaks,
        );
    }

    facade.shutdown().await.expect("runtime should stop");
    assert_eq!(
        tokio::time::timeout(SETTLE_DEADLINE, &mut robot.task)
            .await
            .unwrap()
            .unwrap(),
        ESTOP_ITERATIONS
    );
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(
        missing_prepared_diagnostics, 0,
        "the original prepared writes must reach the facade diagnostics"
    );
}
