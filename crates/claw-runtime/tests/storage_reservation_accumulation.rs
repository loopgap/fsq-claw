//! Storage settlement regressions through the shared facade and real SQLite.
//!
//! The historical sequential leak retained about 3.97 MiB per acknowledged
//! request. The original 100-request regression retains its tail-removal,
//! measured-growth and zero-rejection assertions and stops at the first error.
//!
//! The concurrent regression uses eight distinct durable threads and a provider
//! barrier. It checks original owners, nonempty results, pending-ACK protection,
//! settlement and replay without another provider call. Both startup admission
//! settings explicitly allow eight; production storage limits remain unchanged.
//!
//! Providers are controlled fixtures; databases are temporary. Polling deadlines
//! bound failures, while actual provider entry and durable ledger state establish
//! concurrency and settlement. These tests do not exercise devices or networks.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, ContentPart, ImageDetail, Provider, Response, Role,
    RunLifecycleState, RunSnapshot, StreamChunk,
};
use claw_config::Config;
use claw_runtime::{
    RuntimeController, RuntimeFacade, RuntimeFacadeError, RuntimeProfile, RuntimeServices,
};
use serde_json::{Map, Value, json};

/// Sequential standard requests to submit. The run stops at the first
/// rejected request (task book 3.1) and never exceeds this bound.
const REQUEST_LIMIT: usize = 100;
const CONCURRENT_REQUESTS: usize = 8;
/// Request indices whose post-acknowledgment sample is written to the
/// evidence file, plus the last completed request afterwards.
const SAMPLE_POINTS: [usize; 7] = [1, 16, 30, 33, 34, 50, 100];
/// Bounded backstop for one run's state transition, same bound as the estop
/// fixture; correctness never depends on its duration.
const SETTLE_DEADLINE: Duration = Duration::from_secs(5);
const THREAD_ID: &str = "storage-reservation-accumulation";
/// Evidence file under the repository root (AGENTS.md: temporary outputs
/// live under `.tmp/`). Overwritten at every run start, appended per sample.
const EVIDENCE_RELATIVE: &str = ".tmp/storage-fix/repro-ledger.jsonl";
/// Slack assertion A2 grants on top of measured real growth.
const A2_SLACK_BYTES: i128 = 262_144;
/// Valid controlled PNG, not the missing original board camera fixture.
const CAMERA_PNG: &[u8] = include_bytes!("../../../tests/fixtures/embodied/camera-320-gray.png");

struct ImageRequestSample {
    latest_images: Vec<ContentPart>,
    history_image_count: usize,
    encoded_bytes: usize,
    visible_tools: usize,
}

/// Deterministic text/vision fixture: no network, no real weights.
#[derive(Default)]
struct ScriptedProvider {
    gate: Option<(Arc<tokio::sync::Semaphore>, Arc<tokio::sync::Semaphore>)>,
    calls: AtomicUsize,
    max_tokens_samples: std::sync::Mutex<Vec<Option<u32>>>,
    image_samples: std::sync::Mutex<Vec<ImageRequestSample>>,
    timing_origin: Option<std::time::Instant>,
    return_times: std::sync::Mutex<Vec<(String, u128, bool)>>,
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &'static str {
        "storage-repro-scripted"
    }

    fn capabilities(&self) -> claw_api::ProviderCapabilities {
        claw_api::ProviderCapabilities::openai_chat_completions()
    }

    fn supports_bounded_io(&self) -> bool {
        true
    }

    fn supports_request_cancellation(&self) -> bool {
        true
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.max_tokens_samples
            .lock()
            .unwrap()
            .push(request.max_tokens);
        let is_image = |part: &&ContentPart| {
            matches!(
                part,
                ContentPart::ImageBase64 { .. }
                    | ContentPart::ImageRef { .. }
                    | ContentPart::ImageUrl { .. }
            )
        };
        let image_count = request
            .messages
            .iter()
            .filter_map(|message| match &message.content {
                claw_api::MessageContent::User { parts, .. } => Some(parts),
                _ => None,
            })
            .flatten()
            .filter(is_image)
            .count();
        if image_count > 0 {
            assert!(request.input_parts.is_none(), "images need one projection");
            let latest_images: Vec<_> = claw_api::latest_user_message_index(&request.messages)
                .and_then(|index| match &request.messages[index].content {
                    claw_api::MessageContent::User { parts, .. } => Some(parts),
                    _ => None,
                })
                .into_iter()
                .flatten()
                .filter(is_image)
                .cloned()
                .collect();
            self.image_samples.lock().unwrap().push(ImageRequestSample {
                history_image_count: image_count - latest_images.len(),
                latest_images,
                encoded_bytes: serde_json::to_vec(request).unwrap().len(),
                visible_tools: request.tools.as_ref().map_or(0, |tools| tools.len()),
            });
        }
        if let Some((entered, release)) = &self.gate {
            entered.add_permits(1);
            release
                .acquire()
                .await
                .map_err(|error| ClawError::Provider(error.to_string()))?
                .forget();
        }
        Ok(Response {
            content: Some("storage-repro-acknowledged-answer".to_string()),
            tool_calls: None,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn chat_with_context(
        &self,
        request: &ChatRequest,
        context: &claw_api::ProviderRequestContext,
    ) -> Result<Response, ClawError> {
        let result = self.chat(request).await;
        if let Some(origin) = self.timing_origin {
            // Record the original chat return, before any runtime completion persistence.
            let mut returns = self.return_times.lock().unwrap();
            returns.push((
                context.trace_id.clone(),
                origin.elapsed().as_micros(),
                result.is_ok(),
            ));
        }
        result
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "storage repro drives the non-streaming chat path only".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["storage-repro-model".to_string()])
    }
}

/// The measured database files this test samples. The graph database is the
/// graph-checkpoints database the runtime assembles at
/// `services.rs:532-533` inside the data root (the resolved
/// `workspace.memory_dir`).
struct DatabaseFiles {
    memory_db: PathBuf,
    memory_wal: PathBuf,
    graph_db: PathBuf,
    graph_wal: PathBuf,
}

fn with_wal_suffix(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .expect("database path must have a file name")
        .to_os_string();
    name.push("-wal");
    path.with_file_name(name)
}

fn evidence_path() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest.join("..").join("..").join(EVIDENCE_RELATIVE)
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

/// Read the durable reservation ledger straight from disk. Every observation
/// is a fresh read: `StorageBudget` writes the ledger through on each
/// mutation (`storage_budget.rs:426-434`), so the file is the shared truth.
fn read_ledger(data_root: &Path) -> Value {
    let path = data_root.join(".claw-storage-ledger.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "storage ledger {} must be readable: {error}",
            path.display()
        )
    });
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "storage ledger {} must be valid json: {error}",
            path.display()
        )
    })
}

/// One `request_tails` entry: (trace_id, remaining memory bytes, remaining
/// graph bytes, in-flight allocation count).
fn request_tails(ledger: &Value) -> Vec<(String, u64, u64, usize)> {
    let Some(entries) = ledger.get("request_tails").and_then(Value::as_object) else {
        return Vec::new();
    };
    entries
        .iter()
        .map(|(trace, record)| {
            let remaining = record.get("remaining");
            (
                trace.clone(),
                remaining
                    .and_then(|tail| tail.get("memory_bytes"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                remaining
                    .and_then(|tail| tail.get("graph_bytes"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                record
                    .get("in_flight")
                    .and_then(Value::as_object)
                    .map(|allocations| allocations.len())
                    .unwrap_or(0),
            )
        })
        .collect()
}

fn u64_map(entries: &[(String, u64)]) -> Value {
    let mut map = Map::new();
    for (key, bytes) in entries {
        map.insert(key.clone(), json!(bytes));
    }
    Value::Object(map)
}

/// Diagnostic print (not an assertion): per sample point, the sum and the
/// per-database breakdown of the ledger's pending main-growth commitments.
fn print_sample(sample: &Value) {
    let index = sample
        .get("request_index")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pending_total = sample
        .get("pending_main_growth_total")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let breakdown = sample
        .get("pending_main_growth")
        .map(Value::to_string)
        .unwrap_or_default();
    println!(
        "storage_repro sample request={index} pending_main_growth_total={pending_total} breakdown={breakdown}"
    );
}

fn append_evidence(path: &Path, line: &Value) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("evidence jsonl must stay writable");
    writeln!(file, "{line}").expect("evidence jsonl line must be writable");
}

fn record_rejection(
    evidence: &Path,
    rejections: &mut Vec<Value>,
    index: usize,
    stage: &str,
    classification: &str,
    error: &str,
) {
    let record = json!({
        "kind": "rejection",
        "request_index": index,
        "stage": stage,
        "classification": classification,
        "error": error,
    });
    append_evidence(evidence, &record);
    rejections.push(record);
}

/// Name the budget dimension a limiter rejection actually reported; the
/// verbatim error travels alongside, so nothing is lost by the grouping.
fn classify_rejection(error: &RuntimeFacadeError) -> String {
    const DIMENSIONS: [&str; 8] = [
        "memory_database",
        "graph_database",
        "memory_wal",
        "graph_wal",
        "request_tail_shared",
        "volume",
        "backup_temp",
        "logs",
    ];
    match error {
        RuntimeFacadeError::Claw(ClawError::ResourceLimit(message)) => {
            match DIMENSIONS
                .iter()
                .find(|dimension| message.contains(&format!("dimension={dimension}")))
            {
                Some(dimension) => format!("resource_limit:{dimension}"),
                None => "resource_limit:unclassified".to_string(),
            }
        }
        RuntimeFacadeError::Claw(ClawError::Busy { scope, .. }) => format!("busy:{scope}"),
        RuntimeFacadeError::Claw(error) => format!("claw_error:{error}"),
        RuntimeFacadeError::Busy { scope, .. } => format!("facade_busy:{scope}"),
        RuntimeFacadeError::NotAccepting(phase) => format!("not_accepting:{phase:?}"),
        RuntimeFacadeError::RunNotFound(_) => "run_not_found".to_string(),
        RuntimeFacadeError::Controller(error) => format!("controller_error:{error}"),
    }
}

/// Poll until the run reaches one of the target states, returning the
/// snapshot at that moment, or `None` when the bounded backstop expires.
async fn wait_for_state(
    facade: &RuntimeFacade,
    run_id: &str,
    targets: &[RunLifecycleState],
) -> Option<RunSnapshot> {
    let started = std::time::Instant::now();
    let mut polls = 0usize;
    let mut phase = "read";
    let mut phase_started = started.elapsed();
    let mut last_snapshot = None;
    let result = tokio::time::timeout(SETTLE_DEADLINE, async {
        loop {
            phase = "read";
            phase_started = started.elapsed();
            polls += 1;
            let snapshot = facade
                .get_run_snapshot(run_id)
                .await
                .expect("run snapshot should stay readable");
            if targets.contains(&snapshot.state) {
                return snapshot;
            }
            last_snapshot = Some((snapshot.state, snapshot.sequence, snapshot.updated_at));
            phase = "sleep";
            phase_started = started.elapsed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok();
    if result.is_none() {
        eprintln!(
            "storage_wait_timeout={}",
            json!({
                "run_id": run_id, "targets": targets, "polls": polls,
                "elapsed_ms": started.elapsed().as_millis(), "phase": phase,
                "phase_started_ms": phase_started.as_millis(),
                "last_snapshot": last_snapshot,
            })
        );
    }
    result
}

/// Gather one post-acknowledgment sample: the durable ledger state, the
/// live storage status and the measured database file lengths.
async fn collect_sample(
    services: &RuntimeServices,
    data_root: &Path,
    files: &DatabaseFiles,
    index: usize,
    trace_id: &str,
) -> Value {
    let status = services
        .storage_status()
        .await
        .expect("storage status must stay readable");
    let ledger = read_ledger(data_root);
    let tails = request_tails(&ledger);
    let pending = ledger
        .get("pending_main_growth")
        .and_then(Value::as_object)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|(key, value)| value.as_u64().map(|bytes| (key.clone(), bytes)))
                .collect::<Vec<(String, u64)>>()
        })
        .unwrap_or_default();
    let baseline = ledger
        .get("main_growth_baseline")
        .and_then(Value::as_object)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|(key, value)| value.as_u64().map(|bytes| (key.clone(), bytes)))
                .collect::<Vec<(String, u64)>>()
        })
        .unwrap_or_default();
    let pending_total: u64 = pending.iter().map(|(_, bytes)| bytes).sum();

    let mut tails_json = Map::new();
    for (trace, memory_bytes, graph_bytes, in_flight) in &tails {
        tails_json.insert(
            trace.clone(),
            json!({
                "remaining_memory_bytes": memory_bytes,
                "remaining_graph_bytes": graph_bytes,
                "in_flight": in_flight,
            }),
        );
    }

    json!({
        "kind": "sample",
        "request_index": index,
        "trace_id": trace_id,
        "request_tails": Value::Object(tails_json),
        "pending_main_growth": u64_map(&pending),
        "main_growth_baseline": u64_map(&baseline),
        "pending_main_growth_total": pending_total,
        "storage_status": {
            "reserved_bytes": status.reserved_bytes,
            "memory_database_bytes": status.memory_database_bytes,
            "memory_wal_bytes": status.memory_wal_bytes,
            "graph_database_bytes": status.graph_database_bytes,
            "graph_wal_bytes": status.graph_wal_bytes,
            "backup_temp_bytes": status.backup_temp_bytes,
            "logs_bytes": status.logs_bytes,
            "unknown_bytes": status.unknown_bytes,
            "reservations": status.reservations,
        },
        "files": {
            "memory_db": file_len(&files.memory_db),
            "memory_wal": file_len(&files.memory_wal),
            "graph_db": file_len(&files.graph_db),
            "graph_wal": file_len(&files.graph_wal),
        },
    })
}

async fn facade_fixture(
    context_window: u32,
    max_tokens: u32,
    provider: Arc<ScriptedProvider>,
) -> (tempfile::TempDir, Arc<RuntimeServices>, Arc<RuntimeFacade>) {
    let root = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.db");
    config.agent.stream = false;
    config.agent.max_concurrent_runs = CONCURRENT_REQUESTS;
    config.agent.context_window = context_window;
    config.agent.max_tokens = max_tokens;
    assert_eq!(config.runtime.resources.active_tasks, CONCURRENT_REQUESTS);
    assert_eq!(config.runtime.resources.waiting_tasks, 16);
    let (services, facade) = open_facade(config, provider).await;
    assert_eq!(
        facade.current_snapshot().agent_config.max_tokens,
        max_tokens
    );
    assert_eq!(
        facade.current_snapshot().agent_config.max_context_tokens,
        context_window as usize
    );
    (root, services, facade)
}

async fn open_facade(
    config: Config,
    provider: Arc<ScriptedProvider>,
) -> (Arc<RuntimeServices>, Arc<RuntimeFacade>) {
    let config_path = config.workspace.root.join("config.toml");
    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, Vec::new())
            .await
            .unwrap(),
    );
    let factory_provider: Arc<dyn Provider> = provider.clone();
    let controller = Arc::new(
        RuntimeController::new(
            config_path,
            config,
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

#[tokio::test]
async fn scripted_provider_records_original_chat_returns_by_trace() {
    let origin = std::time::Instant::now();
    let provider = ScriptedProvider {
        gate: Some((
            Arc::new(tokio::sync::Semaphore::new(0)),
            Arc::new(tokio::sync::Semaphore::new(2)),
        )),
        timing_origin: Some(origin),
        ..Default::default()
    };
    let request: ChatRequest = serde_json::from_value(json!({
        "model": "fixture", "messages": [],
    }))
    .unwrap();
    let mut context = claw_api::ProviderRequestContext {
        call_id: "timing-call".into(),
        trace_id: "first-trace".into(),
        deadline: origin + SETTLE_DEADLINE,
        deadline_utc: chrono::Utc::now(),
        max_request_bytes: 1024,
        max_response_bytes: 1024,
    };
    assert!(provider.return_times.lock().unwrap().is_empty());
    for trace in ["first-trace", "second-trace"] {
        context.trace_id = trace.into();
        let response = provider
            .chat_with_context(&request, &context)
            .await
            .unwrap();
        assert_eq!(
            response.content.as_deref(),
            Some("storage-repro-acknowledged-answer")
        );
    }
    let returns = provider.return_times.lock().unwrap();
    assert_eq!(returns.len(), 2);
    assert_eq!(provider.calls.load(Ordering::SeqCst), returns.len());
    assert_eq!(returns[0].0, "first-trace");
    assert_eq!(returns[1].0, "second-trace");
    assert!(returns.iter().all(|(_, _, ok)| *ok));
    assert!(returns[0].1 <= returns[1].1 && returns[1].1 <= origin.elapsed().as_micros());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eight_concurrent_requests_preserve_owners_and_retire_reservations_after_ack() {
    const COUNT: usize = CONCURRENT_REQUESTS;
    for (context_window, max_tokens) in [(16_384, 4_096), (8_192, 512)] {
        let entered = Arc::new(tokio::sync::Semaphore::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let provider = Arc::new(ScriptedProvider {
            gate: Some((Arc::clone(&entered), Arc::clone(&release))),
            calls: AtomicUsize::new(0),
            max_tokens_samples: std::sync::Mutex::default(),
            image_samples: std::sync::Mutex::default(),
            timing_origin: Some(std::time::Instant::now()),
            return_times: std::sync::Mutex::default(),
        });
        let timing_origin = provider.timing_origin.unwrap();
        let observe_returns = |trace_id: &str| {
            let returns = provider.return_times.lock().unwrap();
            json!({
                "observed_us": timing_origin.elapsed().as_micros(),
                "returned_count": returns.len(),
                "trace_returns": returns.iter().filter(|(trace, _, _)| trace == trace_id).collect::<Vec<_>>(),
            })
        };
        let (root, services, facade) =
            facade_fixture(context_window, max_tokens, provider.clone()).await;
        assert_eq!(facade.resource_snapshot().available_active, COUNT);
        let mut requests = Vec::new();
        for index in 0..COUNT {
            let thread_id = format!("storage-concurrent-{index}");
            services
                .session_manager()
                .ensure_session(&thread_id, "Concurrent storage regression")
                .await
                .unwrap();
            requests.push(CommandRequest {
                thread_id,
                request_id: format!("storage-concurrent-request-{index}"),
                user_message: "bounded concurrent storage request".into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
                skill_invocations: None,
            });
        }

        let starts =
            futures::future::join_all(requests.iter().map(|request| facade.start(request.clone())))
                .await;
        let accepted: Vec<_> = starts
            .iter()
            .filter_map(|result| result.as_ref().ok())
            .collect();
        let barrier =
            tokio::time::timeout(SETTLE_DEADLINE, entered.acquire_many(COUNT as u32)).await;
        let barrier_ledger = read_ledger(services.data_root());
        let active = facade.resource_snapshot().active;
        let diagnostics = tokio::time::timeout(
            SETTLE_DEADLINE,
            futures::future::join_all(
                accepted
                    .iter()
                    .map(|run| facade.run_diagnostics(&run.run_id, None)),
            ),
        )
        .await;
        let diagnostic_ledger = read_ledger(services.data_root());
        let calls_after_diagnostics = provider.calls.load(Ordering::SeqCst);
        println!(
            "storage_concurrent_stage={}",
            json!({"stage":"provider_barrier", "context_window":context_window, "max_tokens":max_tokens, "starts":starts.iter().map(|result|result.as_ref().map_err(|error|error.to_string())).collect::<Vec<_>>(), "active":active, "ledger":barrier_ledger})
        );
        // Release every real worker before assertions, including when admission failed.
        release.add_permits(COUNT);
        let pending_timing = std::sync::Mutex::new(Vec::new());
        let pending = futures::future::join_all(accepted.iter().map(async |run| {
            let wait_started_us = timing_origin.elapsed().as_micros();
            let snapshot = wait_for_state(
                &facade,
                &run.run_id,
                &[
                    RunLifecycleState::CompletedPendingAck,
                    RunLifecycleState::Failed,
                    RunLifecycleState::Cancelled,
                ],
            )
            .await;
            let returns = observe_returns(&run.trace_id);
            pending_timing.lock().unwrap().push(json!({
                "run_id": run.run_id, "trace_id": run.trace_id,
                "request_id": run.request_id, "wait_started_us": wait_started_us,
                "deadline_us": wait_started_us + SETTLE_DEADLINE.as_micros(),
                "timed_out": snapshot.is_none(), "provider": returns,
            }));
            snapshot
        }))
        .await;
        let pending_timing = pending_timing.into_inner().unwrap();
        let pending_ledger = read_ledger(services.data_root());
        println!(
            "storage_concurrent_stage={}",
            json!({"stage":"pending_ack", "context_window":context_window, "max_tokens":max_tokens, "snapshots":pending, "ledger":pending_ledger, "timing":pending_timing})
        );
        let mut acknowledgments =
            futures::future::join_all(accepted.iter().map(|run| facade.acknowledge(&run.run_id)))
                .await;
        let concurrent_ack_results = acknowledgments
            .iter()
            .map(|result| {
                result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            })
            .collect::<Vec<_>>();
        let concurrent_ack_ledger = read_ledger(services.data_root());
        let mut retry_protection = Vec::new();
        let mut retry_timing = Vec::new();
        // Only a refused single-slot ACK is retried; the original task is never dispatched again.
        for (index, (run, result)) in accepted.iter().zip(&mut acknowledgments).enumerate() {
            if matches!(&*result,
                Err(RuntimeFacadeError::Claw(ClawError::Busy { scope, limit: 1, active: 1 }))
                    if scope == "runtime_tasks")
            {
                retry_protection.push((index, facade.get_run_snapshot(&run.run_id).await));
                retry_timing.push(json!({
                    "index": index, "run_id": run.run_id, "trace_id": run.trace_id,
                    "request_id": run.request_id, "provider": observe_returns(&run.trace_id),
                }));
                *result = facade.acknowledge(&run.run_id).await;
            }
        }
        let settled_ledger = read_ledger(services.data_root());
        let replays = if starts.iter().all(Result::is_ok)
            && acknowledgments.iter().all(Result::is_ok)
        {
            futures::future::join_all(requests.iter().map(|request| facade.start(request.clone())))
                .await
        } else {
            Vec::new()
        };
        let shutdown = facade.shutdown().await;
        let storage = services.storage_status().await;
        let post_shutdown_ledger = read_ledger(services.data_root());
        println!(
            "storage_concurrent_stage={}",
            json!({"stage":"settled", "context_window":context_window, "max_tokens":max_tokens, "ledger":settled_ledger, "concurrent_ack_results":concurrent_ack_results, "concurrent_ack_ledger":concurrent_ack_ledger, "explicit_ack_retries":retry_protection.len(), "retry_timing":retry_timing, "ack_results":acknowledgments.iter().map(|result|result.as_ref().map_err(|error|error.to_string())).collect::<Vec<_>>(), "post_shutdown_ledger":post_shutdown_ledger, "shutdown_result":shutdown.as_ref().map_err(|error|error.to_string()), "provider_calls":provider.calls.load(Ordering::SeqCst), "request_max_tokens":*provider.max_tokens_samples.lock().unwrap(), "active":facade.resource_snapshot().active})
        );
        if pending.iter().any(Option::is_none)
            || acknowledgments.iter().any(Result::is_err)
            || !request_tails(&settled_ledger).is_empty()
            || shutdown.is_err()
            || !storage
                .as_ref()
                .is_ok_and(|status| status.reservations == 0)
        {
            let marker = evidence_path().with_file_name(format!(
                "concurrent-first-failure-{}.json",
                std::env::consts::OS
            ));
            std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
            {
                Ok(mut record) => {
                    let preserved_root = root.keep();
                    let failure = json!({
                        "root":preserved_root, "context_window":context_window, "max_tokens":max_tokens,
                        "runs":accepted, "pending":pending, "pending_ledger":pending_ledger,
                        "pending_timing":pending_timing, "retry_timing":retry_timing,
                        "retry_protection":retry_protection.iter().map(|(index, result)| (index, result.as_ref().map_err(|error| error.to_string()))).collect::<Vec<_>>(),
                        "concurrent_ack_results":concurrent_ack_results, "concurrent_ack_ledger":concurrent_ack_ledger,
                        "ack_results":acknowledgments.iter().map(|result|result.as_ref().map_err(|error|error.to_string())).collect::<Vec<_>>(),
                        "ledger":settled_ledger, "post_shutdown_ledger":post_shutdown_ledger,
                        "shutdown_result":shutdown.as_ref().map_err(|error|error.to_string())
                    });
                    serde_json::to_writer_pretty(&mut record, &failure).unwrap();
                    record.sync_all().unwrap();
                    eprintln!("preserved first concurrent failure: {}", marker.display());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    eprintln!(
                        "first concurrent failure already retained: {}",
                        marker.display()
                    );
                }
                Err(error) => panic!(
                    "cannot preserve concurrent failure {}: {error}",
                    marker.display()
                ),
            }
        }

        assert_eq!(accepted.len(), COUNT, "{starts:?}");
        assert!(matches!(barrier, Ok(Ok(_))), "{barrier:?}");
        assert_eq!(active, COUNT);
        assert_eq!(calls_after_diagnostics, COUNT);
        assert_eq!(
            diagnostic_ledger["request_tails"],
            barrier_ledger["request_tails"]
        );
        for (diagnostic, run) in diagnostics.unwrap().into_iter().zip(&accepted) {
            let diagnostic = diagnostic.unwrap();
            assert_eq!(diagnostic.run_id, run.run_id);
            assert_eq!(
                diagnostic.snapshot_fingerprint,
                requests[0].snapshot_fingerprint
            );
            let tail = diagnostic
                .storage_tail
                .expect("original tail must be visible");
            let original = &barrier_ledger["request_tails"][&run.trace_id];
            assert_eq!(
                serde_json::to_value(tail.remaining).unwrap(),
                original["remaining"]
            );
            assert_eq!(
                tail.in_flight.len(),
                original["in_flight"].as_object().unwrap().len()
            );
        }
        assert_eq!(request_tails(&barrier_ledger).len(), COUNT);
        for (index, protected) in retry_protection {
            let protected = protected.expect("refused ACK must retain the original result");
            let run = accepted[index];
            let original = pending[index]
                .as_ref()
                .expect("original completion must exist");
            assert_eq!(protected.run_id, run.run_id);
            assert_eq!(protected.trace_id, run.trace_id);
            assert_eq!(protected.thread_id, run.thread_id);
            assert_eq!(protected.request_id, run.request_id);
            assert_eq!(protected.snapshot_fingerprint, run.snapshot_fingerprint);
            assert_eq!(protected.state, RunLifecycleState::CompletedPendingAck);
            assert!(protected.ack_required && !protected.recovery_required);
            assert_eq!(protected.messages, original.messages);
            assert_eq!(
                concurrent_ack_ledger["request_tails"][&run.trace_id]["terminal"],
                "AckPending"
            );
        }
        assert!(
            acknowledgments.iter().all(Result::is_ok),
            "{acknowledgments:?}"
        );
        for run in &accepted {
            assert!(barrier_ledger["request_tails"].get(&run.trace_id).is_some());
            assert!(pending_ledger["request_tails"].get(&run.trace_id).is_some());
            assert!(settled_ledger["request_tails"].get(&run.trace_id).is_none());
        }
        for snapshot in pending {
            let snapshot = snapshot.expect("every accepted run must settle");
            assert_eq!(
                snapshot.state,
                RunLifecycleState::CompletedPendingAck,
                "{snapshot:?}"
            );
            assert_eq!(
                snapshot
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == Role::Assistant)
                    .expect("completion must contain real provider text")
                    .content
                    .text_projection(),
                "storage-repro-acknowledged-answer",
            );
        }
        assert_eq!(replays.len(), COUNT);
        for (replay, original) in replays.into_iter().zip(&accepted) {
            let replay = replay.unwrap();
            assert!(replay.replay);
            assert_eq!(replay.run_id, original.run_id);
            assert_eq!(replay.trace_id, original.trace_id);
        }
        assert!(shutdown.is_ok(), "{shutdown:?}");
        assert_eq!(provider.calls.load(Ordering::SeqCst), COUNT);
        assert_eq!(
            *provider.max_tokens_samples.lock().unwrap(),
            vec![Some(max_tokens); COUNT]
        );
        assert_eq!(facade.resource_snapshot().active, 0);
        assert_eq!(storage.unwrap().reservations, 0);
    }
}

#[tokio::test]
async fn context_refusal_is_durable_and_replay_does_not_retry_the_provider() {
    for (context_window, max_tokens) in [(16_384, 4_096), (8_192, 512)] {
        let provider = Arc::new(ScriptedProvider::default());
        let (_root, services, facade) =
            facade_fixture(context_window, max_tokens, provider.clone()).await;
        let config = services.config().clone();
        let thread_id = "context-refusal";
        services
            .session_manager()
            .ensure_session(thread_id, "Context refusal regression")
            .await
            .unwrap();
        let request = CommandRequest {
            thread_id: thread_id.into(),
            request_id: "oversized-context".into(),
            user_message: "private-context-content ".repeat(3_000),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: None,
        };
        let accepted = facade.start(request.clone()).await.unwrap();
        let failure = wait_for_state(
            &facade,
            &accepted.run_id,
            &[
                RunLifecycleState::Failed,
                RunLifecycleState::RecoveryRequired,
                RunLifecycleState::CompletedPendingAck,
            ],
        )
        .await;
        let calls_after_failure = provider.calls.load(Ordering::SeqCst);
        let replay = facade.start(request.clone()).await;
        let calls_after_replay = provider.calls.load(Ordering::SeqCst);
        let settled = tokio::time::timeout(SETTLE_DEADLINE, async {
            loop {
                if facade.resource_snapshot().active == 0
                    && services.storage_status().await.unwrap().reservations == 0
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        let durable_failure = services
            .session_manager()
            .get_request_by_run("runtime", &accepted.run_id)
            .await;
        let diagnostics = facade.run_diagnostics(&accepted.run_id, None).await;
        let diagnostics_again = facade.run_diagnostics(&accepted.run_id, None).await;
        let after_diagnosis = services
            .session_manager()
            .get_request_by_run("runtime", &accepted.run_id)
            .await;
        let mut valid = request.clone();
        valid.request_id = "after-context-refusal".into();
        valid.user_message = "new bounded request".into();
        let successor = facade.start(valid).await;
        let (completion, acknowledgment) = if let Ok(run) = &successor {
            let snapshot = wait_for_state(
                &facade,
                &run.run_id,
                &[
                    RunLifecycleState::CompletedPendingAck,
                    RunLifecycleState::Failed,
                    RunLifecycleState::RecoveryRequired,
                ],
            )
            .await;
            (snapshot, Some(facade.acknowledge(&run.run_id).await))
        } else {
            (None, None)
        };
        let successor_diagnostics = if let Ok(run) = &successor {
            Some(facade.run_diagnostics(&run.run_id, None).await)
        } else {
            None
        };
        let shutdown = facade.shutdown().await;
        let (reopened_services, reopened_facade) = open_facade(config, provider.clone()).await;
        let reopened_diagnostics = reopened_facade
            .run_diagnostics(&accepted.run_id, None)
            .await;
        let reopened_replay = reopened_facade.start(request).await;
        let reopened_shutdown = reopened_facade.shutdown().await;

        assert!(shutdown.is_ok(), "{shutdown:?}");
        assert!(reopened_shutdown.is_ok(), "{reopened_shutdown:?}");
        let failure = failure.expect("context refusal must settle");
        assert_eq!(failure.state, RunLifecycleState::Failed, "{failure:?}");
        let durable_failure = durable_failure
            .unwrap()
            .expect("the original failure must be persisted");
        assert_eq!(durable_failure.lifecycle_state, failure.state);
        assert_eq!(durable_failure.error, failure.error);
        assert_eq!(durable_failure.run_id, accepted.run_id);
        assert_eq!(durable_failure.trace_id, accepted.trace_id);
        let diagnostics = diagnostics.unwrap();
        let accounting = diagnostics
            .agent_context_budget
            .expect("context refusal must preserve its numeric budget diagnosis");
        accounting.validate().unwrap();
        assert_eq!(accounting.context_window, context_window as usize);
        assert_eq!(accounting.output_reserve, max_tokens as usize);
        assert_eq!(
            accounting.outcome,
            claw_api::budget::ContextBudgetOutcome::ProtectedContextExceedsWindow
        );
        assert_eq!(accounting.selected_messages, 0);
        assert!(accounting.request_upper_bound > context_window as usize);
        assert_eq!(accounting.protected_tokens, accounting.conversation_tokens);
        assert_eq!(
            durable_failure
                .budget
                .as_ref()
                .unwrap()
                .agent_context_budget,
            Some(accounting)
        );
        assert_eq!(
            diagnostics_again.unwrap().agent_context_budget,
            Some(accounting)
        );
        assert_eq!(
            after_diagnosis.unwrap().unwrap().budget,
            durable_failure.budget
        );
        assert!(
            !serde_json::to_string(&diagnostics)
                .unwrap()
                .contains("private-context-content")
        );
        assert_eq!(
            reopened_diagnostics.unwrap().agent_context_budget,
            Some(accounting)
        );
        let reopened_replay = reopened_replay.unwrap();
        assert!(reopened_replay.replay);
        assert_eq!(reopened_replay.run_id, accepted.run_id);
        assert_eq!(reopened_replay.trace_id, accepted.trace_id);
        let success_accounting = successor_diagnostics
            .unwrap()
            .unwrap()
            .agent_context_budget
            .unwrap();
        success_accounting.validate().unwrap();
        assert_eq!(
            success_accounting.outcome,
            claw_api::budget::ContextBudgetOutcome::Fits
        );
        assert!(success_accounting.request_upper_bound <= context_window as usize);
        println!(
            "context_refusal_stage={}",
            json!({
                "context_window":context_window,
                "max_tokens":max_tokens,
                "durable_state":durable_failure.lifecycle_state,
                "error":durable_failure.error,
                "provider_calls_after_failure":calls_after_failure,
                "provider_calls_after_replay":calls_after_replay,
            })
        );
        let error = failure
            .error
            .expect("the durable failure must explain its budget");
        assert!(error.message.contains(&format!("window={context_window}")));
        assert!(
            error
                .message
                .contains(&format!("output_reserve={max_tokens}"))
        );
        assert!(error.message.contains("tool_schema_tokens="));
        assert!(error.message.contains("conversation_tokens="));
        assert!(!error.message.contains("private-context-content"));
        assert!(!error.retryable);
        assert_eq!(calls_after_failure, 0);
        assert_eq!(calls_after_replay, 0);
        let replay = replay.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, accepted.run_id);
        assert_eq!(replay.trace_id, accepted.trace_id);
        assert!(settled.is_ok(), "{settled:?}");
        assert!(successor.is_ok(), "{successor:?}");
        let completion = completion.expect("a valid successor must complete");
        assert_eq!(completion.state, RunLifecycleState::CompletedPendingAck);
        assert!(completion.messages.iter().any(|message| {
            message.role == Role::Assistant
                && message.content.text_projection() == "storage-repro-acknowledged-answer"
        }));
        acknowledgment
            .expect("the successor must be acknowledged")
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(services.storage_status().await.unwrap().reservations, 0);
        assert_eq!(
            reopened_services
                .storage_status()
                .await
                .unwrap()
                .reservations,
            0
        );
    }
}

#[tokio::test]
async fn camera_input_budget_persistence_and_fault_recovery_use_the_original_request() {
    for (context_window, max_tokens, can_fit, fault) in [
        (16_384, 4_096, true, "missing"),
        (16_384, 4_096, true, "corrupt"),
        (8_192, 512, true, "missing"),
        (8_192, 512, true, "corrupt"),
        (8_192, 4_096, false, "context"),
    ] {
        let entered = Arc::new(tokio::sync::Semaphore::new(0));
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let provider = Arc::new(ScriptedProvider {
            gate: Some((entered.clone(), release.clone())),
            ..Default::default()
        });
        let (root, services, facade) =
            facade_fixture(context_window, max_tokens, provider.clone()).await;
        // This fixture sends an existing frame to a model and performs no tools.
        // Freeze that catalog instead of depending on platform-specific builtins.
        let profile = claw_runtime::AgentToolProfile {
            id: "camera-input-only".into(),
            enabled_tools: Some(Default::default()),
            ..claw_runtime::AgentToolProfile::all()
        };
        let proposal = facade
            .propose_agent_tool_profile("default-agent", profile.clone(), "camera-fixture")
            .await
            .unwrap();
        facade
            .review_governance_change(
                &proposal.proposal_id,
                claw_api::GovernanceDecision::Approve,
                "camera-fixture-reviewer",
            )
            .await
            .unwrap();
        facade
            .apply_approved_agent_tool_profile(
                &proposal.proposal_id,
                "default-agent",
                profile.clone(),
            )
            .await
            .unwrap();
        let config = services.config().clone();
        services
            .session_manager()
            .ensure_session("camera-persistence", "Controlled picture persistence")
            .await
            .unwrap();
        let request = CommandRequest {
            thread_id: "camera-persistence".into(),
            request_id: "controlled-camera-input".into(),
            user_message: "inspect this controlled frame".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: vec![ContentPart::ImageBase64 {
                media_type: "image/png".into(),
                data: claw_api::media::encode_image_base64(CAMERA_PNG),
                detail: Some(ImageDetail::Low),
            }],
            skill_invocations: None,
        };
        let accepted = facade.start(request.clone()).await.unwrap();
        let barrier = if can_fit {
            Some(tokio::time::timeout(SETTLE_DEADLINE, entered.acquire()).await)
        } else {
            None
        };
        let record = services
            .session_manager()
            .get_request_by_run("runtime", &accepted.run_id)
            .await;
        let checkpoint = services.checkpoint_manager().load(&accepted.trace_id).await;
        let active_replay = facade.start(request.clone()).await;
        release.add_permits(1);
        let snapshot = wait_for_state(
            &facade,
            &accepted.run_id,
            &[
                RunLifecycleState::CompletedPendingAck,
                RunLifecycleState::Failed,
                RunLifecycleState::RecoveryRequired,
            ],
        )
        .await;
        if barrier.as_ref().is_some_and(|result| result.is_err()) {
            let shutdown = facade.shutdown().await;
            let failure_root = root.keep();
            panic!(
                "controlled picture did not reach provider: window={context_window} output={max_tokens} snapshot={snapshot:?} shutdown={shutdown:?} root={}",
                failure_root.display()
            );
        }
        let record = record.unwrap().unwrap();
        assert_eq!(record.tool_profile, profile);
        let [
            ContentPart::ImageRef {
                reference, detail, ..
            },
        ] = record.input_parts.as_slice()
        else {
            panic!("picture must have one durable host-issued reference");
        };
        let reference = reference.clone();
        assert_eq!(*detail, Some(ImageDetail::Low));
        assert_eq!(reference.mime_type, "image/png");
        assert_eq!(reference.length, CAMERA_PNG.len() as u64);
        assert_eq!(
            reference.sha256,
            "626f94fe0bf0213e197a430bd58c0acb85ebe2cdec47af0eca079b4d783343dd"
        );
        let path = services
            .data_root()
            .join("media")
            .join(format!("{}.bin", reference.id));
        assert_eq!(std::fs::read(&path).unwrap(), CAMERA_PNG);
        let active_replay = active_replay.unwrap();
        assert!(active_replay.replay);
        assert_eq!(active_replay.run_id, accepted.run_id);
        assert_eq!(active_replay.trace_id, accepted.trace_id);
        let snapshot = snapshot.expect("the original picture request must settle");
        let mut followup = request.clone();
        followup.input_parts.clear();
        followup.user_message = "inspect the previous frame".into();
        if !can_fit {
            assert_eq!(snapshot.state, RunLifecycleState::Failed, "{snapshot:?}");
            let error = snapshot.error.as_ref().unwrap();
            assert!(error.message.contains(&format!("window={context_window}")));
            assert!(
                error
                    .message
                    .contains(&format!("output_reserve={max_tokens}"))
            );
            assert!(error.message.contains("conversation_tokens="));
            assert!(!error.retryable);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
            let durable = services
                .session_manager()
                .get_request_by_run("runtime", &accepted.run_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(durable.error, snapshot.error);
            let replay = facade.start(request.clone()).await.unwrap();
            assert!(replay.replay);
            assert_eq!(replay.run_id, accepted.run_id);
            followup.request_id = "after-picture-context-refusal".into();
            let successor = facade.start(followup).await.unwrap();
            let completion = wait_for_state(
                &facade,
                &successor.run_id,
                &[
                    RunLifecycleState::CompletedPendingAck,
                    RunLifecycleState::Failed,
                ],
            )
            .await
            .unwrap();
            assert_eq!(completion.state, RunLifecycleState::CompletedPendingAck);
            facade.acknowledge(&successor.run_id).await.unwrap();
            facade.shutdown().await.unwrap();
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            assert!(provider.image_samples.lock().unwrap().is_empty());
            assert_eq!(services.storage_status().await.unwrap().reservations, 0);
            println!(
                "camera_persistence_stage={}",
                json!({"context_window":context_window,"max_tokens":max_tokens,"state":snapshot.state,"error":snapshot.error,"media_bytes":CAMERA_PNG.len(),"provider_calls_on_refusal_and_replay":0,"provider_calls_after_successor":1})
            );
            continue;
        }
        assert_eq!(snapshot.state, RunLifecycleState::CompletedPendingAck);
        let checkpoint = checkpoint.unwrap().unwrap();
        assert_eq!(checkpoint.input_parts, record.input_parts);
        assert!(checkpoint.messages.iter().any(|message| {
            matches!(&message.content, claw_api::MessageContent::User { parts, .. } if parts == &record.input_parts)
        }));
        facade.acknowledge(&accepted.run_id).await.unwrap();
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        let (services, facade) = open_facade(config, provider.clone()).await;
        assert_eq!(
            facade.agent_tool_profile("default-agent").await.unwrap(),
            profile
        );
        let replay = facade.start(request.clone()).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, accepted.run_id);
        assert_eq!(replay.trace_id, accepted.trace_id);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&path).unwrap(), CAMERA_PNG);
        assert!(path.is_file(), "picture must exercise file storage");
        release.add_permits(2);
        let mut failures = Vec::new();
        {
            if fault == "missing" {
                std::fs::remove_file(&path).unwrap();
            } else {
                let mut damaged = CAMERA_PNG.to_vec();
                let middle = damaged.len() / 2;
                damaged[middle] ^= 1;
                std::fs::write(&path, damaged).unwrap();
            }
            followup.request_id = format!("picture-{fault}");
            let failed = facade.start(followup.clone()).await.unwrap();
            let failure = wait_for_state(
                &facade,
                &failed.run_id,
                &[
                    RunLifecycleState::Failed,
                    RunLifecycleState::CompletedPendingAck,
                ],
            )
            .await
            .unwrap();
            // Repair before assertions so a failed check cannot strand the fixture's backup.
            std::fs::write(&path, CAMERA_PNG).unwrap();
            assert_eq!(
                failure.state,
                RunLifecycleState::Failed,
                "{fault}: {failure:?}"
            );
            let durable = services
                .session_manager()
                .get_request_by_run("runtime", &failed.run_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(durable.error, failure.error);
            let replay = facade.start(followup.clone()).await.unwrap();
            assert!(replay.replay);
            assert_eq!(replay.run_id, failed.run_id);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                facade.get_run_snapshot(&failed.run_id).await.unwrap().state,
                RunLifecycleState::Failed
            );
            failures.push(json!({"fault":fault,"run_id":failed.run_id,"state":failure.state,"error":failure.error,"provider_calls_after_failed_replay":1}));
            followup.request_id = format!("after-picture-{fault}-repair");
            followup.user_message = "inspect this repaired controlled frame".into();
            followup.input_parts = request.input_parts.clone();
            let successor = facade.start(followup.clone()).await.unwrap();
            let completion = wait_for_state(
                &facade,
                &successor.run_id,
                &[
                    RunLifecycleState::CompletedPendingAck,
                    RunLifecycleState::Failed,
                ],
            )
            .await
            .unwrap();
            assert_eq!(
                completion.state,
                RunLifecycleState::CompletedPendingAck,
                "{completion:?}"
            );
            assert!(completion.messages.iter().any(|message| {
                message.role == Role::Assistant
                    && !message.content.text_projection().trim().is_empty()
            }));
            facade.acknowledge(&successor.run_id).await.unwrap();
            assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        }
        facade.shutdown().await.unwrap();
        assert_eq!(services.storage_status().await.unwrap().reservations, 0);
        assert_eq!(
            *provider.max_tokens_samples.lock().unwrap(),
            vec![Some(max_tokens); 2]
        );
        let samples = provider.image_samples.lock().unwrap();
        assert_eq!(samples.len(), 2);
        for (index, sample) in samples.iter().enumerate() {
            assert!(
                sample.latest_images == request.input_parts,
                "each latest User picture must reach the provider exactly once (sample {index})"
            );
            assert_eq!(
                sample.history_image_count,
                usize::from(index > 0 && context_window == 16_384),
                "older frames reach the wire only when both fit the original context budget"
            );
            assert!(sample.encoded_bytes <= 256 * 1024);
            assert_eq!(
                sample.visible_tools, 0,
                "the original no-tool profile must reach the wire"
            );
        }
        println!(
            "camera_persistence_stage={}",
            json!({"context_window":context_window,"max_tokens":max_tokens,"run_id":accepted.run_id,"trace_id":accepted.trace_id,"reference":reference,"media_bytes":CAMERA_PNG.len(),"provider_frame_bytes":samples.iter().map(|sample|sample.encoded_bytes).collect::<Vec<_>>(),"history_images":samples.iter().map(|sample|sample.history_image_count).collect::<Vec<_>>(),"visible_tools":0,"faults":failures,"provider_calls":provider.calls.load(Ordering::SeqCst),"reservations":0})
        );
    }
}

#[tokio::test]
async fn acknowledged_requests_must_not_accumulate_storage_reservations() {
    let evidence = evidence_path();
    let evidence_directory = evidence.parent().expect("evidence path has a parent");
    std::fs::create_dir_all(evidence_directory).expect("evidence directory should build");
    let root = tempfile::tempdir().expect("temp workspace should build");
    let mut config = Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.db");
    config.agent.stream = false;

    let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::default());
    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, Vec::new())
            .await
            .expect("shared runtime should start"),
    );
    services
        .session_manager()
        .ensure_session(THREAD_ID, "Storage reservation accumulation repro")
        .await
        .expect("session should exist");
    let memory_db = config.memory.path.clone();
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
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

    let data_root = services.data_root().to_path_buf();
    let graph_db = data_root.join("graph-checkpoints.db");
    let files = DatabaseFiles {
        memory_wal: with_wal_suffix(&memory_db),
        memory_db,
        graph_wal: with_wal_suffix(&graph_db),
        graph_db,
    };

    std::fs::write(&evidence, b"").expect("evidence file should truncate");
    append_evidence(
        &evidence,
        &json!({"kind":"fixture", "root":root.path(), "data_root":data_root}),
    );

    let mut completed = 0_usize;
    let mut samples: Vec<Value> = Vec::new();
    let mut named_points_written: Vec<usize> = Vec::new();
    let mut last_sample: Option<Value> = None;
    let mut a1_failures: Vec<Value> = Vec::new();
    let mut rejections: Vec<Value> = Vec::new();

    for index in 1..=REQUEST_LIMIT {
        let accepted = match facade
            .start(CommandRequest {
                skill_invocations: None,
                thread_id: THREAD_ID.to_string(),
                request_id: format!("storage-repro-{index}"),
                user_message: format!("storage reservation accumulation repro request {index}"),
                snapshot_fingerprint: fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
            })
            .await
        {
            Ok(accepted) => accepted,
            Err(error) => {
                let classification = classify_rejection(&error);
                record_rejection(
                    &evidence,
                    &mut rejections,
                    index,
                    "start",
                    &classification,
                    &error.to_string(),
                );
                break;
            }
        };

        let terminal = wait_for_state(
            &facade,
            &accepted.run_id,
            &[
                RunLifecycleState::CompletedPendingAck,
                RunLifecycleState::Failed,
                RunLifecycleState::Cancelled,
            ],
        )
        .await;
        let Some(terminal) = terminal else {
            append_evidence(
                &evidence,
                &json!({
                    "kind":"settle_diagnostics",
                    "request_index":index,
                    "run":facade.get_run_snapshot(&accepted.run_id).await.unwrap(),
                    "diagnostics":facade.run_diagnostics(&accepted.run_id, None).await.map_err(|error|error.to_string()),
                    "maintenance":facade.maintenance_status(),
                }),
            );
            record_rejection(
                &evidence,
                &mut rejections,
                index,
                "settle",
                "settle_timeout",
                "run never reached a terminal pending-ack state in time",
            );
            break;
        };
        if terminal.state != RunLifecycleState::CompletedPendingAck {
            let reason = terminal
                .error
                .as_ref()
                .map(|error| format!("{}: {}", error.code, error.message))
                .unwrap_or_else(|| "terminal state without error info".to_string());
            record_rejection(
                &evidence,
                &mut rejections,
                index,
                "run",
                &format!("run_terminal:{:?}", terminal.state),
                &reason,
            );
            break;
        }

        if let Err(error) = facade.acknowledge(&accepted.run_id).await {
            let classification = classify_rejection(&error);
            record_rejection(
                &evidence,
                &mut rejections,
                index,
                "acknowledge",
                &classification,
                &error.to_string(),
            );
            break;
        }
        let acked =
            wait_for_state(&facade, &accepted.run_id, &[RunLifecycleState::Completed]).await;
        if acked.is_none() {
            record_rejection(
                &evidence,
                &mut rejections,
                index,
                "ack_settle",
                "ack_completion_timeout",
                "acknowledged run never reached Completed in time",
            );
            break;
        }
        completed = index;

        // One sample doubles as the A1 witness: its request_tails view is the
        // ledger state read after this acknowledgment completed.
        let sample = collect_sample(&services, &data_root, &files, index, &accepted.trace_id).await;
        let trace_still_tailed = sample
            .get("request_tails")
            .and_then(|tails| tails.get(accepted.trace_id.as_str()))
            .is_some();
        if trace_still_tailed {
            let entry = sample
                .get("request_tails")
                .and_then(|tails| tails.get(accepted.trace_id.as_str()))
                .cloned()
                .unwrap_or(Value::Null);
            let tail_count = sample
                .get("request_tails")
                .and_then(Value::as_object)
                .map(|tails| tails.len())
                .unwrap_or(0);
            a1_failures.push(json!({
                "request_index": index,
                "trace_id": accepted.trace_id,
                "request_tails_entries": tail_count,
                "trace_entry": entry,
            }));
        }

        if SAMPLE_POINTS.contains(&index) {
            append_evidence(&evidence, &sample);
            named_points_written.push(index);
            print_sample(&sample);
            samples.push(sample.clone());
        }
        last_sample = Some(sample);
    }

    // The last completed request always gets its sample line, even when it is
    // not one of the named sample points.
    if let Some(sample) = last_sample {
        let index = sample
            .get("request_index")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        if !named_points_written.contains(&index) {
            append_evidence(&evidence, &sample);
            print_sample(&sample);
            samples.push(sample);
        }
    }

    // Task book 3.1: after the expected rejection keep the acknowledged error
    // and the actual occupancy.
    if !rejections.is_empty() {
        let stopped = collect_sample(
            &services,
            &data_root,
            &files,
            completed,
            "stopped-occupancy",
        )
        .await;
        append_evidence(
            &evidence,
            &json!({
                "kind": "stopped_occupancy",
                "completed_requests": completed,
                "sample": stopped,
            }),
        );
    }

    let mut a2_failures: Vec<Value> = Vec::new();
    if samples.len() >= 2 {
        let first = &samples[0];
        let reserved_first = first["storage_status"]["reserved_bytes"]
            .as_u64()
            .unwrap_or(0) as i128;
        let main_first = first["storage_status"]["memory_database_bytes"]
            .as_u64()
            .unwrap_or(0) as i128;
        let wal_first = first["storage_status"]["memory_wal_bytes"]
            .as_u64()
            .unwrap_or(0) as i128;
        for sample in samples.iter().skip(1) {
            let index = sample
                .get("request_index")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let reserved = sample["storage_status"]["reserved_bytes"]
                .as_u64()
                .unwrap_or(0) as i128;
            let main = sample["storage_status"]["memory_database_bytes"]
                .as_u64()
                .unwrap_or(0) as i128;
            let wal = sample["storage_status"]["memory_wal_bytes"]
                .as_u64()
                .unwrap_or(0) as i128;
            let main_delta = main - main_first;
            let wal_delta = wal - wal_first;
            let cap = reserved_first + main_delta + wal_delta + A2_SLACK_BYTES;
            if reserved > cap {
                a2_failures.push(json!({
                    "request_index": index,
                    "reserved_bytes": reserved,
                    "cap_bytes": cap,
                    "excess_bytes": reserved - cap,
                    "reserved_bytes_1": reserved_first,
                    "memory_database_delta": main_delta,
                    "memory_wal_delta": wal_delta,
                    "slack_bytes": A2_SLACK_BYTES,
                }));
            }
        }
    }

    let mut a4_failures: Vec<Value> = Vec::new();
    if completed != REQUEST_LIMIT || !rejections.is_empty() {
        a4_failures.push(json!({
            "completed_requests": completed,
            "request_limit": REQUEST_LIMIT,
            "rejections": rejections,
        }));
    }

    let mut failed_assertions: Vec<&str> = Vec::new();
    for (name, failures) in [
        ("A1", &a1_failures),
        ("A2", &a2_failures),
        ("A4", &a4_failures),
    ] {
        for failure in failures {
            append_evidence(
                &evidence,
                &json!({"kind": "assertion_failure", "assertion": name, "detail": failure}),
            );
        }
        if !failures.is_empty() {
            failed_assertions.push(name);
        }
    }

    if !failed_assertions.is_empty() {
        let preserved = root.keep();
        append_evidence(
            &evidence,
            &json!({"kind":"preserved_fixture", "root":preserved}),
        );
    }
    let stopped = facade.shutdown().await;
    if let Err(error) = &stopped {
        append_evidence(
            &evidence,
            &json!({"kind":"shutdown_failure", "error":error.to_string()}),
        );
    }
    stopped.expect("runtime should drain and stop");

    assert!(
        failed_assertions.is_empty(),
        "storage reservation accumulation assertions failed: {} (completed {completed}/{REQUEST_LIMIT}, {} rejection(s); evidence at {})",
        failed_assertions.join(", "),
        rejections.len(),
        evidence.display(),
    );
}

#[tokio::test]
async fn unacknowledged_results_release_execution_slots_and_recover_after_ack() {
    const REQUESTS: usize = 30;
    for read_only in [false, true] {
        let provider = Arc::new(ScriptedProvider::default());
        let (root, services, facade) = facade_fixture(8_192, 512, provider.clone()).await;
        let admission = if read_only { "diagnostic" } else { "ordinary" };
        let start = |request: CommandRequest| {
            let facade = Arc::clone(&facade);
            async move {
                let budget = claw_api::budget::TaskBudget::new(
                    facade.current_snapshot().config.runtime.resources.clone(),
                    std::time::Instant::now(),
                )
                .unwrap();
                let result = if read_only {
                    facade
                        .start_read_only_with_budget(request, budget.clone())
                        .await
                } else {
                    facade.start_with_budget(request, budget.clone()).await
                };
                (result, budget)
            }
        };
        services
            .session_manager()
            .ensure_session(THREAD_ID, "Unacknowledged result retention")
            .await
            .unwrap();
        let mut runs = Vec::new();
        let mut stages = Vec::new();
        let mut rejection = None;
        for index in 0..REQUESTS {
            let request = CommandRequest {
                thread_id: THREAD_ID.into(),
                request_id: format!("storage-no-ack-{index}"),
                user_message: "bounded unacknowledged request".into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
                skill_invocations: None,
            };
            let (result, budget) = start(request.clone()).await;
            let accepted = match result {
                Ok(accepted) => accepted,
                Err(error) => {
                    rejection = Some(error);
                    break;
                }
            };
            let snapshot = wait_for_state(
                &facade,
                &accepted.run_id,
                &[
                    RunLifecycleState::CompletedPendingAck,
                    RunLifecycleState::Failed,
                ],
            )
            .await;
            // Poll the real admission counters without adding diagnostic I/O to the wait.
            let idle = tokio::time::timeout(SETTLE_DEADLINE, async {
                while facade.resource_snapshot().active != 0
                    || budget.active_work() != 0
                    || budget.has_work_lifetime()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .is_ok();
            let diagnostic = facade.run_diagnostics(&accepted.run_id, None).await;
            let storage = services.storage_status().await;
            println!(
                "storage_no_ack_stage={}",
                json!({"admission":admission,"request_index":index, "run_id":accepted.run_id, "trace_id":accepted.trace_id,
                "state":snapshot.as_ref().map(|value|value.state), "idle":idle,
                "original_budget":budget.snapshot(),
                "resources":facade.resource_snapshot(), "diagnostic":diagnostic.as_ref().map_err(|error|error.to_string()),
                "storage":storage.as_ref().map_err(|error|error.to_string())})
            );
            let pending = snapshot
                .as_ref()
                .is_some_and(|value| value.state == RunLifecycleState::CompletedPendingAck);
            runs.push((request, accepted, snapshot));
            stages.push((idle, diagnostic, storage));
            if !idle || !pending {
                break;
            }
        }
        let protected = read_ledger(services.data_root());
        let protected_status = services.storage_status().await;
        let mut acknowledgments = Vec::with_capacity(runs.len());
        for (_, run, _) in &runs {
            acknowledgments.push(facade.acknowledge(&run.run_id).await);
        }
        let calls_before_replay = provider.calls.load(Ordering::SeqCst);
        // Replay still obeys admission; isolate retained-result lifetime here.
        let mut replays = Vec::with_capacity(runs.len());
        for (request, _, _) in &runs {
            replays.push(start(request.clone()).await.0);
        }
        let calls_after_replay = provider.calls.load(Ordering::SeqCst);
        let released = read_ledger(services.data_root());
        let released_status = services.storage_status().await;
        let (fresh, fresh_budget) = start(CommandRequest {
            thread_id: THREAD_ID.into(),
            request_id: "storage-no-ack-after-release".into(),
            user_message: "new request after result retirement".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: None,
        })
        .await;
        let fresh_snapshot = if let Ok(run) = &fresh {
            wait_for_state(
                &facade,
                &run.run_id,
                &[
                    RunLifecycleState::CompletedPendingAck,
                    RunLifecycleState::Failed,
                ],
            )
            .await
        } else {
            None
        };
        let fresh_ack = if let Ok(run) = &fresh {
            Some(facade.acknowledge(&run.run_id).await)
        } else {
            None
        };
        let shutdown = facade.shutdown().await;
        let final_status = services.storage_status().await;
        let final_ledger = read_ledger(services.data_root());
        let report = json!({"admission":admission,"accepted":runs.len(), "requested":REQUESTS,
        "rejection":rejection.as_ref().map(|error|json!({"kind":classify_rejection(error),"error":error.to_string()})),
        "protected_ledger":protected, "protected_status":protected_status.as_ref().map_err(|error|error.to_string()),
        "acknowledgments":acknowledgments.iter().map(|value|value.as_ref().map_err(|error|error.to_string())).collect::<Vec<_>>(),
        "released_ledger":released, "released_status":released_status.as_ref().map_err(|error|error.to_string()),
        "calls_before_replay":calls_before_replay,"calls_after_replay":calls_after_replay,
        "replays":replays.iter().map(|value|value.as_ref().map_err(|error|error.to_string())).collect::<Vec<_>>(),
        "fresh":fresh.as_ref().map_err(|error|error.to_string()),"fresh_snapshot":fresh_snapshot,
        "fresh_ack":fresh_ack.as_ref().map(|value|value.as_ref().map_err(|error|error.to_string())),
        "fresh_budget":fresh_budget.snapshot(),"fresh_work_lifetime":fresh_budget.has_work_lifetime(),
        "shutdown":shutdown.as_ref().map_err(|error|error.to_string()),
        "final_status":final_status.as_ref().map_err(|error|error.to_string()),"final_ledger":final_ledger});
        println!("storage_no_ack_result={report}");
        let mut failures = Vec::new();
        if runs.len() != REQUESTS || rejection.is_some() {
            failures.push("all bounded requests must complete while prior results await ACK");
        }
        for ((request, run, snapshot), (idle, diagnostic, storage)) in runs.iter().zip(&stages) {
            if !idle
                || !diagnostic.as_ref().is_ok_and(|value| {
                    value.run_id == run.run_id
                        && value.snapshot_fingerprint == request.snapshot_fingerprint
                        && value
                            .budget
                            .as_ref()
                            .is_none_or(|budget| budget.active_work == 0)
                        && value
                            .persisted_budget
                            .as_ref()
                            .is_some_and(|budget| budget.usage.provider_calls == 1)
                })
                || storage.is_err()
            {
                failures.push(
                "completed work must release its admission while retaining original diagnostics",
            );
            }
            if !snapshot.as_ref().is_some_and(|value| {
                value.state == RunLifecycleState::CompletedPendingAck
                    && value.ack_required
                    && value
                        .messages
                        .iter()
                        .rev()
                        .find(|message| message.role == Role::Assistant)
                        .is_some_and(|message| {
                            message.content.text_projection() == "storage-repro-acknowledged-answer"
                        })
            }) || protected["request_tails"][&run.trace_id]["terminal"] != "AckPending"
            {
                failures
                    .push("unacknowledged results and their original tails must remain protected");
            }
        }
        if !protected_status.as_ref().is_ok_and(|status| {
            status.reservation_records.as_ref().is_some_and(|records| {
                records.ack_pending_tails == runs.len()
                    && records.in_flight_allocations == 0
                    && records.ordinary_wal_writes == 0
                    && records.allocation_wal_writes == 0
                    && status.reservations <= records.capacity
            })
        }) {
            failures.push("protected capacity must account for pending results, not live writes");
        }
        if !acknowledgments.iter().all(Result::is_ok)
            || !released_status
                .as_ref()
                .is_ok_and(|status| status.reservations == 0)
            || !request_tails(&released).is_empty()
        {
            failures.push("ACK must retire all original tails and restore storage capacity");
        }
        if calls_before_replay != runs.len()
            || calls_after_replay != calls_before_replay
            || replays.iter().zip(&runs).any(|(replay, (_, run, _))| {
                !replay.as_ref().is_ok_and(|value| {
                    value.replay
                        && value.run_id == run.run_id
                        && value.trace_id == run.trace_id
                        && value.thread_id == run.thread_id
                        && value.request_id == run.request_id
                        && value.snapshot_fingerprint == run.snapshot_fingerprint
                })
            })
        {
            failures.push("replay must preserve original identities without another provider call");
        }
        if !fresh_snapshot
            .as_ref()
            .is_some_and(|value| value.state == RunLifecycleState::CompletedPendingAck)
            || !fresh_ack.as_ref().is_some_and(|value| value.is_ok())
            || provider.calls.load(Ordering::SeqCst) != runs.len() + 1
            || !final_status
                .as_ref()
                .is_ok_and(|status| status.reservations == 0)
            || !request_tails(&final_ledger).is_empty()
            || shutdown.is_err()
            || facade.resource_snapshot().active != 0
            || facade.resource_snapshot().waiting != 0
            || fresh_budget.active_work() != 0
            || fresh_budget.has_work_lifetime()
        {
            failures.push("new work and shutdown must succeed after original results are retired");
        }
        if !failures.is_empty() {
            let marker = evidence_path().with_file_name(format!(
                "no-ack-first-failure-{}-{admission}.json",
                std::env::consts::OS
            ));
            std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
            {
                Ok(mut file) => {
                    let preserved = root.keep();
                    serde_json::to_writer_pretty(
                        &mut file,
                        &json!({"root":preserved,"failures":failures,"report":report}),
                    )
                    .unwrap();
                    file.sync_all().unwrap();
                    eprintln!(
                        "preserved first unacknowledged-result failure: {}",
                        marker.display()
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot preserve {}: {error}", marker.display()),
            }
        }
        assert!(
            failures.is_empty(),
            "unacknowledged result regression: {}",
            failures.join(", ")
        );
    }
}

#[tokio::test]
async fn truncated_wal_does_not_keep_main_database_capacity_reserved() {
    use claw_api::storage_budget::{StorageClass, StorageDemand};

    let provider = Arc::new(ScriptedProvider::default());
    let (root, services, facade) = facade_fixture(8_192, 512, provider.clone()).await;
    services
        .session_manager()
        .ensure_session(THREAD_ID, "Checkpoint capacity recovery")
        .await
        .unwrap();
    for index in 0..2 {
        let run = facade
            .start(CommandRequest {
                thread_id: THREAD_ID.into(),
                request_id: format!("storage-main-growth-{index}"),
                user_message: "bounded main-growth accounting request".into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
                skill_invocations: None,
            })
            .await
            .unwrap();
        let snapshot = wait_for_state(
            &facade,
            &run.run_id,
            &[
                RunLifecycleState::CompletedPendingAck,
                RunLifecycleState::Failed,
            ],
        )
        .await
        .unwrap();
        assert_eq!(snapshot.state, RunLifecycleState::CompletedPendingAck);
        facade.acknowledge(&run.run_id).await.unwrap();
    }
    let limits = facade.current_snapshot().config.runtime.resources.storage;
    let before_shutdown = services.storage_status().await.unwrap();
    let before_ledger = read_ledger(services.data_root());
    assert!(before_shutdown.memory_wal_bytes > 0);
    assert!(
        before_ledger["pending_main_growth"]["memory"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "the fixture must establish a real WAL commitment before closing"
    );
    facade.shutdown().await.unwrap();
    let status = services.storage_status().await.unwrap();
    let ledger = read_ledger(services.data_root());
    assert_eq!(
        status.memory_wal_bytes, 0,
        "the source connection must close"
    );
    assert_eq!(status.graph_wal_bytes, 0, "graph workers must close");
    assert_eq!(
        status.reservations, 0,
        "all original write owners must settle"
    );
    let pending = ledger["pending_main_growth"]["memory"]
        .as_u64()
        .unwrap_or(0);
    // Reserve only capacity; this test does not allocate or write a large database.
    let limit = limits.memory_db_bytes;
    let requested = limit
        .checked_sub(status.memory_database_bytes)
        .and_then(|remaining| remaining.checked_sub(4_096))
        .unwrap();
    let outcome = services
        .storage_limiter()
        .reserve(&[StorageDemand {
            class: StorageClass::MemoryDatabase,
            bytes: requested,
        }])
        .await;
    let granted = outcome.is_ok();
    let error = outcome.as_ref().err().map(ToString::to_string);
    if let Ok(mut reservation) = outcome {
        reservation.release().await.unwrap();
    }
    let report = json!({
        "before_shutdown":before_shutdown, "before_ledger":before_ledger,
        "storage":status, "ledger":ledger, "memory_pending_bytes":pending,
        "memory_limit_bytes":limit, "requested_bytes":requested,
        "granted":granted, "error":error, "provider_calls":provider.calls.load(Ordering::SeqCst),
        "resources":facade.resource_snapshot()
    });
    println!("storage_main_growth_capacity={report}");
    if !granted {
        let marker = evidence_path().with_file_name(format!(
            "main-growth-first-failure-{}.json",
            std::env::consts::OS
        ));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
        {
            Ok(mut file) => {
                let preserved = root.keep();
                serde_json::to_writer_pretty(&mut file, &json!({"root":preserved,"report":report}))
                    .unwrap();
                file.sync_all().unwrap();
                eprintln!(
                    "preserved first main-growth capacity failure: {}",
                    marker.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("cannot preserve {}: {error}", marker.display()),
        }
    }
    assert!(
        granted,
        "truncated WAL must not keep nonexistent future main growth: {report}"
    );
    let limiter = services.storage_limiter();
    for (database, main_class, wal_class, actual_bytes, database_limit) in [
        (
            "memory",
            StorageClass::MemoryDatabase,
            StorageClass::MemoryWal,
            status.memory_database_bytes,
            limits.memory_db_bytes,
        ),
        (
            "graph",
            StorageClass::GraphDatabase,
            StorageClass::GraphWal,
            status.graph_database_bytes,
            limits.graph_db_bytes,
        ),
    ] {
        let settled = read_ledger(services.data_root());
        assert!(settled["pending_main_growth"][database].is_null());
        assert!(settled["main_growth_baseline"][database].is_null());
        let mut writer = limiter
            .reserve(&[
                StorageDemand {
                    class: main_class,
                    bytes: 8_192,
                },
                StorageDemand {
                    class: wal_class,
                    bytes: 8_192,
                },
            ])
            .await
            .unwrap();
        let main = [StorageDemand {
            class: main_class,
            bytes: database_limit - actual_bytes - 4_096,
        }];
        let protected = read_ledger(services.data_root());
        let blocked = limiter.reserve(&main).await;
        assert!(
            matches!(blocked, Err(ClawError::ResourceLimit(_))),
            "a granted writer must retain its main and WAL reservation"
        );
        assert_eq!(read_ledger(services.data_root()), protected);
        writer.release().await.unwrap();
        let mut accepted = limiter.reserve(&main).await.unwrap();
        accepted.release().await.unwrap();
        let settled = read_ledger(services.data_root());
        let over_limit = limiter
            .reserve(&[StorageDemand {
                class: main_class,
                bytes: database_limit - actual_bytes + 1,
            }])
            .await;
        assert!(matches!(over_limit, Err(ClawError::ResourceLimit(_))));
        assert_eq!(read_ledger(services.data_root()), settled);
    }
    assert_eq!(services.storage_status().await.unwrap().reservations, 0);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}
