//! Reproduction test for the long-running storage reservation occupation
//! (task book section 4, steps 1-6; single priority fix: long-term storage
//! reservation occupation).
//!
//! Container experiment four observed a behavior this test must reproduce
//! deterministically on the host: in one process, against one fixed set of
//! SQLite databases, sequentially submitted real facade standard requests
//! settle and are fully acknowledged, yet the durable reservation never
//! shrinks back with the terminal state — roughly 3.97 MiB accumulates per
//! request until about 33 acknowledged requests exhaust the 128 MiB shared
//! budget (the `memory_database` dimension, 134217728 bytes). Later claims
//! are then rejected and the paired backup reports `Resource limit exceeded`.
//!
//! Assembly mirrors two existing fixtures:
//! - `crates/claw-runtime/src/services/checkpoint_space_tests.rs` for the
//!   limiter/ledger closed loop (the production `RuntimeServices` builds the
//!   same `StorageBudget` + managed WAL pair, see `services.rs:565-610`);
//! - `crates/claw-runtime/tests/facade_estop_under_load.rs` for driving real
//!   standard requests through the facade with a mock provider: start, wait
//!   for `CompletedPendingAck`, acknowledge through the facade ACK path
//!   (`facade.rs:3268`, which releases the acknowledged tail at
//!   `facade.rs:3450`), wait for `Completed`.
//!
//! Hard assertions (they must fail on the current version and pass once the
//! settlement leak is fixed):
//! - A1: after each acknowledgment the request's `trace_id` is gone from the
//!   durable ledger's `request_tails`;
//! - A2: at every sample point, `reserved_bytes(k)` stays within
//!   `reserved_bytes(1)` plus the measured memory-database and memory-WAL
//!   growth plus 262144 bytes of slack. Task book 3.3: a request that
//!   finished with nothing left to settle has no reservation that grows with
//!   the number of historic requests;
//! - A4: on the fixed version all 100 requests complete with zero
//!   rejections; on the red version every rejection is recorded with its real
//!   reason classification before submission stops (task book 3.1: after the
//!   expected rejection no new business request is submitted, the
//!   acknowledged error and the actual occupancy are kept).
//!
//! Determinism: single process, mock provider, temporary directories, no
//! network, no real model, no hardware, and no correctness dependency on
//! sleep timing (sleeps only bound the state-polling backstops, exactly as
//! in the estop fixture).
//!
//! Frozen parameters are never touched: the test uses the default storage
//! limits of `Config::default()`, which are exactly the frozen values —
//! shared request tail `min(32 MiB, wal_reserve_bytes)`
//! (`storage_budget.rs:28`), WAL soft 24 MiB / hard 32 MiB and the 128 MiB
//! shared budget on the `memory_database` dimension
//! (`claw-api/src/budget.rs:45-53`), the 256 KiB initial per-database tail
//! (`session.rs:2339`), the 2 MiB single-transaction growth ceiling and the
//! 64 KiB post-terminal acknowledgment reserve (`storage_budget.rs:975`).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, Provider, Response, RunLifecycleState, RunSnapshot,
    StreamChunk,
};
use claw_config::Config;
use claw_runtime::{
    RuntimeController, RuntimeFacade, RuntimeFacadeError, RuntimeProfile, RuntimeServices,
};
use serde_json::{Map, Value, json};

/// Sequential standard requests to submit. The run stops at the first
/// rejected request (task book 3.1) and never exceeds this bound.
const REQUEST_LIMIT: usize = 100;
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

/// Deterministic mock model: no network, no real weights, immediate answer.
struct ScriptedProvider;

#[async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &'static str {
        "storage-repro-scripted"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        Ok(Response {
            content: Some("storage-repro-acknowledged-answer".to_string()),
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
    tokio::time::timeout(SETTLE_DEADLINE, async {
        loop {
            let snapshot = facade
                .get_run_snapshot(run_id)
                .await
                .expect("run snapshot should stay readable");
            if targets.contains(&snapshot.state) {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok()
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

#[tokio::test]
async fn acknowledged_requests_must_not_accumulate_storage_reservations() {
    let root = tempfile::tempdir().expect("temp workspace should build");
    let mut config = Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.db");
    config.agent.stream = false;

    let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider);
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
    let controller = Arc::new(RuntimeController::new(
        root.path().join("config.toml"),
        config,
        provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
    ));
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

    let evidence = evidence_path();
    std::fs::create_dir_all(evidence.parent().expect("evidence path has a parent"))
        .expect("evidence directory should build");
    std::fs::write(&evidence, b"").expect("evidence file should truncate");

    let mut completed = 0_usize;
    let mut samples: Vec<Value> = Vec::new();
    let mut named_points_written: Vec<usize> = Vec::new();
    let mut last_sample: Option<Value> = None;
    let mut a1_failures: Vec<Value> = Vec::new();
    let mut rejections: Vec<Value> = Vec::new();

    for index in 1..=REQUEST_LIMIT {
        let accepted = match facade
            .start(CommandRequest {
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

    services.shutdown().await.expect("runtime should stop");

    assert!(
        failed_assertions.is_empty(),
        "storage reservation accumulation assertions failed: {} (completed {completed}/{REQUEST_LIMIT}, {} rejection(s); evidence at {})",
        failed_assertions.join(", "),
        rejections.len(),
        evidence.display(),
    );
}
