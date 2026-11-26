//! Application state management for Claw GUI
//!
//! Central state shared across all Tauri commands.
//! Covers: chat, multi-agent, context management, worktree, process monitoring.

use claw_api::{Provider, RunSnapshot, RuntimeEvent, RuntimeEventKind};
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeServices};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tauri::{AppHandle, Emitter};
use tokio::sync::{Mutex, broadcast};
use tokio::task::JoinHandle;

type SnapshotFuture = Pin<Box<dyn Future<Output = Result<Vec<RunSnapshot>, String>> + Send>>;

/// Central application state shared across all Tauri commands
pub struct AppState {
    pub app: AppHandle,
    /// Shared durable request/lifecycle facade. New GUI commands must enter
    /// through this boundary; legacy projections remain read-only adapters
    /// until their command surfaces are migrated.
    pub facade: Arc<RuntimeFacade>,
    pub closing: AtomicBool,
    pub shutdown_complete: AtomicBool,
    // A local `ui_preferences` block used to hold an `auto_compress` /
    // `compression_threshold` pair that nothing ever read: the runtime's
    // `compress_session_to_fit` ignores it and `claw-config` has no such
    // field. Keeping it made the GUI a second, non-durable source of
    // compression policy, so the policy projection is now reported as
    // `null` (Unavailable) until the runtime exposes it.
    /// One application-lifecycle-owned bridge for all durable runtime events.
    /// The handle is a lifecycle resource, not a cache of runtime facts.
    pub event_bridge: RuntimeEventBridge,
}

/// Owns the single Tauri subscription that relays canonical runtime events.
///
/// A per-run subscriber loses events when multiple runs overlap and creates a
/// task that outlives the application lifecycle. Keeping only the task handle
/// here makes the bridge start/stop with the same AppState that owns shutdown.
pub struct RuntimeEventBridge {
    task: Mutex<Option<JoinHandle<()>>>,
}

impl RuntimeEventBridge {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            task: Mutex::const_new(None),
        }
    }

    /// Start the bridge once. All runs share this receiver and event name.
    pub async fn start(&self, app: AppHandle, facade: Arc<RuntimeFacade>) {
        let mut task = self.task.lock().await;
        if task.is_some() {
            return;
        }

        let events = facade.subscribe();
        let snapshot_facade = Arc::clone(&facade);
        let mut load_snapshots = move || {
            let facade = Arc::clone(&snapshot_facade);
            Box::pin(async move {
                facade
                    .try_list_run_snapshots()
                    .await
                    .map_err(|error| error.to_string())
            }) as SnapshotFuture
        };
        let mut emit = move |event: RuntimeEvent| {
            if let Err(error) = app.emit("runtime-event", event) {
                tracing::warn!(%error, "failed to publish runtime-event to Tauri");
            }
        };
        *task = Some(tokio::spawn(async move {
            relay_runtime_events(events, &mut load_snapshots, &mut emit).await;
        }));
    }

    /// Stop the bridge after the runtime has flushed its final durable state.
    pub async fn stop(&self) {
        let task = self.task.lock().await.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Default for RuntimeEventBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Chat message for GUI display
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub timestamp: Option<String>,
    pub tool_calls: Option<Vec<serde_json::Value>>,
    pub usage: Option<UsageInfo>,
    /// Thread ID this message belongs to
    pub thread_id: Option<String>,
}

/// Token usage information
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UsageInfo {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// Performance metrics
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Metrics {
    pub total_requests: u64,
    pub total_tokens: u64,
    pub avg_latency_ms: f64,
    pub error_count: u64,
    pub uptime_seconds: u64,
}

// ── Multi-Agent ──────────────────────────────────────────────────────

/// State of a single agent
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentState {
    pub id: String,
    pub name: String,
    pub status: AgentStatus,
    pub model: String,
    pub current_task: String,
    pub steps_completed: u32,
    pub context_tokens: u32,
    pub max_context_tokens: u32,
    pub tools_used: HashMap<String, u32>,
    /// False when the runtime has not exposed durable per-agent metrics.
    pub metrics_available: bool,
    pub created_at: String,
    pub last_active: String,
    pub parent_id: Option<String>,
    pub child_ids: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    Waiting,
    Paused,
    Archived,
    Completed,
    Failed,
    Idle,
}

// ── Worktree Management ──────────────────────────────────────────────

/// Worktree state
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeState {
    pub root_path: String,
    pub current_branch: String,
    pub files: Vec<FileEntry>,
    pub git_status: GitStatus,
    pub recent_branches: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub status: FileStatus,
    pub size: u64,
    pub icon: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Unmodified,
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub branch: String,
    pub modified: u32,
    pub staged: u32,
    pub untracked: u32,
    pub ahead: u32,
    pub behind: u32,
    pub is_clean: bool,
}

// ── Process Monitoring ───────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub id: String,
    pub task_type: String,
    pub status: String,
    /// `None` when the runtime did not source a start time or the elapsed span
    /// is negative. Serialized as `null` so the GUI renders Unavailable; a `0`
    /// here would be indistinguishable from a run that really took no time.
    pub duration_ms: Option<u64>,
    pub agent_id: Option<String>,
    pub description: String,
}

// ── Thread Management ────────────────────────────────────────────────

/// Conversation thread
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub agent_id: Option<String>,
    pub message_count: u32,
    pub created_at: String,
    pub last_message_at: String,
    pub pinned: bool,
    pub tags: Vec<String>,
}

impl AppState {
    pub fn new(
        app: AppHandle,
        runtime: RuntimeServices,
        config: claw_config::Config,
        provider: Arc<dyn Provider>,
        config_path: PathBuf,
    ) -> claw_api::Result<Self> {
        let runtime = Arc::new(runtime);
        let controller = Arc::new(RuntimeController::new(
            config_path.clone(),
            config.clone(),
            Arc::clone(&provider),
            runtime.runtime_bindings(),
            Arc::new(Self::build_provider),
        )?);
        let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&runtime));
        Ok(Self {
            app,
            facade,
            closing: AtomicBool::new(false),
            shutdown_complete: AtomicBool::new(false),
            event_bridge: RuntimeEventBridge::new(),
        })
    }

    /// Start the canonical event transport after the runtime is initialized.
    pub async fn start_event_bridge(&self) {
        self.event_bridge
            .start(self.app.clone(), Arc::clone(&self.facade))
            .await;
    }

    /// Build a provider from a short-lived credential-injected copy. The copy
    /// is never retained in application state or written to a config layer.
    pub fn build_provider(config: &claw_config::Config) -> claw_api::Result<Arc<dyn Provider>> {
        let mut provider_config = config.clone();
        claw_config::load_credentials_to_config(&mut provider_config)?;
        claw_providers::provider_from_config(&provider_config.agent.model, &provider_config)
    }

    pub fn ensure_open(&self) -> Result<(), String> {
        if self.closing.load(Ordering::Acquire) {
            Err("Claw is shutting down; no new operation can start".to_string())
        } else {
            Ok(())
        }
    }

    pub async fn messages_for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Vec<claw_api::Message>, String> {
        self.facade
            .get_session(thread_id)
            .await
            .map_err(|error| format!("Could not load active thread: {error}"))?
            .map(|session| session.messages)
            .ok_or_else(|| format!("Thread '{thread_id}' was not found"))
    }

    /// Stop accepting work, drain the active agent task, then snapshot and
    /// close the shared runtime. Runtime shutdown itself is idempotent.
    pub async fn shutdown(&self) -> Result<(), claw_runtime::RuntimeServiceError> {
        self.closing.store(true, Ordering::Release);
        let result = self
            .facade
            .shutdown()
            .await
            .map_err(|error| claw_runtime::RuntimeServiceError::State(error.to_string()));
        self.event_bridge.stop().await;
        if result.is_ok() {
            self.shutdown_complete.store(true, Ordering::Release);
        }
        result
    }
}

async fn relay_runtime_events<S, E>(
    mut events: broadcast::Receiver<RuntimeEvent>,
    load_snapshots: &mut S,
    emit: &mut E,
) where
    S: FnMut() -> SnapshotFuture,
    E: FnMut(RuntimeEvent),
{
    loop {
        match events.recv().await {
            Ok(event) => emit(event),
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(skipped, "runtime-event bridge lagged; emitting snapshots");
                match load_snapshots().await {
                    Ok(snapshots) => {
                        for snapshot in snapshots {
                            emit(runtime_event_from_snapshot(snapshot));
                        }
                    }
                    Err(error) => {
                        tracing::error!(%error, "failed to resynchronize runtime snapshots")
                    }
                }
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

fn runtime_event_from_snapshot(snapshot: RunSnapshot) -> RuntimeEvent {
    RuntimeEvent {
        thread_id: snapshot.thread_id.clone(),
        request_id: snapshot.request_id.clone(),
        trace_id: snapshot.trace_id.clone(),
        run_id: Some(snapshot.run_id.clone()),
        agent_id: Some(snapshot.agent_id.clone()),
        sequence: snapshot.sequence,
        snapshot_fingerprint: snapshot.snapshot_fingerprint.clone(),
        state: snapshot.state,
        kind: RuntimeEventKind::Snapshot {
            snapshot: Box::new(snapshot),
        },
    }
}

pub(crate) fn emit_runtime_snapshot(app: &AppHandle, snapshot: RunSnapshot) {
    if let Err(error) = app.emit("runtime-event", runtime_event_from_snapshot(snapshot)) {
        tracing::warn!(%error, "failed to publish runtime snapshot compensation");
    }
}

#[cfg(test)]
mod event_bridge_tests {
    use super::*;
    use claw_api::{
        EccCorrection, EccCycleProjection, EccReviewStatus, EccSignal, EccStage, Message, Role,
    };
    use std::sync::Mutex as StdMutex;

    fn event(run_id: &str, sequence: u64) -> RuntimeEvent {
        RuntimeEvent {
            thread_id: format!("thread-{run_id}"),
            request_id: format!("request-{run_id}"),
            trace_id: format!("trace-{run_id}"),
            run_id: Some(run_id.to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence,
            snapshot_fingerprint: "sha256:test".to_string(),
            state: claw_api::RunLifecycleState::Running,
            kind: RuntimeEventKind::Accepted,
        }
    }

    fn snapshot(run_id: &str, sequence: u64) -> RunSnapshot {
        RunSnapshot {
            thread_id: format!("thread-{run_id}"),
            request_id: format!("request-{run_id}"),
            run_id: run_id.to_string(),
            trace_id: format!("trace-{run_id}"),
            agent_id: "default-agent".to_string(),
            snapshot_fingerprint: "sha256:test".to_string(),
            state: claw_api::RunLifecycleState::Running,
            sequence,
            messages: vec![Message {
                role: Role::User,
                content: "hello".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            pending_action: None,
            error: None,
            recovery_required: false,
            ack_required: false,
            ecc: None,
            started_at: None,
            updated_at: None,
        }
    }

    fn ecc_cycle(run_id: &str) -> EccCycleProjection {
        EccCycleProjection {
            cycle_id: format!("ecc:{run_id}"),
            run_id: run_id.to_string(),
            request_id: format!("request-{run_id}"),
            snapshot_fingerprint: "sha256:test".to_string(),
            stage: EccStage::Corrected,
            score: 88,
            signals: vec![EccSignal::ReflectionIssue],
            corrections: vec![EccCorrection::ReviewLearningCandidate],
            candidate_reference: Some(format!("candidate:{run_id}")),
            audit_reference: Some(format!("audit:{run_id}")),
            review_status: EccReviewStatus::Pending,
            observed_at: "2026-08-04T00:00:00Z".to_string(),
            corrected_at: Some("2026-08-04T00:00:01Z".to_string()),
            verified_at: None,
            closed_at: None,
            verdict: None,
            verdict_source: None,
            verdict_provenance: None,
            updated_at: "2026-08-04T00:00:01Z".to_string(),
        }
    }

    #[tokio::test]
    async fn one_bridge_forwards_events_for_concurrent_runs() {
        let (sender, receiver) = broadcast::channel(8);
        let received = Arc::new(StdMutex::new(Vec::new()));
        let received_by_emit = Arc::clone(&received);
        let mut load_snapshots = || Box::pin(async { Ok(Vec::new()) }) as SnapshotFuture;
        let mut emit = move |event: RuntimeEvent| {
            received_by_emit.lock().expect("test lock").push(event);
        };

        let task = tokio::spawn(async move {
            relay_runtime_events(receiver, &mut load_snapshots, &mut emit).await;
        });
        sender.send(event("run-a", 1)).expect("receiver is alive");
        sender.send(event("run-b", 1)).expect("receiver is alive");
        drop(sender);
        task.await.expect("bridge should exit after channel close");

        let received = received.lock().expect("test lock");
        let run_ids = received
            .iter()
            .filter_map(|event| event.run_id.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(run_ids, vec!["run-a", "run-b"]);
    }

    #[tokio::test]
    async fn bridge_emits_all_run_snapshots_after_lag() {
        let (sender, receiver) = broadcast::channel(1);
        let received = Arc::new(StdMutex::new(Vec::new()));
        let received_by_emit = Arc::clone(&received);
        let snapshots = vec![snapshot("run-a", 4), snapshot("run-b", 7)];
        let mut load_snapshots = move || {
            let snapshots = snapshots.clone();
            Box::pin(async move { Ok(snapshots) }) as SnapshotFuture
        };
        let mut emit = move |event: RuntimeEvent| {
            received_by_emit.lock().expect("test lock").push(event);
        };

        sender.send(event("run-a", 1)).expect("receiver is alive");
        sender.send(event("run-b", 2)).expect("receiver is alive");
        drop(sender);
        relay_runtime_events(receiver, &mut load_snapshots, &mut emit).await;

        let received = received.lock().expect("test lock");
        let snapshot_ids = received
            .iter()
            .filter_map(|event| match &event.kind {
                RuntimeEventKind::Snapshot { snapshot } => Some(snapshot.run_id.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(snapshot_ids, vec!["run-a", "run-b"]);
    }

    #[tokio::test]
    async fn bridge_forwards_ecc_updated_without_redefining_the_event() {
        let (sender, receiver) = broadcast::channel(2);
        let received = Arc::new(StdMutex::new(Vec::new()));
        let received_by_emit = Arc::clone(&received);
        let mut load_snapshots = || Box::pin(async { Ok(Vec::new()) }) as SnapshotFuture;
        let mut emit = move |event: RuntimeEvent| {
            received_by_emit.lock().expect("test lock").push(event);
        };
        let cycle = ecc_cycle("run-ecc");
        let event = RuntimeEvent {
            thread_id: "thread-run-ecc".to_string(),
            request_id: "request-run-ecc".to_string(),
            trace_id: "trace-run-ecc".to_string(),
            run_id: Some("run-ecc".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 12,
            snapshot_fingerprint: cycle.snapshot_fingerprint.clone(),
            state: claw_api::RunLifecycleState::Running,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle.clone()),
            },
        };
        sender.send(event).expect("receiver is alive");
        drop(sender);
        relay_runtime_events(receiver, &mut load_snapshots, &mut emit).await;

        let received = received.lock().expect("test lock");
        assert_eq!(received.len(), 1);
        match &received[0].kind {
            RuntimeEventKind::EccUpdated { cycle: forwarded } => {
                assert_eq!(forwarded.cycle_id, cycle.cycle_id);
                assert_eq!(forwarded.review_status, EccReviewStatus::Pending);
            }
            other => panic!("unexpected runtime event: {other:?}"),
        }
    }

    #[test]
    fn snapshot_compensation_uses_canonical_runtime_event_shape() {
        let mut run_snapshot = snapshot("run-a", 9);
        run_snapshot.ecc = Some(ecc_cycle("run-a"));
        let event = runtime_event_from_snapshot(run_snapshot);
        let value = serde_json::to_value(&event).expect("runtime event serializes");
        assert_eq!(value["run_id"], "run-a");
        assert_eq!(value["sequence"], 9);
        assert_eq!(value["kind"]["type"], "snapshot");
        assert_eq!(value["kind"]["snapshot"]["ecc"]["cycle_id"], "ecc:run-a");
    }

    #[test]
    fn worktree_projection_serializes_in_frontend_case() {
        let projection = WorktreeState {
            root_path: "C:/workspace".to_string(),
            current_branch: "main".to_string(),
            files: vec![FileEntry {
                path: "src/main.rs".to_string(),
                name: "main.rs".to_string(),
                is_dir: false,
                depth: 1,
                status: FileStatus::Modified,
                size: 42,
                icon: "rust".to_string(),
            }],
            git_status: GitStatus {
                branch: "main".to_string(),
                modified: 1,
                is_clean: false,
                ..GitStatus::default()
            },
            recent_branches: vec!["main".to_string()],
        };

        let value = serde_json::to_value(projection).expect("worktree projection serializes");
        assert_eq!(value["rootPath"], "C:/workspace");
        assert_eq!(value["currentBranch"], "main");
        assert_eq!(value["gitStatus"]["branch"], "main");
        assert_eq!(value["gitStatus"]["isClean"], false);
        assert_eq!(value["files"][0]["isDir"], false);
        assert!(value.get("git_status").is_none());
    }

    #[test]
    fn task_projection_serializes_in_frontend_case() {
        let task = TaskInfo {
            id: "run-1".to_string(),
            task_type: "agent_run".to_string(),
            status: "running".to_string(),
            duration_ms: Some(42),
            agent_id: Some("default-agent".to_string()),
            description: "Agent run request-1".to_string(),
        };

        let value = serde_json::to_value(task).expect("task projection serializes");
        assert_eq!(value["taskType"], "agent_run");
        assert_eq!(value["durationMs"], 42);
        assert_eq!(value["agentId"], "default-agent");
        assert!(value.get("task_type").is_none());
    }

    #[test]
    fn task_projection_serializes_unsourced_duration_as_null() {
        let task = TaskInfo {
            id: "run-1".to_string(),
            task_type: "agent_run".to_string(),
            status: "running".to_string(),
            duration_ms: None,
            agent_id: Some("default-agent".to_string()),
            description: "Agent run request-1".to_string(),
        };

        let value = serde_json::to_value(task).expect("task projection serializes");
        assert!(
            value["durationMs"].is_null(),
            "an unsourced duration must serialize as null, not 0: {value}"
        );
    }
}
