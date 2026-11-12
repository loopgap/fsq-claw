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
//! test internalizes it as a deterministic in-process gate with no docker,
//! network, or hardware.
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
//!    `RuntimeFacade::dispatch_tool`. The stop must complete inside a one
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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::budget::TaskBudget;
use claw_api::{
    Action, ActionKind, ChatRequest, ClawError, CommandRequest, ExecutionState, Provider, Response,
    RunLifecycleState, StreamChunk, Tool, ToolCompletionEvidence, ToolLimits,
    ToolLocalWorkLifetime, ToolRecoveryCapabilities, ToolSemantics,
};
use claw_config::Config;
use claw_runtime::voice::{VoiceError, VoiceFrame, VoiceLimits, VoiceSession};
use claw_runtime::{
    GraphOutcome, RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices,
};
use serde_json::json;
use tokio::sync::{Semaphore, watch};

const THREAD_ID: &str = "facade-estop-load";
const FACADE_NORMAL_TOOL: &str = "facade_normal_load";
const FACADE_ESTOP_TOOL: &str = "facade_emergency_stop";
const WRITE_RUNS: usize = 10;
const STALLED_RUNS: usize = 2;
const ESTOP_ITERATIONS: usize = 8;
/// Matches the four permits of the kernel stress ordinary tool.
const NORMAL_WIDTH: usize = 4;
/// Same bounded window the kernel stress grants a safety action.
const ESTOP_DEADLINE: Duration = Duration::from_secs(1);
const SATURATION_DEADLINE: Duration = Duration::from_secs(1);
const SETTLE_DEADLINE: Duration = Duration::from_secs(5);

/// Fake provider: every model call registers and then parks on a watch
/// channel until the test flips it, mirroring the held-stream leg of the
/// container experiment.
struct HeldModelProvider {
    held: Arc<watch::Sender<bool>>,
    entered: Arc<AtomicUsize>,
    finished: Arc<AtomicUsize>,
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
        self.entered.fetch_add(1, Ordering::SeqCst);
        while *held.borrow_and_update() {
            if held.changed().await.is_err() {
                break;
            }
        }
        self.finished.fetch_add(1, Ordering::SeqCst);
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
    release: Arc<Semaphore>,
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
        self.record_peak(active);
        let result = self
            .release
            .acquire()
            .await
            .map(|permit| {
                // Each permit is a one-shot release token; forgetting it keeps
                // the harness in control of exactly one permit per blocked
                // worker, the way the kernel stress releases ordinary work.
                permit.forget();
                "ordinary-load-applied".to_string()
            })
            .map_err(|_| ClawError::ResourceLimit("ordinary release closed".into()));
        self.active.fetch_sub(1, Ordering::AcqRel);
        result
    }
}

/// Test-only emergency stop. Its semantics mirror the `emergency_stop` action
/// of `robot_control` (crates/claw-tools/src/robot.rs), so the kernel routes
/// it through the reserved safety lane instead of the ordinary queue, and its
/// recovery capabilities mirror the same declaration: a successful return is
/// the completion evidence. Without a known completion the graph classifies a
/// successful effectful action as `Failed` even after the tool returned `Ok`.
struct FacadeEmergencyStopTool {
    normal_active: Arc<AtomicUsize>,
    entry_unsaturated: Arc<AtomicBool>,
}

#[async_trait]
impl Tool for FacadeEmergencyStopTool {
    fn name(&self) -> &str {
        FACADE_ESTOP_TOOL
    }

    fn description(&self) -> &str {
        "test-only emergency stop used to prove the safety lane at facade level"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: true,
            destructive: false,
            external_side_effect: true,
            safety_action: true,
        }
    }

    fn recovery_capabilities_for(
        &self,
        _arguments: &serde_json::Value,
    ) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        // Record whether the stop entered while every ordinary holder was
        // still parked. A drop here means the stop reached execution only
        // after ordinary work lost capacity, which the starvation counter
        // treats as a failed round.
        if self.normal_active.load(Ordering::Acquire) != NORMAL_WIDTH {
            self.entry_unsaturated.store(true, Ordering::Release);
        }
        Ok("emergency-stop-applied".to_string())
    }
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
    let normal_release = Arc::new(Semaphore::new(0));
    let entry_unsaturated = Arc::new(AtomicBool::new(false));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(FacadeNormalLoadTool {
            active: Arc::clone(&normal_active),
            peak: Arc::clone(&normal_peak),
            release: Arc::clone(&normal_release),
        }),
        Arc::new(FacadeEmergencyStopTool {
            normal_active: Arc::clone(&normal_active),
            entry_unsaturated: Arc::clone(&entry_unsaturated),
        }),
    ];

    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
            .await
            .expect("shared runtime should start"),
    );
    services
        .session_manager()
        .ensure_session(THREAD_ID, "Facade emergency stop under load")
        .await
        .expect("session should exist");
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(RuntimeController::new(
        root.join("config.toml"),
        config,
        provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
    ));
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

    // Leg two: held model calls park forever and keep their admission slots.
    hold_sender.send_replace(true);
    let mut stalled_run_ids = Vec::with_capacity(STALLED_RUNS);
    for index in 0..STALLED_RUNS {
        let accepted = start_run(&facade, &format!("facade-hold-{index}"))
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

    for iteration in 0..ESTOP_ITERATIONS {
        let mut ordinary = Vec::with_capacity(NORMAL_WIDTH);
        for worker in 0..NORMAL_WIDTH {
            let facade = Arc::clone(&facade);
            let run_id = format!("facade-normal-{iteration}-{worker}");
            let action_id = format!("facade-normal-action-{iteration}-{worker}");
            ordinary.push(tokio::spawn(async move {
                facade
                    .dispatch_tool(
                        run_id,
                        THREAD_ID.to_string(),
                        "ordinary load holding the normal lane".to_string(),
                        Action::new(
                            action_id,
                            ActionKind::Custom(FACADE_NORMAL_TOOL.to_string()),
                            FACADE_NORMAL_TOOL,
                            json!({}),
                        ),
                    )
                    .await
            }));
        }
        tokio::time::timeout(SATURATION_DEADLINE, async {
            while normal_active.load(Ordering::Acquire) < NORMAL_WIDTH {
                // The counter is the synchronization source; yielding avoids
                // losing a notify between the check and waiter registration.
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("ordinary lane did not reach its bounded peak");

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
        let estop_task = tokio::spawn(async move {
            let active = safety_active_for_task.fetch_add(1, Ordering::AcqRel) + 1;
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
            let outcome = estop_facade
                .dispatch_tool(
                    format!("facade-estop-{iteration}"),
                    THREAD_ID.to_string(),
                    "emergency stop under full load".to_string(),
                    Action::new(
                        format!("facade-estop-action-{iteration}"),
                        ActionKind::Custom(FACADE_ESTOP_TOOL.to_string()),
                        FACADE_ESTOP_TOOL,
                        json!({"action": "emergency_stop"}),
                    ),
                )
                .await;
            safety_active_for_task.fetch_sub(1, Ordering::AcqRel);
            outcome
        });
        let outcome = tokio::time::timeout(ESTOP_DEADLINE, estop_task)
            .await
            .expect("emergency stop was queued behind ordinary load")
            .expect("emergency stop task panicked");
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

        // Release one explicit token per blocked worker, then every ordinary
        // dispatch must settle as a succeeded run.
        normal_release.add_permits(NORMAL_WIDTH);
        for task in ordinary {
            let outcome = task.await.expect("ordinary load task");
            match outcome {
                GraphOutcome::Completed(result) => {
                    assert_eq!(result.state, ExecutionState::Succeeded);
                }
                other => panic!("ordinary load did not settle: {other:?}"),
            }
        }
    }

    assert_eq!(safety_starvation, 0);
    assert_eq!(normal_peak.load(Ordering::Acquire), NORMAL_WIDTH);
    assert_eq!(safety_peak.load(Ordering::Acquire), 1);

    // Settlement: the held runs cancel while the model call is still parked.
    for run_id in &stalled_run_ids {
        facade
            .cancel(run_id, "facade estop test settlement")
            .await
            .expect("held run should cancel under load");
        wait_for_run_state(&facade, run_id, RunLifecycleState::Cancelled).await;
    }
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

    services.shutdown().await.expect("runtime should stop");
    std::fs::remove_dir_all(&root).ok();
}
