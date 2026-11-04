//! Shared presentation-neutral runtime facade.
//!
//! CLI, TUI, and GUI use this module as the only request boundary. It owns
//! request idempotency, ordered lifecycle events, durable projections, and the
//! shutdown drain. Presentation layers only translate these results into
//! terminal or Tauri/React interactions.

use crate::governance::{
    config_patch_risk, fingerprint_serializable, validate_governance_actor,
    validate_governance_target, validate_proposal,
};
use crate::intelligence::EccClosure;
use crate::{
    Agent, AgentToolProfile, RuntimeController, RuntimeControllerError, RuntimeLease,
    RuntimeServices,
};
use crate::{RuntimeLogEntry, RuntimeLogStatus, RuntimeRecoveryStatus};
use claw_api::{
    Action, ActionSummary, ClawError, CommandRequest, ConfigUpdateResult, EccCycleProjection,
    EccReviewDecision, EccReviewStatus, EccStage, ExecutionRequest, GovernanceDecision,
    GovernanceDomain, GovernanceProposal, GovernanceStatus, LifecyclePhase, Message,
    PolicyDecision, RunLifecycleState, RunSnapshot, RuntimeErrorInfo, RuntimeEvent,
    RuntimeEventKind, RuntimeLifecycleSnapshot, StepEvent, ToolSemantics,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::time::Instant;
use thiserror::Error;
use tokio::sync::{Mutex, Notify, OwnedSemaphorePermit, RwLock, Semaphore, broadcast, mpsc, watch};
use tokio::time::{Duration, Instant as TokioInstant, sleep, timeout_at};

const RUNTIME_NAMESPACE: &str = "runtime";
const EVENT_QUEUE_CAPACITY: usize = 1024;
const EVENT_PERSIST_RETRIES: usize = 3;
/// Bounded compare-and-set retries for a compensating lifecycle write.
const LIFECYCLE_CAS_RETRIES: usize = 4;
const TOKEN_ACCUMULATOR_CAPACITY: usize = 64 * 1024;
const TOKEN_BATCH_BYTES: usize = 4 * 1024;
const TOKEN_BATCH_INTERVAL_MS: u64 = 16;
const MAX_INFLIGHT_ACTIONS: usize = 64;
const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RunAccepted {
    pub thread_id: String,
    pub request_id: String,
    pub run_id: String,
    pub trace_id: String,
    pub agent_id: String,
    pub snapshot_fingerprint: String,
    pub replay: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub status: RuntimeAgentStatus,
    pub model: String,
    pub active_runs: usize,
    pub archived: bool,
    pub created_at: String,
    pub last_active: String,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeAgentStatus {
    Running,
    Paused,
    Archived,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ShutdownStatus {
    pub phase: LifecyclePhase,
    pub active_leases: usize,
    pub active_runs: usize,
    pub recovery_required: usize,
}

#[derive(Debug, Error)]
pub enum RuntimeFacadeError {
    #[error(transparent)]
    Claw(#[from] ClawError),
    #[error(transparent)]
    Controller(#[from] RuntimeControllerError),
    #[error("runtime is not accepting new requests during {0:?}")]
    NotAccepting(LifecyclePhase),
    #[error("run '{0}' was not found")]
    RunNotFound(String),
    #[error("runtime is busy ({scope}: {active}/{limit})")]
    Busy {
        scope: String,
        limit: usize,
        active: usize,
    },
}

impl RuntimeFacadeError {
    /// Convert facade admission/lifecycle failures to the shared presentation
    /// error contract. In particular, Busy is explicitly retryable while no
    /// durable request has been created.
    #[must_use]
    pub fn runtime_error_info(&self) -> RuntimeErrorInfo {
        match self {
            Self::Busy {
                scope,
                limit,
                active,
            } => RuntimeErrorInfo {
                code: "busy".to_string(),
                message: format!("runtime is busy ({scope}: {active}/{limit})"),
                retryable: true,
                recovery_required: false,
                audit_reference: None,
            },
            Self::Claw(error) => RuntimeErrorInfo::from_error(error),
            Self::NotAccepting(phase) => RuntimeErrorInfo {
                code: "not_accepting".to_string(),
                message: format!("runtime is not accepting requests during {phase:?}"),
                retryable: true,
                recovery_required: false,
                audit_reference: None,
            },
            Self::RunNotFound(run_id) => RuntimeErrorInfo {
                code: "not_found".to_string(),
                message: format!("run '{run_id}' was not found"),
                retryable: false,
                recovery_required: false,
                audit_reference: None,
            },
            Self::Controller(error) => RuntimeErrorInfo {
                code: "controller".to_string(),
                message: error.to_string(),
                retryable: false,
                recovery_required: false,
                audit_reference: None,
            },
        }
    }
}

struct PendingEvent {
    state: RunLifecycleState,
    kind: RuntimeEventKind,
    ecc: Option<EccCycleProjection>,
    action_id: Option<String>,
}

struct QueuedEvent {
    event: PendingEvent,
    _pending: PendingEventGuard,
}

struct EventReceiver {
    rx: mpsc::Receiver<QueuedEvent>,
    control: Arc<RunControl>,
}

impl Drop for EventReceiver {
    fn drop(&mut self) {
        // A sender that reserved capacity before close can enqueue after the
        // final drain. Serialize the close with sends, including on task abort.
        let _gate = self
            .control
            .event_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.rx.close();
    }
}

struct PendingEventGuard {
    pending_events: Arc<AtomicU64>,
    flush_notify: Arc<Notify>,
    #[cfg(test)]
    site: u8,
}

/// Per-site live accounting counters. Lock-free on purpose: an `eprintln!`
/// here takes the stdout lock and closed the race window, so it measured
/// nothing. 0=delayed token marker, 1=send_event, 2=queue_token_marker,
/// 3=from_existing (synthetic failure marker), 4=fail_event_stream manual add.
#[cfg(test)]
static ACCT: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

impl PendingEventGuard {
    fn new(pending_events: Arc<AtomicU64>, flush_notify: Arc<Notify>, site: u8) -> Self {
        #[cfg(not(test))]
        let _ = site;
        pending_events.fetch_add(1, Ordering::AcqRel);
        #[cfg(test)]
        ACCT[site as usize].fetch_add(1, Ordering::AcqRel);
        Self {
            pending_events,
            flush_notify,
            #[cfg(test)]
            site,
        }
    }

    fn from_existing(pending_events: Arc<AtomicU64>, flush_notify: Arc<Notify>) -> Self {
        #[cfg(test)]
        ACCT[3].fetch_add(1, Ordering::AcqRel);
        Self {
            pending_events,
            flush_notify,
            #[cfg(test)]
            site: 3,
        }
    }
}

impl Drop for PendingEventGuard {
    fn drop(&mut self) {
        #[cfg(test)]
        ACCT[self.site as usize].fetch_sub(1, Ordering::AcqRel);
        self.pending_events.fetch_sub(1, Ordering::AcqRel);
        self.flush_notify.notify_waiters();
    }
}

#[cfg(test)]
struct EventWorkerMarkerHook {
    after_initial_drain: Notify,
    release_after_initial_drain: Notify,
}

struct RunControl {
    request: CommandRequest,
    run_id: String,
    trace_id: String,
    agent_id: String,
    _lease: RuntimeLease,
    agent: Arc<Mutex<Agent>>,
    event_tx: mpsc::Sender<QueuedEvent>,
    sequence: AtomicU64,
    cancelled: std::sync::atomic::AtomicBool,
    cancel_reason: Mutex<Option<String>>,
    provider_cancel: Option<watch::Sender<bool>>,
    snapshot: Mutex<RunSnapshot>,
    pending_events: Arc<AtomicU64>,
    flush_notify: Arc<Notify>,
    event_failed: std::sync::atomic::AtomicBool,
    event_compensation_failed: std::sync::atomic::AtomicBool,
    agent_compensation_failed: std::sync::atomic::AtomicBool,
    failure_pending: std::sync::atomic::AtomicBool,
    failure_reason: StdMutex<Option<String>>,
    failure_notify: Notify,
    worker_stop: std::sync::atomic::AtomicBool,
    worker_stop_notify: Notify,
    worker_done: Notify,
    worker_done_flag: std::sync::atomic::AtomicBool,
    agent_done: Notify,
    agent_done_flag: std::sync::atomic::AtomicBool,
    agent_abort: StdMutex<Option<tokio::task::AbortHandle>>,
    event_abort: StdMutex<Option<tokio::task::AbortHandle>>,
    token_accumulator: StdMutex<String>,
    token_batch_peak: Arc<AtomicUsize>,
    token_marker_pending: std::sync::atomic::AtomicBool,
    token_resync: std::sync::atomic::AtomicBool,
    event_gate: StdMutex<()>,
    lifecycle_gate: Mutex<()>,
    execution_active: std::sync::atomic::AtomicBool,
    terminal_claimed: std::sync::atomic::AtomicBool,
    lifecycle_handed_off: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    marker_test_hook: StdMutex<Option<Arc<EventWorkerMarkerHook>>>,
    /// Concrete tool semantics for actions currently inside the execution
    /// boundary. The map is bounded by the per-run tool-call budget so a
    /// malformed model response cannot create an unbounded side table.
    inflight_actions: StdMutex<BTreeMap<String, InflightAction>>,
    inflight_overflow: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Clone)]
struct InflightAction {
    action_id: String,
    tool_name: String,
    semantics: ToolSemantics,
}

impl RunControl {
    #[cfg(test)]
    fn install_marker_test_hook(&self, hook: Arc<EventWorkerMarkerHook>) {
        if let Ok(mut current) = self.marker_test_hook.lock() {
            *current = Some(hook);
        }
    }

    fn mark_inflight_action(&self, action: InflightAction) {
        if let Ok(mut actions) = self.inflight_actions.lock() {
            if actions.len() >= MAX_INFLIGHT_ACTIONS && !actions.contains_key(&action.action_id) {
                self.inflight_overflow.store(true, Ordering::Release);
                return;
            }
            actions.insert(action.action_id.clone(), action);
        } else {
            self.inflight_overflow.store(true, Ordering::Release);
        }
    }

    fn clear_inflight_action(&self, action_id: &str) {
        if let Ok(mut actions) = self.inflight_actions.lock() {
            actions.remove(action_id);
        }
    }

    fn clear_all_inflight_actions(&self) {
        if let Ok(mut actions) = self.inflight_actions.lock() {
            actions.clear();
        }
        self.inflight_overflow.store(false, Ordering::Release);
    }

    fn recovery_action_for_inflight(&self) -> Option<ActionSummary> {
        if self.inflight_overflow.load(Ordering::Acquire) {
            // No single tool call owns this action, so there is no graph run id
            // and no bare call id. `run_id` falls back to the request run id,
            // which is what `cancel_control` already targets when no pending
            // action exists; the graph not-found path stays fail-closed.
            return Some(ActionSummary {
                run_id: self.run_id.clone(),
                action_id: String::new(),
                tool_name: "inflight_action_overflow".to_string(),
                reason: "inflight tool semantics exceeded the bounded recovery table".to_string(),
            });
        }
        self.inflight_actions.lock().ok().and_then(|actions| {
            actions
                .values()
                .find(|action| !action.semantics.read_only && !action.semantics.idempotent)
                .map(|action| ActionSummary {
                    run_id: format!("agent:{}:tool:{}", self.trace_id, action.action_id),
                    action_id: action.action_id.clone(),
                    tool_name: action.tool_name.clone(),
                    reason: "non-idempotent tool may have produced an unknown side effect"
                        .to_string(),
                })
        })
    }
}

impl RunControl {
    fn send_event(self: &Arc<Self>, event: PendingEvent) -> bool {
        let _gate = match self.event_gate.lock() {
            Ok(gate) => gate,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.worker_stop.load(Ordering::Acquire) || self.event_failed.load(Ordering::Acquire) {
            return false;
        }
        if let RuntimeEventKind::Token { content } = event.kind {
            let mut schedule_flush = false;
            let mut flush_now = false;
            if let Ok(mut accumulator) = self.token_accumulator.lock() {
                let remaining = TOKEN_ACCUMULATOR_CAPACITY.saturating_sub(accumulator.len());
                if content.len() <= remaining {
                    accumulator.push_str(&content);
                } else {
                    let mut end = remaining.min(content.len());
                    while end > 0 && !content.is_char_boundary(end) {
                        end -= 1;
                    }
                    if end > 0 {
                        accumulator.push_str(&content[..end]);
                    }
                    self.token_resync.store(true, Ordering::Release);
                }
                self.token_batch_peak
                    .fetch_max(accumulator.len(), Ordering::AcqRel);
                flush_now = accumulator.len() >= TOKEN_BATCH_BYTES;
            }
            if !self.token_marker_pending.swap(true, Ordering::AcqRel) {
                schedule_flush = true;
            }
            drop(_gate);
            if flush_now {
                self.queue_token_marker(2);
            } else if schedule_flush {
                let control = Arc::downgrade(self);
                // The marker is only a volatile wake-up; a failed enqueue is
                // recoverable through the final snapshot and must not fail the
                // durable run.
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        sleep(Duration::from_millis(TOKEN_BATCH_INTERVAL_MS)).await;
                        if let Some(control) = control.upgrade() {
                            control.queue_token_marker(0);
                        }
                    });
                }
            }
            return true;
        }
        let queued = QueuedEvent {
            event,
            _pending: PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                1,
            ),
        };
        match self.event_tx.try_send(queued) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.fail_event_stream("runtime event queue capacity exceeded");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.fail_event_stream("runtime event worker closed unexpectedly");
                false
            }
        }
    }

    fn queue_token_marker(&self, site: u8) {
        let _gate = self
            .event_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.worker_stop.load(Ordering::Acquire) || self.event_failed.load(Ordering::Acquire) {
            return;
        }
        let marker = PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::Token {
                content: String::new(),
            },
            ecc: None,
            action_id: None,
        };
        let queued = QueuedEvent {
            event: marker,
            _pending: PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                site,
            ),
        };
        if self.event_tx.try_send(queued).is_err() {
            self.token_marker_pending.store(false, Ordering::Release);
            self.token_resync.store(true, Ordering::Release);
        }
    }

    fn fail_event_stream(&self, reason: &str) {
        if !self.event_failed.swap(true, Ordering::AcqRel) {
            if let Ok(mut failure_reason) = self.failure_reason.lock() {
                *failure_reason = Some(reason.to_string());
            }
            self.failure_pending.store(true, Ordering::Release);
            self.pending_events.fetch_add(1, Ordering::AcqRel);
            #[cfg(test)]
            ACCT[4].fetch_add(1, Ordering::AcqRel);
            self.failure_notify.notify_one();
            // A late sender can observe a closed channel after the event
            // worker's supervisor has already completed its handoff. In that
            // case no worker remains to consume the marker; claim it here so
            // the accounting cannot be stranded between the final supervisor
            // take and `worker_done_flag` publication.
            if self.worker_done_flag.load(Ordering::Acquire)
                || self.lifecycle_handed_off.load(Ordering::Acquire)
            {
                drop(self.take_failure_marker());
            }
        }
    }

    fn failure_reason(&self) -> String {
        self.failure_reason
            .lock()
            .ok()
            .and_then(|reason| reason.clone())
            .unwrap_or_else(|| "runtime event stream failed".to_string())
    }

    /// Take the single synthetic queue-failure marker, if one is pending.
    ///
    /// `fail_event_stream` accounts for this marker in `pending_events` even
    /// though it is not sent through the bounded channel. Both the event
    /// worker and its abort supervisor may race to consume it, so ownership is
    /// claimed with one atomic swap and represented by a guard. The guard's
    /// drop then decrements the accounting exactly once on either path.
    fn take_failure_marker(&self) -> Option<PendingEventGuard> {
        self.failure_pending.swap(false, Ordering::AcqRel).then(|| {
            PendingEventGuard::from_existing(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
            )
        })
    }
}

/// Who owns `RunSnapshot::pending_action` for one event.
///
/// `persist_runtime_event` used to assign this field from whatever the snapshot
/// happened to hold when the event was prepared, so a kind with no opinion about
/// recovery silently republished that read. An `EccUpdated` event queued after a
/// `RecoveryRequired` event therefore wrote the recovery action it had read
/// *before* the recovery action existed, leaving a durable
/// `recovery_required` row with no action identity -- a state no operator or
/// consumer can act on. Only the three kinds that mean something by a recovery
/// action may write it.
#[derive(Debug, Clone, PartialEq)]
enum PendingActionWrite {
    /// This kind has no intent for the field; the stored action stays as it is.
    Keep,
    /// This event publishes the action an operator has to act on.
    Set(ActionSummary),
    /// The action is retired because the run was cancelled.
    Clear,
}

/// Who owns `RunSnapshot::messages` for one event.
///
/// The agent worker owns the conversation: it writes the provider's full message
/// list straight into the snapshot once its call returns. An event worker that
/// persists the list it cloned before that write rolls the conversation back,
/// which erased tool calls and tool results from the run projection. Only the
/// terminal `Completed` event contributes, and it contributes one trailing
/// message rather than a replacement of the whole list.
#[derive(Debug, Clone, PartialEq)]
enum MessagesWrite {
    /// This kind has no intent for the field; the stored conversation stays.
    Keep,
    /// Append this trailing message unless it is already the last entry.
    Append(Message),
}

struct PreparedRuntimeEvent {
    runtime_event: RuntimeEvent,
    messages: MessagesWrite,
    pending_action: PendingActionWrite,
    ack_required: bool,
    recovery_required: bool,
    error: Option<RuntimeErrorInfo>,
    ecc: Option<EccCycleProjection>,
    snapshot_ecc: Option<EccCycleProjection>,
}

/// Resolve the lifecycle state an event is allowed to publish.
///
/// `state` is owned by the run lifecycle, not by whichever event the worker
/// happens to dequeue next, so two rules apply:
///
/// * `EccUpdated` owns the ECC cycle, not the run lifecycle. It carries no
///   action identity, so it may never *introduce* an operator-gated state: the
///   gated state is published by the `ConfirmationRequired`/`RecoveryRequired`
///   event that owns `pending_action`. An already-gated run keeps its state;
///   anything else stays in ordinary progress.
/// * A run gated at `RecoveryRequired` is never walked back to ordinary
///   progress. `RuntimeFacade::resume` accepts `WaitingConfirmation` only, so no
///   operator action leaves `RecoveryRequired` through `Accepted`/`Running`; the
///   only remaining producer of such an event is an agent iteration that started
///   before the gate (a stale ECC update, or a tool result from the iteration
///   `cancel_control` interrupted). Terminal states and `Cancelling` stay
///   reachable so `cancel` can still reconcile an uncertain run.
fn owned_lifecycle_state(
    current: RunLifecycleState,
    proposed: RunLifecycleState,
    kind: &RuntimeEventKind,
) -> RunLifecycleState {
    let proposed = match kind {
        RuntimeEventKind::EccUpdated { .. } if proposed.requires_operator() => {
            if current.requires_operator() {
                current
            } else {
                RunLifecycleState::Running
            }
        }
        _ => proposed,
    };
    if current == RunLifecycleState::RecoveryRequired
        && matches!(
            proposed,
            RunLifecycleState::Accepted | RunLifecycleState::Running
        )
    {
        return current;
    }
    proposed
}

enum EventWorkItem {
    Event(Box<QueuedEvent>),
    QueueFailure(String, PendingEventGuard),
}

struct ActiveRunGuard {
    control: Arc<RunControl>,
    _permit: OwnedSemaphorePermit,
    normal_exit: bool,
}

impl ActiveRunGuard {
    fn complete(&mut self) {
        self.normal_exit = true;
    }
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.control
            .execution_active
            .store(false, Ordering::Release);
        let _ = self.normal_exit;
    }
}

/// The single request and lifecycle boundary shared by every host surface.
pub struct RuntimeFacade {
    started_at: Instant,
    controller: Arc<RuntimeController>,
    services: Arc<RuntimeServices>,
    events: broadcast::Sender<RuntimeEvent>,
    controls: Arc<RwLock<HashMap<String, Arc<RunControl>>>>,
    phase: Arc<RwLock<LifecyclePhase>>,
    agents: Arc<RwLock<HashMap<String, AgentInfo>>>,
    /// Agent-local tool profiles.  A profile is copied into each new Agent
    /// lease; active runs keep their original immutable projection.
    tool_profiles: Arc<RwLock<HashMap<String, AgentToolProfile>>>,
    /// Admission gate shared by new/resumed runs and shutdown.
    run_admission_gate: RwLock<()>,
    run_slots: Arc<Semaphore>,
    run_capacity: usize,
    outstanding_capacity: usize,
    peak_run_used: AtomicUsize,
    outstanding_peak: AtomicUsize,
    rejected_total: AtomicU64,
    token_resync_total: AtomicU64,
    retention_deleted_total: AtomicU64,
    token_batch_peak: Arc<AtomicUsize>,
    /// Fixed-size claim shards prevent duplicate-request races without a
    /// keyed mutex map whose memory grows with request cardinality.
    request_claim_gates: [Mutex<()>; 64],
    /// Serializes the durable outstanding-count check with the subsequent
    /// permit/claim reservation so concurrent shards cannot exceed the limit.
    outstanding_gate: Mutex<()>,
    /// Serializes durable agent-state mutations with their in-memory
    /// projections, while new runs retain a shared read lease.
    agent_state_gate: RwLock<()>,
    pending_events: Arc<AtomicU64>,
    flush_notify: Arc<Notify>,
    shutdown_gate: Mutex<()>,
}

#[derive(Debug, Clone)]
pub struct ContextCompressionResult {
    pub messages: Vec<Message>,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub entries_removed: usize,
}

impl RuntimeFacade {
    #[must_use]
    pub fn new(controller: Arc<RuntimeController>, services: Arc<RuntimeServices>) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let pending_events = Arc::new(AtomicU64::new(0));
        let flush_notify = Arc::new(Notify::new());
        #[cfg(feature = "robot")]
        let snapshot_fingerprint = controller.current().fingerprint.clone();
        let run_capacity = controller.current().agent_config.max_concurrent_runs.max(1);
        let outstanding_capacity = controller
            .current()
            .config
            .runtime
            .max_outstanding_runs
            .max(1);
        let mut agents = HashMap::new();
        agents.insert(
            "default-agent".to_string(),
            AgentInfo {
                id: "default-agent".to_string(),
                name: "Default Agent".to_string(),
                status: RuntimeAgentStatus::Running,
                model: controller
                    .current()
                    .agent_config
                    .model
                    .clone()
                    .unwrap_or_default(),
                active_runs: 0,
                archived: false,
                created_at: chrono::Utc::now().to_rfc3339(),
                last_active: chrono::Utc::now().to_rfc3339(),
            },
        );
        let facade = Arc::new(Self {
            started_at: Instant::now(),
            controller,
            services,
            events,
            controls: Arc::new(RwLock::new(HashMap::new())),
            phase: Arc::new(RwLock::new(LifecyclePhase::Running)),
            agents: Arc::new(RwLock::new(agents)),
            tool_profiles: Arc::new(RwLock::new(HashMap::from([(
                "default-agent".to_string(),
                AgentToolProfile::all(),
            )]))),
            run_admission_gate: RwLock::new(()),
            run_capacity,
            outstanding_capacity,
            run_slots: Arc::new(Semaphore::new(run_capacity)),
            peak_run_used: AtomicUsize::new(0),
            outstanding_peak: AtomicUsize::new(0),
            rejected_total: AtomicU64::new(0),
            token_resync_total: AtomicU64::new(0),
            retention_deleted_total: AtomicU64::new(0),
            token_batch_peak: Arc::new(AtomicUsize::new(0)),
            request_claim_gates: std::array::from_fn(|_| Mutex::new(())),
            outstanding_gate: Mutex::new(()),
            agent_state_gate: RwLock::new(()),
            pending_events,
            flush_notify,
            shutdown_gate: Mutex::new(()),
        });
        #[cfg(feature = "robot")]
        facade
            .services
            .set_robot_safety_snapshot_fingerprint(&snapshot_fingerprint);
        facade
    }

    #[must_use]
    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    /// Return the live run-admission counters used by task projection and
    /// scheduler status. Capacity is fixed for this facade lifetime.
    #[must_use]
    pub fn run_capacity(&self) -> (usize, usize, usize, u64) {
        let available = self.run_slots.available_permits();
        (
            self.run_capacity,
            self.run_capacity.saturating_sub(available),
            available,
            self.rejected_total.load(Ordering::Acquire),
        )
    }

    #[must_use]
    pub fn outstanding_capacity(&self) -> usize {
        self.outstanding_capacity
    }

    /// Highest number of simultaneously held run permits observed by this
    /// facade lifetime. This is diagnostic evidence only; admission decisions
    /// continue to use the semaphore's live permit count.
    #[must_use]
    pub fn peak_run_usage(&self) -> usize {
        self.peak_run_used.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn peak_outstanding_usage(&self) -> usize {
        self.outstanding_peak.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn peak_token_batch_bytes(&self) -> usize {
        self.token_batch_peak.load(Ordering::Acquire)
    }

    fn try_acquire_run_slot(&self) -> Result<OwnedSemaphorePermit, RuntimeFacadeError> {
        match Arc::clone(&self.run_slots).try_acquire_owned() {
            Ok(permit) => {
                let active = self
                    .run_capacity
                    .saturating_sub(self.run_slots.available_permits());
                self.peak_run_used.fetch_max(active, Ordering::AcqRel);
                Ok(permit)
            }
            Err(_) => {
                let active = self
                    .run_capacity
                    .saturating_sub(self.run_slots.available_permits());
                self.rejected_total.fetch_add(1, Ordering::AcqRel);
                Err(RuntimeFacadeError::Busy {
                    scope: "runtime_runs".to_string(),
                    limit: self.run_capacity,
                    active,
                })
            }
        }
    }

    fn request_claim_gate(&self, thread_id: &str, request_id: &str) -> &Mutex<()> {
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in thread_id.bytes().chain([0u8]).chain(request_id.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        &self.request_claim_gates[(hash as usize) & 63]
    }

    #[must_use]
    pub fn controller(&self) -> &Arc<RuntimeController> {
        &self.controller
    }

    #[must_use]
    pub fn services(&self) -> &Arc<RuntimeServices> {
        &self.services
    }

    /// Read-only provider attempt counters; prompts, responses and secrets are
    /// intentionally never included.
    #[must_use]
    pub fn provider_diagnostics(&self) -> claw_api::ProviderDiagnostics {
        self.controller.current().provider.diagnostics()
    }

    /// Number of volatile token batches that overflowed and require snapshot
    /// resynchronization.
    #[must_use]
    pub fn token_resync_count(&self) -> u64 {
        self.token_resync_total.load(Ordering::Acquire)
    }

    /// Number of terminal request rows removed by retention maintenance.
    #[must_use]
    pub fn retention_deleted_count(&self) -> u64 {
        self.retention_deleted_total.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn projections(self: &Arc<Self>) -> crate::RuntimeProjectionService {
        crate::RuntimeProjectionService::new(Arc::clone(self))
    }

    /// Return the immutable snapshot used by new requests and projections.
    #[must_use]
    pub fn current_snapshot(&self) -> Arc<crate::RuntimeSnapshot> {
        self.controller.current()
    }

    /// Return the provider/model projection without exposing a presentation
    /// layer with a mutable provider handle.
    #[must_use]
    pub fn current_provider_name(&self) -> String {
        self.controller.current().provider.name().to_string()
    }

    /// Return the provider protocol capabilities as a runtime-owned
    /// projection.  Presentation layers must use this instead of inferring
    /// support from the model identifier.
    #[must_use]
    pub fn current_provider_capabilities(&self) -> claw_api::ProviderCapabilities {
        self.controller.current().provider.capabilities()
    }

    #[must_use]
    pub fn current_model(&self) -> String {
        self.controller
            .current()
            .agent_config
            .model
            .clone()
            .unwrap_or_default()
    }

    pub async fn available_models(&self) -> Result<Vec<String>, ClawError> {
        let snapshot = self.controller.current();
        let fallback = configured_custom_models(&snapshot.config);
        resolve_model_discovery(snapshot.provider.models().await, fallback)
    }

    /// Read bounded diagnostic logs through the same presentation boundary as
    /// every other runtime projection. Audit records are intentionally not
    /// returned by this method.
    pub async fn read_logs(
        &self,
        level: Option<String>,
        limit: usize,
    ) -> Result<Vec<RuntimeLogEntry>, RuntimeFacadeError> {
        self.services
            .read_logs(level, limit)
            .await
            .map_err(RuntimeFacadeError::Claw)
    }

    #[must_use]
    pub fn log_status(&self) -> RuntimeLogStatus {
        self.services.log_status()
    }

    pub fn recovery_status(&self) -> Result<RuntimeRecoveryStatus, RuntimeFacadeError> {
        self.services
            .recovery_status()
            .map_err(RuntimeFacadeError::Claw)
    }

    /// Return runtime-owned execution metrics for operational projections.
    pub async fn execution_metrics(&self) -> crate::KernelMetrics {
        self.services.kernel().metrics().await
    }

    pub async fn clear_memory(&self) -> Result<(), ClawError> {
        self.services.memory().clear().await
    }

    pub async fn memory_count(&self) -> Result<usize, ClawError> {
        self.services.memory().count().await
    }

    /// Search the durable memory store for presentation projections.
    pub async fn search_memory(
        &self,
        query: String,
        limit: usize,
    ) -> Result<Vec<claw_api::SearchResult>, ClawError> {
        self.services.memory().search(query, limit).await
    }

    /// Return durable session summaries for presentation projections.
    pub async fn list_sessions(&self) -> Result<Vec<crate::SessionSummary>, ClawError> {
        self.services.session_manager().list().await
    }

    /// Load one durable session for a presentation projection.
    pub async fn get_session(&self, session_id: &str) -> Result<Option<crate::Session>, ClawError> {
        self.services.session_manager().get(session_id).await
    }

    pub async fn create_session(&self, name: &str) -> Result<crate::Session, ClawError> {
        self.services.session_manager().create(name).await
    }

    pub async fn set_session_agent(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
    ) -> Result<(), ClawError> {
        self.services
            .session_manager()
            .set_agent_id(session_id, agent_id)
            .await
    }

    pub async fn save_session_messages(
        &self,
        session_id: &str,
        messages: &[Message],
    ) -> Result<(), ClawError> {
        self.services
            .session_manager()
            .save_messages(session_id, messages)
            .await
    }

    pub async fn toggle_session_pin(&self, session_id: &str) -> Result<bool, ClawError> {
        self.services.session_manager().toggle_pin(session_id).await
    }

    pub async fn add_session_tag(
        &self,
        session_id: &str,
        tag: &str,
    ) -> Result<Vec<String>, ClawError> {
        self.services
            .session_manager()
            .add_tag(session_id, tag)
            .await
    }

    pub async fn archive_session(&self, session_id: &str) -> Result<(), ClawError> {
        self.services.session_manager().archive(session_id).await
    }

    pub async fn session_count(&self) -> Result<usize, ClawError> {
        self.services.session_manager().count().await
    }

    pub async fn provider_available(&self) -> bool {
        self.controller.current().provider.is_available().await
    }

    /// Compress one durable thread using the same leased runtime snapshot as
    /// an active request, then persist the resulting messages atomically at
    /// the session boundary.
    pub async fn compress_session_to_fit(
        &self,
        session_id: &str,
    ) -> Result<ContextCompressionResult, RuntimeFacadeError> {
        let session = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::Claw(ClawError::NotFound(session_id.to_string())))?;
        let lease = self.controller.lease().await?;
        let agent_id = session.agent_id.as_deref().unwrap_or("default-agent");
        let mut agent = self.bind_agent_for(&lease, agent_id).await?;
        agent.replace_messages(session.messages);
        let before_messages = agent.messages();
        let before_tokens = crate::TokenEstimator::estimate_messages(&before_messages);
        let entries_removed = agent.compress_to_fit();
        let messages = agent.messages();
        let after_tokens = crate::TokenEstimator::estimate_messages(&messages);
        self.save_session_messages(session_id, &messages).await?;
        Ok(ContextCompressionResult {
            messages,
            before_tokens,
            after_tokens,
            entries_removed,
        })
    }

    /// Return the configured memory database path without exposing the mutable
    /// runtime configuration to presentation layers.
    #[must_use]
    pub fn memory_database_path(&self) -> std::path::PathBuf {
        self.services.config().memory.path.clone()
    }

    /// Validate and atomically activate a sparse configuration patch.
    pub async fn update_config(
        &self,
        patch: claw_config::ConfigPatch,
    ) -> Result<ConfigUpdateResult, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        let phase = *self.phase.read().await;
        if phase != LifecyclePhase::Running {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }
        if let Some(domain) = config_patch_risk(&patch) {
            let model = patch
                .agent
                .as_ref()
                .and_then(|agent| agent.model.clone())
                .ok_or_else(|| {
                    ClawError::Config("model governance candidate is missing".to_string())
                })?;
            let proposal = self
                .propose_model_change(model, "runtime-direct-call")
                .await?;
            return Err(ClawError::GovernanceApprovalRequired {
                proposal_id: proposal.proposal_id,
                domain,
                target: proposal.target,
            }
            .into());
        }
        let prepared = self.controller.prepare(patch).await?;
        Ok(self.controller.activate(prepared).await?)
    }

    pub async fn update_model(
        &self,
        model: String,
    ) -> Result<ConfigUpdateResult, RuntimeFacadeError> {
        let proposal = self
            .propose_model_change(model, "runtime-direct-call")
            .await?;
        Err(ClawError::GovernanceApprovalRequired {
            proposal_id: proposal.proposal_id,
            domain: proposal.domain,
            target: proposal.target,
        }
        .into())
    }

    /// List all durable governance proposals. The caller receives metadata and
    /// fingerprints only; candidate contents are never exposed by this API.
    pub async fn list_governance_proposals(
        &self,
    ) -> Result<Vec<GovernanceProposal>, RuntimeFacadeError> {
        Ok(self
            .services
            .session_manager()
            .list_governance_proposals(RUNTIME_NAMESPACE)
            .await?)
    }

    /// Create a proposal without activating the candidate.
    #[allow(clippy::too_many_arguments)]
    pub async fn propose_governance_change(
        &self,
        domain: GovernanceDomain,
        target: String,
        summary: String,
        before_fingerprint: String,
        after_fingerprint: String,
        requested_by: String,
    ) -> Result<GovernanceProposal, RuntimeFacadeError> {
        validate_governance_actor(&requested_by)?;
        validate_governance_target(domain, &target)?;
        let proposal = GovernanceProposal {
            proposal_id: format!("gov:{}", uuid::Uuid::new_v4()),
            domain,
            target,
            summary,
            before_fingerprint,
            after_fingerprint,
            requested_by,
            status: GovernanceStatus::Proposed,
            reviewer_id: None,
            audit_reference: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            decided_at: None,
            applied_at: None,
        };
        validate_proposal(&proposal)?;
        Ok(self
            .services
            .session_manager()
            .create_governance_proposal(RUNTIME_NAMESPACE, &proposal)
            .await?)
    }

    /// Record the only decision that can authorize a proposal. This method has
    /// no side effects beyond the governance ledger and audit reference.
    pub async fn review_governance_change(
        &self,
        proposal_id: &str,
        decision: GovernanceDecision,
        reviewer_id: &str,
    ) -> Result<GovernanceProposal, RuntimeFacadeError> {
        Ok(self
            .services
            .session_manager()
            .review_governance_proposal(RUNTIME_NAMESPACE, proposal_id, decision, reviewer_id)
            .await?)
    }

    /// Prepare a model proposal using the active immutable snapshot as its
    /// before-version. A proposal never stores the model's response content.
    pub async fn propose_model_change(
        &self,
        model: String,
        requested_by: &str,
    ) -> Result<GovernanceProposal, RuntimeFacadeError> {
        let model = model.trim().to_string();
        if model.is_empty() || model.len() > 256 {
            return Err(
                ClawError::Config("model identifier must contain 1-256 bytes".to_string()).into(),
            );
        }
        let before_fingerprint = self.current_snapshot().fingerprint.clone();
        let after_fingerprint = fingerprint_serializable(&model)?;
        self.propose_governance_change(
            GovernanceDomain::Model,
            "config.agent.model".to_string(),
            "Change the active model for new runtime leases".to_string(),
            before_fingerprint,
            after_fingerprint,
            requested_by.to_string(),
        )
        .await
    }

    /// Apply an approved model candidate only if both the runtime snapshot and
    /// candidate fingerprint still match the reviewed proposal.
    pub async fn apply_approved_model_change(
        &self,
        proposal_id: &str,
        model: String,
    ) -> Result<ConfigUpdateResult, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        let phase = *self.phase.read().await;
        if phase != LifecyclePhase::Running {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }
        let proposal = self
            .services
            .session_manager()
            .get_governance_proposal(RUNTIME_NAMESPACE, proposal_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::RunNotFound(proposal_id.to_string()))?;
        if proposal.domain != GovernanceDomain::Model || !proposal.is_approved() {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "model proposal is not approved".to_string(),
            }
            .into());
        }
        if self.current_snapshot().fingerprint != proposal.before_fingerprint {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "active runtime snapshot changed after review".to_string(),
            }
            .into());
        }
        let model = model.trim().to_string();
        if fingerprint_serializable(&model)? != proposal.after_fingerprint {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "model candidate fingerprint does not match".to_string(),
            }
            .into());
        }
        let prepared = self
            .controller
            .prepare(claw_config::ConfigPatch {
                agent: Some(claw_config::AgentConfigPatch {
                    model: Some(model),
                    stream: None,
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await?;
        let result = self.controller.activate(prepared).await?;
        self.services
            .session_manager()
            .mark_governance_applied(RUNTIME_NAMESPACE, proposal_id, &proposal.after_fingerprint)
            .await?;
        Ok(result)
    }

    /// Return the tool catalog owned by the same policy/audit kernel used by
    /// durable graph execution. Presentation layers must not construct a
    /// second kernel or registry for tool discovery.
    #[must_use]
    pub fn tool_catalog(&self) -> Vec<claw_tools::ToolDescriptor> {
        self.services.kernel().tool_catalog()
    }

    /// Return the agent-local tool profile used for future leases.
    pub async fn agent_tool_profile(
        &self,
        agent_id: &str,
    ) -> Result<AgentToolProfile, RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.read().await;
        self.agent_tool_profile_unlocked(agent_id).await
    }

    async fn agent_tool_profile_unlocked(
        &self,
        agent_id: &str,
    ) -> Result<AgentToolProfile, RuntimeFacadeError> {
        if !self.agents.read().await.contains_key(agent_id) {
            return Err(RuntimeFacadeError::Claw(ClawError::NotFound(
                agent_id.to_string(),
            )));
        }
        Ok(self
            .tool_profiles
            .read()
            .await
            .get(agent_id)
            .cloned()
            .unwrap_or_else(AgentToolProfile::all))
    }

    /// Validate and install a profile for future requests of one agent.
    ///
    /// Existing runs retain their captured tool projection.  The profile is
    /// checked against the host-owned catalog and cannot claim or alter any
    /// protected runtime component.
    pub async fn set_agent_tool_profile(
        &self,
        agent_id: &str,
        profile: AgentToolProfile,
    ) -> Result<AgentToolProfile, RuntimeFacadeError> {
        let proposal = self
            .propose_agent_tool_profile(agent_id, profile, "runtime-direct-call")
            .await?;
        Err(ClawError::GovernanceApprovalRequired {
            proposal_id: proposal.proposal_id,
            domain: proposal.domain,
            target: proposal.target,
        }
        .into())
    }

    pub async fn propose_agent_tool_profile(
        &self,
        agent_id: &str,
        profile: AgentToolProfile,
        requested_by: &str,
    ) -> Result<GovernanceProposal, RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.read().await;
        if !self.agents.read().await.contains_key(agent_id) {
            return Err(RuntimeFacadeError::Claw(ClawError::NotFound(
                agent_id.to_string(),
            )));
        }
        profile
            .resolve(&self.services.kernel().tool_catalog())
            .map_err(|error| {
                RuntimeFacadeError::Claw(ClawError::PermissionDenied(error.to_string()))
            })?;
        let current = self.agent_tool_profile_unlocked(agent_id).await?;
        let domain = if profile.plugins != current.plugins {
            GovernanceDomain::Plugin
        } else {
            GovernanceDomain::Permission
        };
        self.propose_governance_change(
            domain,
            format!("agent:{agent_id}/tool-profile"),
            "Change the visible tool and plugin profile for new agent leases".to_string(),
            fingerprint_serializable(&current)?,
            fingerprint_serializable(&profile)?,
            requested_by.to_string(),
        )
        .await
    }

    pub async fn apply_approved_agent_tool_profile(
        &self,
        proposal_id: &str,
        agent_id: &str,
        profile: AgentToolProfile,
    ) -> Result<AgentToolProfile, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        let phase = *self.phase.read().await;
        if phase != LifecyclePhase::Running {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }
        let _agent_state = self.agent_state_gate.write().await;
        let proposal = self
            .services
            .session_manager()
            .get_governance_proposal(RUNTIME_NAMESPACE, proposal_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::RunNotFound(proposal_id.to_string()))?;
        if !matches!(
            proposal.domain,
            GovernanceDomain::Permission | GovernanceDomain::Plugin
        ) || !proposal.is_approved()
            || proposal.target != format!("agent:{agent_id}/tool-profile")
        {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "tool profile proposal is not approved for this agent".to_string(),
            }
            .into());
        }
        let current = self.agent_tool_profile_unlocked(agent_id).await?;
        if fingerprint_serializable(&current)? != proposal.before_fingerprint
            || fingerprint_serializable(&profile)? != proposal.after_fingerprint
        {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "tool profile changed after review".to_string(),
            }
            .into());
        }
        profile
            .resolve(&self.services.kernel().tool_catalog())
            .map_err(|error| {
                RuntimeFacadeError::Claw(ClawError::PermissionDenied(error.to_string()))
            })?;
        self.services
            .session_manager()
            .update_agent_tool_profile(agent_id, &profile)
            .await?;
        self.tool_profiles
            .write()
            .await
            .insert(agent_id.to_string(), profile.clone());
        self.services
            .session_manager()
            .mark_governance_applied(RUNTIME_NAMESPACE, proposal_id, &proposal.after_fingerprint)
            .await?;
        Ok(profile)
    }

    /// Return the host catalog filtered through an agent's profile.
    pub async fn tool_catalog_for_agent(
        &self,
        agent_id: &str,
    ) -> Result<Vec<claw_tools::ToolDescriptor>, RuntimeFacadeError> {
        let profile = self.agent_tool_profile(agent_id).await?;
        let catalog = self.services.kernel().tool_catalog();
        let resolved = profile.resolve(&catalog).map_err(|error| {
            RuntimeFacadeError::Claw(ClawError::PermissionDenied(error.to_string()))
        })?;
        Ok(catalog
            .into_iter()
            .filter(|descriptor| resolved.exposes(&descriptor.name))
            .collect())
    }

    /// Evaluate a tool invocation through the runtime-owned policy gate.
    #[must_use]
    pub fn tool_policy(&self, name: &str, arguments: &serde_json::Value) -> PolicyDecision {
        self.services.kernel().policy_decision(name, arguments)
    }

    /// Return a tool schema through the runtime-owned registry.
    #[must_use]
    pub fn tool_schema(&self, name: &str) -> Option<serde_json::Value> {
        self.services
            .kernel()
            .get_tool(name)
            .map(|tool| tool.parameters())
    }

    /// Start one durable tool action through GraphRunner. Confirmation and
    /// cancellation are completed with [`Self::resume_tool`] and
    /// [`Self::cancel_tool`] using the same run ID.
    pub async fn dispatch_tool(
        &self,
        run_id: String,
        thread_id: String,
        goal: String,
        action: Action,
    ) -> crate::GraphOutcome {
        self.services
            .graph_runner()
            .command(crate::GraphCommand::StartWithSnapshot {
                run_id,
                thread_id,
                goal,
                action,
                snapshot_fingerprint: self.current_snapshot().fingerprint.clone(),
            })
            .await
    }

    /// Start a tool action on behalf of one Agent profile.
    ///
    /// This is the presentation-safe variant for agent-facing tool surfaces.
    /// It applies the profile before GraphRunner so a hidden/disabled tool
    /// cannot be reached by manually crafting an IPC request.
    pub async fn dispatch_tool_for_agent(
        &self,
        agent_id: &str,
        run_id: String,
        thread_id: String,
        goal: String,
        action: Action,
    ) -> crate::GraphOutcome {
        let profile = match self.agent_tool_profile(agent_id).await {
            Ok(profile) => profile,
            Err(error) => return crate::GraphOutcome::Failed(error.to_string()),
        };
        let catalog = self.services.kernel().tool_catalog();
        match profile.resolve(&catalog) {
            Ok(resolved) if resolved.exposes(&action.name) => {
                self.dispatch_tool(run_id, thread_id, goal, action).await
            }
            Ok(_) => crate::GraphOutcome::Failed(format!(
                "tool '{}' is disabled by agent profile '{}'",
                action.name, profile.id
            )),
            Err(error) => crate::GraphOutcome::Failed(error.to_string()),
        }
    }

    /// Resume the original durable tool action after trusted confirmation.
    pub async fn resume_tool(&self, run_id: String, approved: bool) -> crate::GraphOutcome {
        self.services
            .graph_runner()
            .command(crate::GraphCommand::Resume { run_id, approved })
            .await
    }

    /// Cancel the original durable tool action without creating a new run.
    pub async fn cancel_tool(&self, run_id: String, reason: String) -> crate::GraphOutcome {
        self.services
            .graph_runner()
            .command(crate::GraphCommand::Cancel { run_id, reason })
            .await
    }

    /// Record a rejected tool confirmation on the shared audit chain.
    pub fn record_tool_confirmation_rejected(
        &self,
        trace_id: &str,
        goal: &str,
        action: Action,
        reason: &str,
    ) -> Result<(), ClawError> {
        self.services
            .kernel()
            .confirmation_rejected(&ExecutionRequest::new(trace_id, goal, action), reason)
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        self.events.subscribe()
    }

    /// Reconcile the in-memory projection with the durable agent registry at
    /// host startup. Existing agents remain intact; the default identity is
    /// created only when the database has no such record.
    pub async fn initialize(&self) -> Result<(), RuntimeFacadeError> {
        let snapshot = self.controller.current();
        let model = snapshot.agent_config.model.clone().unwrap_or_default();
        self.services
            .session_manager()
            .ensure_agent("default-agent", "Default Agent", &model)
            .await?;
        let retention = snapshot.config.runtime.clone();
        let deleted = self
            .services
            .session_manager()
            .maintain_runtime_retention(
                RUNTIME_NAMESPACE,
                retention.terminal_retention_days,
                retention.max_terminal_requests,
            )
            .await?;
        self.retention_deleted_total
            .fetch_add(u64::try_from(deleted).unwrap_or(u64::MAX), Ordering::AcqRel);
        self.sync_agents_from_store().await
    }

    pub async fn start(
        self: &Arc<Self>,
        request: CommandRequest,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        let _agent_state = self.agent_state_gate.read().await;
        request.validate()?;
        let phase = *self.phase.read().await;
        if phase != LifecyclePhase::Running {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }

        let _claim_gate = self
            .request_claim_gate(&request.thread_id, &request.request_id)
            .lock()
            .await;
        // Idempotent replay is checked before admission so a duplicate request
        // remains observable even while the runtime is saturated or the agent
        // has since been deactivated.  It also intentionally precedes session
        // lookup: the durable request row is the source of truth for a replay,
        // so a temporarily unavailable presentation session must not turn an
        // existing run into a false NotFound error.
        if let Some(record) = self
            .services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
            .await?
        {
            if !crate::session::request_payload_matches(
                &record,
                &request.user_message,
                &request.input_parts,
            ) {
                return Err(RuntimeFacadeError::Claw(ClawError::IdempotencyConflict {
                    thread_id: request.thread_id.clone(),
                    request_id: request.request_id.clone(),
                }));
            }
            return Ok(RunAccepted {
                thread_id: record.thread_id,
                request_id: record.request_id,
                run_id: record.run_id,
                trace_id: record.trace_id,
                agent_id: record.agent_id,
                snapshot_fingerprint: record.snapshot_fingerprint,
                replay: true,
            });
        }
        let session = self
            .services
            .session_manager()
            .get(&request.thread_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(request.thread_id.clone()))?;
        let agent_id = request
            .agent_id
            .clone()
            .or(session.agent_id.clone())
            .unwrap_or_else(|| "default-agent".to_string());
        self.ensure_agent_active_unlocked(&agent_id).await?;
        let trace_id = uuid::Uuid::new_v4().to_string();
        let run_id = format!("agent:{trace_id}");
        let tool_profile = self.agent_tool_profile_unlocked(&agent_id).await?;
        let identity = crate::RequestIdentity {
            namespace: RUNTIME_NAMESPACE,
            thread_id: &request.thread_id,
            request_id: &request.request_id,
            trace_id: &trace_id,
            snapshot_fingerprint: &request.snapshot_fingerprint,
        };
        // Validate the immutable lease/profile/input before claiming a durable
        // request. This keeps all post-claim failures on a compensating path.
        let lease = self.controller.lease_for(&request.snapshot_fingerprint)?;
        let mut agent = lease
            .bind_agent()?
            .with_tool_profile(tool_profile.clone())?
            .with_input_parts(request.input_parts.clone())?;
        agent.replace_messages(session.messages);

        let outstanding_gate = self.outstanding_gate.lock().await;
        let outstanding_limit = self.outstanding_capacity;
        let retained_controls = self.controls.read().await.len();
        if retained_controls >= outstanding_limit {
            self.rejected_total.fetch_add(1, Ordering::AcqRel);
            return Err(RuntimeFacadeError::Busy {
                scope: "runtime_controls".to_string(),
                limit: outstanding_limit,
                active: retained_controls,
            });
        }
        let outstanding = self
            .services
            .session_manager()
            .count_outstanding_requests(RUNTIME_NAMESPACE)
            .await?;
        if outstanding >= outstanding_limit {
            self.rejected_total.fetch_add(1, Ordering::AcqRel);
            return Err(RuntimeFacadeError::Busy {
                scope: "runtime_outstanding".to_string(),
                limit: outstanding_limit,
                active: outstanding,
            });
        }
        self.outstanding_peak
            .fetch_max(outstanding.saturating_add(1), Ordering::AcqRel);
        let permit = self.try_acquire_run_slot()?;
        let start = self
            .services
            .session_manager()
            .begin_request_with_agent_and_profile_and_input_bounded(
                identity,
                &request.user_message,
                &agent_id,
                &run_id,
                &tool_profile,
                &request.input_parts,
                Some(outstanding_limit),
            )
            .await?;
        let _created_record = match start {
            crate::RequestStart::Existing(record) => {
                return Ok(RunAccepted {
                    thread_id: record.thread_id,
                    request_id: record.request_id,
                    run_id: if record.run_id.is_empty() {
                        run_id
                    } else {
                        record.run_id
                    },
                    trace_id: record.trace_id,
                    agent_id: record.agent_id,
                    snapshot_fingerprint: record.snapshot_fingerprint,
                    replay: true,
                });
            }
            crate::RequestStart::Created(record) => record,
        };

        let provider_cancel = agent.provider_cancel_signal();
        let agent = Arc::new(Mutex::new(agent));
        let snapshot = RunSnapshot {
            thread_id: request.thread_id.clone(),
            request_id: request.request_id.clone(),
            run_id: run_id.clone(),
            trace_id: trace_id.clone(),
            agent_id: agent_id.clone(),
            snapshot_fingerprint: request.snapshot_fingerprint.clone(),
            state: RunLifecycleState::Accepted,
            sequence: 0,
            messages: Vec::new(),
            pending_action: None,
            error: None,
            recovery_required: false,
            ack_required: false,
            ecc: None,
            started_at: Some(chrono::Utc::now().to_rfc3339()),
            updated_at: Some(chrono::Utc::now().to_rfc3339()),
        };
        let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let control = Arc::new(RunControl {
            request,
            run_id: run_id.clone(),
            trace_id,
            agent_id,
            _lease: lease,
            agent,
            event_tx,
            sequence: AtomicU64::new(0),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            cancel_reason: Mutex::new(None),
            provider_cancel,
            snapshot: Mutex::new(snapshot),
            pending_events: Arc::clone(&self.pending_events),
            flush_notify: Arc::clone(&self.flush_notify),
            event_failed: std::sync::atomic::AtomicBool::new(false),
            event_compensation_failed: std::sync::atomic::AtomicBool::new(false),
            agent_compensation_failed: std::sync::atomic::AtomicBool::new(false),
            failure_pending: std::sync::atomic::AtomicBool::new(false),
            failure_reason: StdMutex::new(None),
            failure_notify: Notify::new(),
            worker_stop: std::sync::atomic::AtomicBool::new(false),
            worker_stop_notify: Notify::new(),
            worker_done: Notify::new(),
            worker_done_flag: std::sync::atomic::AtomicBool::new(false),
            agent_done: Notify::new(),
            agent_done_flag: std::sync::atomic::AtomicBool::new(false),
            agent_abort: StdMutex::new(None),
            event_abort: StdMutex::new(None),
            token_accumulator: StdMutex::new(String::new()),
            token_batch_peak: Arc::clone(&self.token_batch_peak),
            token_marker_pending: std::sync::atomic::AtomicBool::new(false),
            token_resync: std::sync::atomic::AtomicBool::new(false),
            event_gate: StdMutex::new(()),
            lifecycle_gate: Mutex::new(()),
            execution_active: std::sync::atomic::AtomicBool::new(false),
            terminal_claimed: std::sync::atomic::AtomicBool::new(false),
            lifecycle_handed_off: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            marker_test_hook: StdMutex::new(None),
            inflight_actions: StdMutex::new(BTreeMap::new()),
            inflight_overflow: std::sync::atomic::AtomicBool::new(false),
        });
        self.controls
            .write()
            .await
            .insert(run_id.clone(), Arc::clone(&control));
        drop(outstanding_gate);
        drop(_claim_gate);
        self.spawn_event_worker(Arc::clone(&control), event_rx);
        let _ = control.send_event(PendingEvent {
            state: RunLifecycleState::Accepted,
            kind: RuntimeEventKind::Accepted,
            ecc: None,
            action_id: None,
        });
        if !self.spawn_agent_run(Arc::clone(&control), permit) {
            let error = ClawError::Execution("agent worker spawn was rejected".to_string());
            // Drain/drop the Accepted event before compensating the durable
            // claim.  Otherwise that already queued event could be persisted
            // after this update and reopen the request as Accepted.
            control.terminal_claimed.store(true, Ordering::Release);
            if !self.stop_control_worker_and_wait(&control).await {
                self.remove_control(&control).await;
                return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                    "agent worker spawn cleanup timed out".to_string(),
                )));
            }
            if let Err(cleanup_error) = self
                .services
                .session_manager()
                .mark_request_failed(RUNTIME_NAMESPACE, &control.request, "worker spawn rejected")
                .await
            {
                self.remove_control(&control).await;
                return Err(RuntimeFacadeError::Claw(cleanup_error));
            }
            self.remove_control(&control).await;
            return Err(RuntimeFacadeError::Claw(error));
        }
        Ok(RunAccepted {
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            run_id,
            trace_id: control.trace_id.clone(),
            agent_id: control.agent_id.clone(),
            snapshot_fingerprint: control.request.snapshot_fingerprint.clone(),
            replay: false,
        })
    }

    pub async fn resume(
        self: &Arc<Self>,
        run_id: &str,
        approved: bool,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        let _agent_state = self.agent_state_gate.read().await;
        let phase = *self.phase.read().await;
        if phase != LifecyclePhase::Running {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }
        let control = if let Some(control) = self.controls.read().await.get(run_id).cloned() {
            control
        } else {
            let record = self
                .services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, run_id)
                .await?
                .ok_or_else(|| RuntimeFacadeError::RunNotFound(run_id.to_string()))?;
            if record.lifecycle_state != RunLifecycleState::WaitingConfirmation {
                return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                    "run '{run_id}' is not waiting for confirmation"
                ))));
            }
            self.attach_durable_control(record).await?
        };
        let _lifecycle_gate = control.lifecycle_gate.lock().await;
        if control.terminal_claimed.load(Ordering::Acquire) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already terminal"
            ))));
        }
        let (state, durable_run_id) = {
            let snapshot = control.snapshot.lock().await;
            (
                snapshot.state,
                // `ActionSummary::run_id` is already the durable graph run id.
                snapshot
                    .pending_action
                    .as_ref()
                    .map(|action| action.run_id.clone())
                    .unwrap_or_else(|| run_id.to_string()),
            )
        };
        if state != RunLifecycleState::WaitingConfirmation {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is not waiting for confirmation"
            ))));
        }
        if control.cancelled.load(Ordering::Acquire) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already being cancelled"
            ))));
        }
        if !approved {
            self.cancel_control(&control, "confirmation rejected")
                .await?;
            return Ok(RunAccepted {
                thread_id: control.request.thread_id.clone(),
                request_id: control.request.request_id.clone(),
                run_id: control.run_id.clone(),
                trace_id: control.trace_id.clone(),
                agent_id: control.agent_id.clone(),
                snapshot_fingerprint: control.request.snapshot_fingerprint.clone(),
                replay: true,
            });
        }
        if control.execution_active.load(Ordering::Acquire) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already being resumed"
            ))));
        }
        // Reacquire the run slot before resolving the graph confirmation: the
        // approval path may execute the durable tool immediately.
        let permit = self.try_acquire_run_slot()?;
        let agent = Arc::clone(&control.agent);
        if let Err(error) = agent
            .lock()
            .await
            .resolve_tool_confirmation(&durable_run_id, true)
            .await
        {
            drop(permit);
            return Err(error.into());
        }
        if !self.spawn_agent_run(control.clone(), permit) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already being resumed"
            ))));
        }
        Ok(RunAccepted {
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            run_id: control.run_id.clone(),
            trace_id: control.trace_id.clone(),
            agent_id: control.agent_id.clone(),
            snapshot_fingerprint: control.request.snapshot_fingerprint.clone(),
            replay: false,
        })
    }

    pub async fn cancel(
        self: &Arc<Self>,
        run_id: &str,
        reason: &str,
    ) -> Result<(), RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.read().await;
        let control = if let Some(control) = self.controls.read().await.get(run_id).cloned() {
            control
        } else {
            let record = self
                .services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, run_id)
                .await?
                .ok_or_else(|| RuntimeFacadeError::RunNotFound(run_id.to_string()))?;
            if is_terminal(record.lifecycle_state) {
                return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                    "run '{run_id}' is already terminal"
                ))));
            }
            self.attach_durable_control(record).await?
        };
        let _lifecycle_gate = control.lifecycle_gate.lock().await;
        if control.terminal_claimed.load(Ordering::Acquire) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already terminal"
            ))));
        }
        self.cancel_control(&control, reason).await
    }

    async fn cancel_control(
        &self,
        control: &Arc<RunControl>,
        reason: &str,
    ) -> Result<(), RuntimeFacadeError> {
        let run_id = &control.run_id;
        if control.terminal_claimed.load(Ordering::Acquire) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already terminal"
            ))));
        }
        let (state, durable_run_id) = {
            let snapshot = control.snapshot.lock().await;
            (
                snapshot.state,
                // `ActionSummary::run_id` is already the durable graph run id
                // (`agent:{trace}:tool:{call}`). Re-wrapping it here produced
                // `agent:{trace}:tool:agent:{trace}:tool:{call}`, which the
                // graph runner can never find, so a rejected or cancelled
                // confirmation stayed parked in `AwaitConfirmation` forever.
                snapshot
                    .pending_action
                    .as_ref()
                    .map(|action| action.run_id.clone())
                    .unwrap_or_else(|| run_id.clone()),
            )
        };
        if is_terminal(state) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already terminal"
            ))));
        }
        if control.cancelled.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        *control.cancel_reason.lock().await = Some(reason.to_string());
        let _ = control.send_event(PendingEvent {
            state: RunLifecycleState::Cancelling,
            kind: RuntimeEventKind::Cancelled {
                reason: format!("cancellation requested: {reason}"),
            },
            ecc: None,
            action_id: None,
        });
        if let Some(sender) = &control.provider_cancel {
            sender.send_replace(true);
        }
        let outcome = self
            .services
            .graph_runner()
            .command(crate::GraphCommand::Cancel {
                run_id: durable_run_id.clone(),
                reason: reason.to_string(),
            })
            .await;
        match outcome {
            crate::GraphOutcome::Cancelled => {
                let _ = control.send_event(PendingEvent {
                    state: RunLifecycleState::Cancelled,
                    kind: RuntimeEventKind::Cancelled {
                        reason: reason.to_string(),
                    },
                    ecc: None,
                    action_id: None,
                });
                Ok(())
            }
            crate::GraphOutcome::Failed(message) if message.contains("not found") => {
                // Provider-only runs do not have a GraphRunner checkpoint.
                // Their live task publishes the terminal cancellation after
                // its provider call returns.  A reconstructed control has no
                // such task, however; finish that durable request here so a
                // restart followed by shutdown/cancel cannot leave Accepted
                // or Running forever.
                let has_agent_worker = control
                    .agent_abort
                    .lock()
                    .map(|abort| abort.is_some())
                    .unwrap_or(true);
                if !control.execution_active.load(Ordering::Acquire) && !has_agent_worker {
                    control.terminal_claimed.store(true, Ordering::Release);
                    let pending = if reason.contains("runtime shutdown") {
                        let error = RuntimeErrorInfo::from_error(&ClawError::Execution(
                            "shutdown_timeout".to_string(),
                        ));
                        PendingEvent {
                            state: RunLifecycleState::Failed,
                            kind: RuntimeEventKind::Failed { error },
                            ecc: None,
                            action_id: None,
                        }
                    } else {
                        PendingEvent {
                            state: RunLifecycleState::Cancelled,
                            kind: RuntimeEventKind::Cancelled {
                                reason: reason.to_string(),
                            },
                            ecc: None,
                            action_id: None,
                        }
                    };
                    if !control.send_event(pending) {
                        return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                            "durable cancellation event could not be queued".to_string(),
                        )));
                    }
                }
                Ok(())
            }
            crate::GraphOutcome::Completed(_) | crate::GraphOutcome::Failed(_) => {
                let error =
                    ClawError::Execution(format!("durable cancellation failed for run '{run_id}'"));
                let _ = control.send_event(PendingEvent {
                    state: RunLifecycleState::Failed,
                    kind: RuntimeEventKind::Failed {
                        error: RuntimeErrorInfo::from_error(&error),
                    },
                    ecc: None,
                    action_id: None,
                });
                Err(RuntimeFacadeError::Claw(error))
            }
            crate::GraphOutcome::Interrupted(_) | crate::GraphOutcome::Recovered(_) => {
                let _ = control.send_event(PendingEvent {
                    state: RunLifecycleState::RecoveryRequired,
                    kind: RuntimeEventKind::RecoveryRequired {
                        action_id: durable_run_id.clone(),
                        tool_name: "runtime_cancel".to_string(),
                    },
                    ecc: None,
                    action_id: Some(durable_run_id.clone()),
                });
                Err(RuntimeFacadeError::Claw(ClawError::RecoveryRequired {
                    trace_id: control.trace_id.clone(),
                    run_id: durable_run_id.clone(),
                    action_id: durable_run_id,
                    tool_name: "runtime_cancel".to_string(),
                }))
            }
        }
    }

    /// Rebuild an in-memory control for an active durable run after a host
    /// restart. This never calls the provider; it only restores the exact
    /// snapshot, Agent conversation and durable graph identity needed for a
    /// subsequent resume or cancel.
    async fn attach_durable_control(
        self: &Arc<Self>,
        mut record: crate::RequestRecord,
    ) -> Result<Arc<RunControl>, RuntimeFacadeError> {
        if let Some(control) = self.controls.read().await.get(&record.run_id).cloned() {
            return Ok(control);
        }
        record.ecc = self
            .services
            .session_manager()
            .get_ecc_cycle(RUNTIME_NAMESPACE, &record.run_id)
            .await?;
        self.ensure_agent_active_unlocked(&record.agent_id).await?;
        let lease = self.controller.lease_for(&record.snapshot_fingerprint)?;
        let session = self
            .services
            .session_manager()
            .get(&record.thread_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(record.thread_id.clone()))?;
        let mut agent = lease
            .bind_agent()?
            .with_tool_profile(record.tool_profile.clone())?
            .with_input_parts(record.input_parts.clone())?;
        agent.replace_messages(session.messages);
        let provider_cancel = agent.provider_cancel_signal();
        let agent = Arc::new(Mutex::new(agent));
        let snapshot = record_to_snapshot(record.clone());
        let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let control = Arc::new(RunControl {
            request: CommandRequest {
                thread_id: record.thread_id.clone(),
                request_id: record.request_id.clone(),
                user_message: record.user_message.clone(),
                snapshot_fingerprint: record.snapshot_fingerprint.clone(),
                agent_id: Some(record.agent_id.clone()),
                input_parts: record.input_parts.clone(),
            },
            run_id: record.run_id.clone(),
            trace_id: record.trace_id.clone(),
            agent_id: record.agent_id,
            _lease: lease,
            agent,
            event_tx,
            sequence: AtomicU64::new(snapshot.sequence),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            cancel_reason: Mutex::new(None),
            provider_cancel,
            snapshot: Mutex::new(snapshot),
            pending_events: Arc::clone(&self.pending_events),
            flush_notify: Arc::clone(&self.flush_notify),
            event_failed: std::sync::atomic::AtomicBool::new(false),
            event_compensation_failed: std::sync::atomic::AtomicBool::new(false),
            agent_compensation_failed: std::sync::atomic::AtomicBool::new(false),
            failure_pending: std::sync::atomic::AtomicBool::new(false),
            failure_reason: StdMutex::new(None),
            failure_notify: Notify::new(),
            worker_stop: std::sync::atomic::AtomicBool::new(false),
            worker_stop_notify: Notify::new(),
            worker_done: Notify::new(),
            worker_done_flag: std::sync::atomic::AtomicBool::new(false),
            agent_done: Notify::new(),
            // A reconstructed WaitingConfirmation/RecoveryRequired control
            // has no agent worker until an explicit resume. Mark that side
            // complete so shutdown does not wait on a handle that can never
            // exist.
            agent_done_flag: std::sync::atomic::AtomicBool::new(true),
            agent_abort: StdMutex::new(None),
            event_abort: StdMutex::new(None),
            token_accumulator: StdMutex::new(String::new()),
            token_batch_peak: Arc::clone(&self.token_batch_peak),
            token_marker_pending: std::sync::atomic::AtomicBool::new(false),
            token_resync: std::sync::atomic::AtomicBool::new(false),
            event_gate: StdMutex::new(()),
            lifecycle_gate: Mutex::new(()),
            execution_active: std::sync::atomic::AtomicBool::new(false),
            terminal_claimed: std::sync::atomic::AtomicBool::new(false),
            lifecycle_handed_off: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            marker_test_hook: StdMutex::new(None),
            inflight_actions: StdMutex::new(BTreeMap::new()),
            inflight_overflow: std::sync::atomic::AtomicBool::new(false),
        });
        let mut controls = self.controls.write().await;
        if let Some(existing) = controls.get(&control.run_id).cloned() {
            return Ok(existing);
        }
        controls.insert(control.run_id.clone(), Arc::clone(&control));
        drop(controls);
        self.spawn_event_worker(Arc::clone(&control), event_rx);
        Ok(control)
    }

    pub async fn acknowledge(&self, run_id: &str) -> Result<(), RuntimeFacadeError> {
        // Completion and AckRequired are separate durable events. Wait until
        // the event worker has committed the complete terminal sequence before
        // advancing the request ledger, otherwise a late AckRequired event
        // could reopen an already acknowledged run.
        if !self.flush_pending_events().await {
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                "runtime event flush timed out before acknowledgement".to_string(),
            )));
        }
        let snapshot = if let Some(control) = self.controls.read().await.get(run_id).cloned() {
            control.snapshot.lock().await.clone()
        } else {
            self.services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, run_id)
                .await?
                .map(record_to_snapshot)
                .ok_or_else(|| RuntimeFacadeError::RunNotFound(run_id.to_string()))?
        };
        if !matches!(
            snapshot.state,
            RunLifecycleState::CompletedPendingAck | RunLifecycleState::Completed
        ) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is not awaiting acknowledgment"
            ))));
        }
        self.services
            .session_manager()
            .update_request_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: &snapshot.thread_id,
                request_id: &snapshot.request_id,
                lifecycle_state: RunLifecycleState::Completed,
                sequence: snapshot.sequence,
                messages: &snapshot.messages,
                ack_required: false,
                recovery_action: None,
            })
            .await?;
        // The durable completion receipt is separate from the request ledger.
        // Clear it only after the ledger has recorded the ACK; if this cleanup
        // fails, a retry remains safe and the completed request is not replayed
        // as a fresh provider call.
        self.services
            .checkpoint_manager()
            .acknowledge_completed(&snapshot.trace_id)
            .await?;
        self.services
            .session_manager()
            .delete_runtime_event_details(
                RUNTIME_NAMESPACE,
                &snapshot.thread_id,
                &snapshot.request_id,
            )
            .await?;
        let retention = self.controller.current().config.runtime.clone();
        let deleted = self
            .services
            .session_manager()
            .maintain_runtime_retention(
                RUNTIME_NAMESPACE,
                retention.terminal_retention_days,
                retention.max_terminal_requests,
            )
            .await?;
        self.retention_deleted_total
            .fetch_add(u64::try_from(deleted).unwrap_or(u64::MAX), Ordering::AcqRel);
        let control = { self.controls.read().await.get(run_id).cloned() };
        if let Some(control) = control {
            let mut snapshot = control.snapshot.lock().await;
            snapshot.state = RunLifecycleState::Completed;
            snapshot.ack_required = false;
            drop(snapshot);
            if !self.stop_control_worker_and_wait(&control).await {
                return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                    "runtime acknowledgement worker did not stop (event_done={}, agent_done={}, active={}, stop={}, pending={})",
                    control.worker_done_flag.load(Ordering::Acquire),
                    control.agent_done_flag.load(Ordering::Acquire),
                    control.execution_active.load(Ordering::Acquire),
                    control.worker_stop.load(Ordering::Acquire),
                    control.pending_events.load(Ordering::Acquire),
                ))));
            }
            let mut controls = self.controls.write().await;
            if controls
                .get(run_id)
                .is_some_and(|existing| Arc::ptr_eq(existing, &control))
            {
                controls.remove(run_id);
            }
        }
        Ok(())
    }

    pub async fn get_run_snapshot(&self, run_id: &str) -> Result<RunSnapshot, RuntimeFacadeError> {
        if let Some(control) = self.controls.read().await.get(run_id).cloned() {
            return Ok(control.snapshot.lock().await.clone());
        }
        let record = self
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await?;
        let Some(mut record) = record else {
            return Err(RuntimeFacadeError::RunNotFound(run_id.to_string()));
        };
        record.ecc = self
            .services
            .session_manager()
            .get_ecc_cycle(RUNTIME_NAMESPACE, run_id)
            .await?;
        Ok(record_to_snapshot(record))
    }

    /// Fallible durable run projection. Presentation adapters should use this
    /// method so database failures are rendered as Error/Unavailable rather
    /// than as an empty task list.
    pub async fn try_list_run_snapshots(&self) -> Result<Vec<RunSnapshot>, RuntimeFacadeError> {
        let controls: Vec<Arc<RunControl>> = self.controls.read().await.values().cloned().collect();
        let mut snapshots = Vec::with_capacity(controls.len());
        let mut known_runs = std::collections::HashSet::new();
        for control in controls {
            let snapshot = control.snapshot.lock().await.clone();
            known_runs.insert(snapshot.run_id.clone());
            snapshots.push(snapshot);
        }
        let records = self
            .services
            .session_manager()
            .list_active_requests(RUNTIME_NAMESPACE)
            .await?;
        for mut record in records {
            if known_runs.contains(&record.run_id) {
                continue;
            }
            record.ecc = self
                .services
                .session_manager()
                .get_ecc_cycle(RUNTIME_NAMESPACE, &record.run_id)
                .await?;
            snapshots.push(record_to_snapshot(record));
        }
        Ok(snapshots)
    }

    /// Fallible durable run projection.  Database failures must remain
    /// visible to every presentation adapter instead of becoming an empty
    /// task list.
    pub async fn list_run_snapshots(&self) -> Result<Vec<RunSnapshot>, RuntimeFacadeError> {
        self.try_list_run_snapshots().await
    }

    /// Return the durable ECC projection for one original run.
    pub async fn get_ecc_cycle(
        &self,
        run_id: &str,
    ) -> Result<Option<EccCycleProjection>, RuntimeFacadeError> {
        Ok(self
            .services
            .session_manager()
            .get_ecc_cycle(RUNTIME_NAMESPACE, run_id)
            .await?)
    }

    /// List metadata-only ECC cycles for Run Center/recovery projections.
    pub async fn list_ecc_cycles(&self) -> Result<Vec<EccCycleProjection>, RuntimeFacadeError> {
        Ok(self
            .services
            .session_manager()
            .list_ecc_cycles(RUNTIME_NAMESPACE)
            .await?)
    }

    /// Apply a human review decision. Approval only changes the durable review
    /// status; it never activates prompts, providers, tools, policy, or code.
    pub async fn review_ecc_cycle(
        &self,
        cycle_id: &str,
        decision: EccReviewDecision,
    ) -> Result<EccCycleProjection, RuntimeFacadeError> {
        let approved = matches!(&decision, EccReviewDecision::Approve);
        let cycle = self
            .services
            .session_manager()
            .review_ecc_cycle(RUNTIME_NAMESPACE, cycle_id, decision)
            .await?;
        if let Some(candidate_reference) = cycle.candidate_reference.as_deref() {
            self.apply_learning_candidate_review(candidate_reference, approved)
                .await?;
        }
        if let Some(control) = self.controls.read().await.get(&cycle.run_id).cloned() {
            let state = control.snapshot.lock().await.state;
            let _ = control.send_event(PendingEvent {
                state,
                kind: RuntimeEventKind::EccUpdated {
                    cycle: Box::new(cycle.clone()),
                },
                ecc: Some(cycle.clone()),
                action_id: None,
            });
        }
        Ok(cycle)
    }

    /// Record an operator's adjudication of an unobservable side effect.
    ///
    /// This is the only path that can write an `operator_*` verdict, and it
    /// never runs automatically. It applies solely to cycles the environment
    /// left undecided, and binds the decision to the exact action the operator
    /// was shown.
    pub async fn adjudicate_ecc_cycle(
        &self,
        cycle_id: &str,
        action: &claw_api::ActionSummary,
        succeeded: bool,
    ) -> Result<EccCycleProjection, RuntimeFacadeError> {
        let cycle = self
            .services
            .session_manager()
            .adjudicate_ecc_cycle(RUNTIME_NAMESPACE, cycle_id, action, succeeded)
            .await?;
        if let Some(control) = self.controls.read().await.get(&cycle.run_id).cloned() {
            let state = control.snapshot.lock().await.state;
            let _ = control.send_event(PendingEvent {
                state,
                kind: RuntimeEventKind::EccUpdated {
                    cycle: Box::new(cycle.clone()),
                },
                ecc: Some(cycle.clone()),
                action_id: None,
            });
        }
        Ok(cycle)
    }

    /// Apply the durable human decision to the candidate's memory entry.
    ///
    /// Legacy ECC rows contain only a content digest and cannot be promoted
    /// safely because they do not identify a memory row. They remain blocked
    /// by the memory router. New rows use `memory:<id>` references, making the
    /// transition explicit and idempotent while preserving the ECC ledger as
    /// metadata-only.
    async fn apply_learning_candidate_review(
        &self,
        candidate_reference: &str,
        approved: bool,
    ) -> Result<(), RuntimeFacadeError> {
        let Some(memory_id) = candidate_reference.strip_prefix("memory:") else {
            return Ok(());
        };
        if memory_id.trim().is_empty() {
            return Err(ClawError::Config(
                "learning candidate memory reference is empty".to_string(),
            )
            .into());
        }

        let memory = self.services.memory();
        let entry = memory
            .get(memory_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(memory_id.to_string()))?;
        let mut metadata = entry.metadata;
        metadata.tags.retain(|tag| {
            !matches!(
                tag.to_ascii_lowercase().as_str(),
                "review_required" | "approved_candidate" | "rejected_candidate"
            )
        });
        metadata.tags.push(if approved {
            "approved_candidate".to_string()
        } else {
            "rejected_candidate".to_string()
        });
        memory.update(memory_id, entry.content, metadata).await?;
        Ok(())
    }

    pub async fn list_agents(&self) -> Result<Vec<AgentInfo>, RuntimeFacadeError> {
        self.try_list_agents().await
    }

    /// Fallible agent projection for presentation adapters.
    pub async fn try_list_agents(&self) -> Result<Vec<AgentInfo>, RuntimeFacadeError> {
        self.sync_agents_from_store().await?;
        let active_runs = self.try_list_run_snapshots().await?;
        let mut agents = self
            .agents
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for agent in &mut agents {
            agent.active_runs = active_runs
                .iter()
                .filter(|run| run.agent_id == agent.id && !is_terminal(run.state))
                .count();
        }
        Ok(agents)
    }

    async fn sync_agents_from_store(&self) -> Result<(), RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.write().await;
        let persisted = self.services.session_manager().list_agents().await?;
        if persisted.is_empty() {
            return Ok(());
        }
        let mut agents = self.agents.write().await;
        let mut tool_profiles = self.tool_profiles.write().await;
        for agent in persisted {
            let agent_id = agent.id.clone();
            let tool_profile = agent.tool_profile.clone();
            let status = match agent.status.as_str() {
                "paused" => RuntimeAgentStatus::Paused,
                "archived" => RuntimeAgentStatus::Archived,
                _ => RuntimeAgentStatus::Running,
            };
            agents.insert(
                agent.id.clone(),
                AgentInfo {
                    id: agent.id,
                    name: agent.name,
                    status,
                    model: agent.model,
                    active_runs: 0,
                    archived: agent.archived,
                    created_at: agent.created_at,
                    last_active: agent.updated_at,
                },
            );
            tool_profiles.insert(agent_id, tool_profile);
        }
        Ok(())
    }

    pub async fn create_agent(
        &self,
        id: Option<String>,
        name: Option<String>,
        model: Option<String>,
    ) -> Result<AgentInfo, RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.write().await;
        let id = id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("agent-{}", uuid::Uuid::new_v4()));
        if self.agents.read().await.contains_key(&id) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "agent '{id}' already exists"
            ))));
        }
        let mut info = AgentInfo {
            id: id.clone(),
            name: name
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| id.clone()),
            status: RuntimeAgentStatus::Running,
            model: model.unwrap_or_else(|| {
                self.controller
                    .current()
                    .agent_config
                    .model
                    .clone()
                    .unwrap_or_default()
            }),
            active_runs: 0,
            archived: false,
            created_at: String::new(),
            last_active: String::new(),
        };
        let persisted = self
            .services
            .session_manager()
            .create_agent(&info.id, &info.name, &info.model)
            .await?;
        info.created_at = persisted.created_at;
        info.last_active = persisted.updated_at;
        self.agents.write().await.insert(id, info.clone());
        Ok(info)
    }

    pub async fn pause_agent(&self, agent_id: &str) -> Result<(), RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.write().await;
        {
            let agents = self.agents.read().await;
            let agent = agents.get(agent_id).ok_or_else(|| {
                RuntimeFacadeError::Claw(ClawError::NotFound(agent_id.to_string()))
            })?;
            if agent.archived {
                return Err(RuntimeFacadeError::Claw(ClawError::Config(
                    "archived agents cannot be paused".to_string(),
                )));
            }
        }
        self.services
            .session_manager()
            .update_agent_status(agent_id, "paused", false)
            .await?;
        self.agents
            .write()
            .await
            .get_mut(agent_id)
            .expect("agent was checked above")
            .status = RuntimeAgentStatus::Paused;
        Ok(())
    }

    pub async fn resume_agent(&self, agent_id: &str) -> Result<(), RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.write().await;
        {
            let agents = self.agents.read().await;
            let agent = agents.get(agent_id).ok_or_else(|| {
                RuntimeFacadeError::Claw(ClawError::NotFound(agent_id.to_string()))
            })?;
            if agent.archived {
                return Err(RuntimeFacadeError::Claw(ClawError::Config(
                    "archived agents cannot be resumed".to_string(),
                )));
            }
        }
        self.services
            .session_manager()
            .update_agent_status(agent_id, "running", false)
            .await?;
        self.agents
            .write()
            .await
            .get_mut(agent_id)
            .expect("agent was checked above")
            .status = RuntimeAgentStatus::Running;
        Ok(())
    }

    pub async fn archive_agent(&self, agent_id: &str) -> Result<(), RuntimeFacadeError> {
        let _agent_state = self.agent_state_gate.write().await;
        if agent_id == "default-agent" {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(
                "the default agent cannot be archived".to_string(),
            )));
        }
        let active = self
            .try_list_run_snapshots()
            .await?
            .into_iter()
            .filter(|snapshot| snapshot.agent_id == agent_id && !is_terminal(snapshot.state))
            .count();
        if active != 0 {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(
                "agent has active runs; drain them before archiving".to_string(),
            )));
        }
        if !self.agents.read().await.contains_key(agent_id) {
            return Err(RuntimeFacadeError::Claw(ClawError::NotFound(
                agent_id.to_string(),
            )));
        }
        self.services
            .session_manager()
            .update_agent_status(agent_id, "archived", true)
            .await?;
        let mut agents = self.agents.write().await;
        let agent = agents
            .get_mut(agent_id)
            .ok_or_else(|| RuntimeFacadeError::Claw(ClawError::NotFound(agent_id.to_string())))?;
        agent.archived = true;
        agent.status = RuntimeAgentStatus::Archived;
        Ok(())
    }

    pub async fn try_lifecycle(&self) -> Result<RuntimeLifecycleSnapshot, RuntimeFacadeError> {
        let runs = self.try_list_run_snapshots().await?;
        let ack_pending_runs = runs
            .iter()
            .filter(|run| run.state == RunLifecycleState::CompletedPendingAck)
            .cloned()
            .collect();
        Ok(RuntimeLifecycleSnapshot {
            phase: *self.phase.read().await,
            pending_confirmations: runs
                .iter()
                .filter(|run| run.state == RunLifecycleState::WaitingConfirmation)
                .count(),
            recovery_count: runs.iter().filter(|run| run.recovery_required).count(),
            active_runs: runs
                .into_iter()
                .filter(|run| !is_terminal(run.state))
                .collect(),
            ack_pending_runs,
        })
    }

    pub async fn lifecycle(&self) -> Result<RuntimeLifecycleSnapshot, RuntimeFacadeError> {
        self.try_lifecycle().await
    }

    /// Quiesce, drain, persist, and close the shared runtime exactly once.
    pub async fn shutdown(self: &Arc<Self>) -> Result<(), RuntimeFacadeError> {
        self.shutdown_with_deadline(WORKER_STOP_TIMEOUT).await
    }

    /// Shutdown implementation with an explicit wall-clock budget.
    ///
    /// The public entry point keeps the production five-second deadline. A
    /// private parameter makes lifecycle tests deterministic without changing
    /// production timing or introducing a second shutdown path.
    async fn shutdown_with_deadline(
        self: &Arc<Self>,
        graceful_timeout: Duration,
    ) -> Result<(), RuntimeFacadeError> {
        let _shutdown_gate = self.shutdown_gate.lock().await;
        let _run_admission = self.run_admission_gate.write().await;
        {
            let mut phase = self.phase.write().await;
            if *phase == LifecyclePhase::Closed {
                return Ok(());
            }
            *phase = LifecyclePhase::Quiescing;
        }
        // All cooperative cancellation and worker draining shares one wall-clock
        // budget. A large number of controls must not multiply the shutdown delay.
        let graceful_deadline = TokioInstant::now() + graceful_timeout;
        let active = self.try_list_run_snapshots().await?;
        for run in active {
            if is_terminal(run.state)
                || matches!(
                    run.state,
                    RunLifecycleState::WaitingConfirmation | RunLifecycleState::RecoveryRequired
                )
            {
                // Terminal and operator-paused controls no longer need an in-memory
                // worker. Stop the event worker and release its runtime lease while
                // preserving the durable record for replay, acknowledgement, or
                // recovery after the next process is started.
                let control = {
                    let controls = self.controls.read().await;
                    controls.get(&run.run_id).cloned()
                };
                if let Some(control) = control {
                    if !self
                        .stop_control_worker_until(&control, graceful_deadline)
                        .await
                    {
                        // The forced phase below owns durable compensation. Keep
                        // the control attached so it cannot be mistaken for a
                        // successfully drained run.
                        continue;
                    }
                    // Recovery may have been entered after an event write
                    // failed.  Re-assert it after the presentation worker is
                    // stopped so a later queued event cannot reopen the row.
                    if run.state == RunLifecycleState::RecoveryRequired {
                        let snapshot = control.snapshot.lock().await.clone();
                        let recovery_action = snapshot
                            .pending_action
                            .clone()
                            .or_else(|| control.recovery_action_for_inflight());
                        if let Err(error) = self
                            .compensate_lifecycle(
                                control.as_ref(),
                                crate::RequestLifecycleUpdate {
                                    namespace: RUNTIME_NAMESPACE,
                                    thread_id: &control.request.thread_id,
                                    request_id: &control.request.request_id,
                                    lifecycle_state: RunLifecycleState::RecoveryRequired,
                                    sequence: snapshot.sequence,
                                    messages: &snapshot.messages,
                                    ack_required: false,
                                    recovery_action: recovery_action.as_ref(),
                                },
                            )
                            .await
                        {
                            *self.phase.write().await = LifecyclePhase::Quiescing;
                            return Err(RuntimeFacadeError::Claw(error));
                        }
                    }
                    self.remove_control(&control).await;
                }
            } else {
                match tokio::time::timeout_at(
                    graceful_deadline,
                    self.cancel(&run.run_id, "runtime shutdown drain"),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        *self.phase.write().await = LifecyclePhase::Quiescing;
                        return Err(error);
                    }
                    Err(_) => {
                        // The forced-compensation pass below owns this control.
                        // Dropping the timed-out cancellation releases any
                        // lifecycle/graph-lock waiter without extending the
                        // single shutdown deadline.
                    }
                }
            }
        }
        let remaining_grace = graceful_deadline
            .checked_duration_since(TokioInstant::now())
            .unwrap_or(Duration::ZERO);
        let _drained = self.controller.drain(remaining_grace).await;
        {
            *self.phase.write().await = LifecyclePhase::Draining;
        }
        // A provider/tool that ignores cancellation cannot keep the runtime in
        // an unbounded drain. Persist a conservative terminal state while the
        // lifecycle gate is held, then abort and await the worker supervisor.
        let remaining: Vec<Arc<RunControl>> = self
            .controls
            .read()
            .await
            .values()
            .filter(|control| control.execution_active.load(Ordering::Acquire))
            .cloned()
            .collect();
        for control in remaining {
            if let Err(error) = self
                .shutdown_control_after_grace(&control, graceful_deadline)
                .await
            {
                *self.phase.write().await = LifecyclePhase::Quiescing;
                return Err(error);
            }
        }
        let finished: Vec<Arc<RunControl>> = self
            .controls
            .read()
            .await
            .values()
            .filter(|control| !control.execution_active.load(Ordering::Acquire))
            .cloned()
            .collect();
        for control in finished {
            if let Err(error) = self
                .shutdown_control_after_grace(&control, graceful_deadline)
                .await
            {
                *self.phase.write().await = LifecyclePhase::Quiescing;
                return Err(error);
            }
        }
        let remaining_grace = graceful_deadline
            .checked_duration_since(TokioInstant::now())
            .unwrap_or(Duration::ZERO);
        if !self.controller.drain(remaining_grace).await {
            *self.phase.write().await = LifecyclePhase::Quiescing;
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime shutdown lease drain timed out with {} active leases",
                self.controller.active_lease_count()
            ))));
        }
        if !self.flush_pending_events_until(graceful_deadline).await {
            *self.phase.write().await = LifecyclePhase::Quiescing;
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                "runtime event flush timed out before shutdown".to_string(),
            )));
        }
        if self.controller.active_lease_count() != 0
            || self.run_slots.available_permits() != self.run_capacity
            || self.pending_events.load(Ordering::Acquire) != 0
        {
            *self.phase.write().await = LifecyclePhase::Quiescing;
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime shutdown left active leases={}, permits={}/{}, events={}, controls={}",
                self.controller.active_lease_count(),
                self.run_slots.available_permits(),
                self.run_capacity,
                self.pending_events.load(Ordering::Acquire),
                self.controls.read().await.len()
            ))));
        }
        *self.phase.write().await = LifecyclePhase::Flushing;
        let snapshot_fingerprint = self.controller.current().fingerprint.clone();
        if let Err(error) = self
            .services
            .shutdown_with_snapshot(&snapshot_fingerprint)
            .await
        {
            *self.phase.write().await = LifecyclePhase::Quiescing;
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                error.to_string(),
            )));
        }
        *self.phase.write().await = LifecyclePhase::Closed;
        Ok(())
    }

    /// Finish one control after the cooperative shutdown deadline. The event
    /// worker is stopped without holding the lifecycle gate, then the
    /// conservative state is made durable before the agent is aborted. This
    /// ordering lets the worker supervisors observe `lifecycle_handed_off`
    /// and skip a competing compensation write.
    async fn shutdown_control_after_grace(
        &self,
        control: &Arc<RunControl>,
        graceful_deadline: TokioInstant,
    ) -> Result<(), RuntimeFacadeError> {
        let event_stopped = self
            .stop_event_worker_until(control, graceful_deadline)
            .await;
        let event_timed_out = !event_stopped;
        {
            let _lifecycle_gate = control.lifecycle_gate.lock().await;
            let snapshot = control.snapshot.lock().await.clone();
            let recovery_action = snapshot
                .pending_action
                .clone()
                .or_else(|| control.recovery_action_for_inflight());
            let state = if snapshot.state.is_terminal() || snapshot.state.requires_operator() {
                snapshot.state
            } else if recovery_action.is_some() {
                RunLifecycleState::RecoveryRequired
            } else {
                RunLifecycleState::Failed
            };
            let ack_required =
                state == RunLifecycleState::CompletedPendingAck && snapshot.ack_required;
            if let Err(error) = self
                .compensate_lifecycle(
                    control.as_ref(),
                    crate::RequestLifecycleUpdate {
                        namespace: RUNTIME_NAMESPACE,
                        thread_id: &control.request.thread_id,
                        request_id: &control.request.request_id,
                        lifecycle_state: state,
                        sequence: snapshot.sequence,
                        messages: &snapshot.messages,
                        ack_required,
                        recovery_action: recovery_action.as_ref(),
                    },
                )
                .await
            {
                // The event supervisor may still be waiting to acquire this
                // gate after an abort. Let it finish its own compensation
                // before returning the storage error, without a second
                // per-control timeout window.
                drop(_lifecycle_gate);
                self.wait_event_worker_completion(control).await;
                return Err(RuntimeFacadeError::Claw(error));
            }
            let mut snapshot = control.snapshot.lock().await;
            snapshot.state = state;
            snapshot.recovery_required = state == RunLifecycleState::RecoveryRequired;
            snapshot.pending_action = recovery_action.clone();
            snapshot.ack_required = ack_required;
            snapshot.updated_at = Some(chrono::Utc::now().to_rfc3339());
            control.lifecycle_handed_off.store(true, Ordering::Release);
            if state == RunLifecycleState::Failed {
                control.terminal_claimed.store(true, Ordering::Release);
            }
        }

        // No worker is aborted before the durable compensation succeeds.
        self.abort_agent_worker(control);
        self.wait_event_worker_completion(control).await;
        self.wait_agent_worker_completion(control).await;

        // If the event worker had to be aborted and its own durable
        // compensation failed, keep the control available for a later retry
        // and surface an explicit shutdown error even though this attempt's
        // conservative update succeeded.
        if event_timed_out && control.event_compensation_failed.load(Ordering::Acquire) {
            *self.phase.write().await = LifecyclePhase::Quiescing;
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime event compensation failed for run {}",
                control.run_id
            ))));
        }

        self.remove_control(control).await;
        Ok(())
    }

    async fn flush_pending_events(&self) -> bool {
        self.flush_pending_events_until(TokioInstant::now() + WORKER_STOP_TIMEOUT)
            .await
    }

    async fn flush_pending_events_until(&self, deadline: TokioInstant) -> bool {
        let wait = async {
            loop {
                let notified = self.flush_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.pending_events.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        };
        if timeout_at(deadline, wait).await.is_err() {
            tracing::error!(
                pending_events = self.pending_events.load(Ordering::Acquire),
                "runtime event flush timed out before shutdown"
            );
            return false;
        }
        true
    }

    fn stop_control_worker(&self, control: &Arc<RunControl>) {
        {
            let _gate = match control.event_gate.lock() {
                Ok(gate) => gate,
                Err(poisoned) => poisoned.into_inner(),
            };
            control.worker_stop.store(true, Ordering::Release);
        }
        control.worker_stop_notify.notify_one();
        // Wake a worker that is already waiting and keep the notify-one
        // permit for the check-then-await window.
        control.worker_stop_notify.notify_waiters();
    }

    fn abort_agent_worker(&self, control: &Arc<RunControl>) {
        if let Ok(abort) = control.agent_abort.lock()
            && let Some(handle) = abort.as_ref()
        {
            handle.abort();
        }
    }

    fn abort_event_worker(&self, control: &Arc<RunControl>) {
        if let Ok(abort) = control.event_abort.lock()
            && let Some(handle) = abort.as_ref()
        {
            handle.abort();
        }
    }

    /// Persist a compensating lifecycle state under the same fail-closed
    /// sequence guard as every other lifecycle write.
    ///
    /// A compensation carries the in-memory `snapshot.sequence` as its expected
    /// cursor. The event worker may commit a higher sequence between the read
    /// of that snapshot and this write, and the guard then rejects the
    /// compensation as stale — leaving the run non-terminal and unacknowledged.
    /// Re-read the durable cursor and retry against the observed value instead
    /// of abandoning the compensation. The guard itself is never relaxed: the
    /// SQL predicate still refuses to move a cursor backwards or to reopen a
    /// terminal row.
    async fn compensate_lifecycle(
        &self,
        control: &RunControl,
        mut update: crate::RequestLifecycleUpdate<'_>,
    ) -> Result<(), ClawError> {
        let mut last_error = None;
        for _ in 0..LIFECYCLE_CAS_RETRIES {
            let expected = update.sequence;
            match self
                .services
                .session_manager()
                .update_request_lifecycle(update)
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) => {
                    // Only a stale cursor is retryable. Reuse the durable
                    // sequence when it has already advanced; anything else is a
                    // genuine failure that must stay visible.
                    let observed = self
                        .services
                        .session_manager()
                        .get_request(update.namespace, update.thread_id, update.request_id)
                        .await?;
                    match observed {
                        Some(record) if record.last_sequence > expected => {
                            tracing::debug!(
                                run_id = %control.run_id,
                                durable_sequence = record.last_sequence,
                                requested_sequence = expected,
                                "retrying lifecycle compensation against the observed durable cursor"
                            );
                            update.sequence = record.last_sequence;
                            last_error = Some(error);
                        }
                        _ => return Err(error),
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            ClawError::Execution(format!(
                "lifecycle compensation retry budget exhausted for run {}",
                control.run_id
            ))
        }))
    }

    async fn stop_event_worker_until(
        &self,
        control: &Arc<RunControl>,
        deadline: TokioInstant,
    ) -> bool {
        self.stop_control_worker(control);
        if control.worker_done_flag.load(Ordering::Acquire) {
            return true;
        }
        let stopped = timeout_at(deadline, async {
            loop {
                if control.worker_done_flag.load(Ordering::Acquire) {
                    return;
                }
                let notified = control.worker_done.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if control.worker_done_flag.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok()
            && control.worker_done_flag.load(Ordering::Acquire);
        if !stopped {
            // The supervisor performs durable compensation after the aborted
            // worker releases any lifecycle guard. The caller must keep the
            // runtime quiescing until that compensation is observed.
            self.abort_event_worker(control);
        }
        stopped
    }

    async fn wait_event_worker_completion(&self, control: &Arc<RunControl>) {
        if control.worker_done_flag.load(Ordering::Acquire) {
            return;
        }
        loop {
            let notified = control.worker_done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if control.worker_done_flag.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    async fn wait_agent_worker_until(
        &self,
        control: &Arc<RunControl>,
        deadline: TokioInstant,
    ) -> bool {
        let has_agent_worker = control
            .agent_abort
            .lock()
            .map(|abort| abort.is_some())
            .unwrap_or(true);
        if !has_agent_worker {
            control.agent_done_flag.store(true, Ordering::Release);
            return true;
        }
        if control.agent_done_flag.load(Ordering::Acquire) {
            return true;
        }
        timeout_at(deadline, async {
            loop {
                if control.agent_done_flag.load(Ordering::Acquire) {
                    return;
                }
                let notified = control.agent_done.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if control.agent_done_flag.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok()
            && control.agent_done_flag.load(Ordering::Acquire)
    }

    async fn wait_agent_worker_completion(&self, control: &Arc<RunControl>) {
        if control.agent_done_flag.load(Ordering::Acquire) {
            return;
        }
        loop {
            let notified = control.agent_done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if control.agent_done_flag.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    async fn stop_control_worker_and_wait(&self, control: &Arc<RunControl>) -> bool {
        self.stop_control_worker_until(control, TokioInstant::now() + WORKER_STOP_TIMEOUT)
            .await
    }

    async fn stop_control_worker_until(
        &self,
        control: &Arc<RunControl>,
        deadline: TokioInstant,
    ) -> bool {
        let event_stopped = self.stop_event_worker_until(control, deadline).await;
        self.abort_agent_worker(control);
        if !event_stopped {
            return false;
        }
        event_stopped && self.wait_agent_worker_until(control, deadline).await
    }

    async fn ensure_agent_active_unlocked(&self, agent_id: &str) -> Result<(), RuntimeFacadeError> {
        let agents = self.agents.read().await;
        match agents.get(agent_id) {
            Some(agent) if agent.status == RuntimeAgentStatus::Running && !agent.archived => Ok(()),
            Some(_) => Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "agent '{agent_id}' is not accepting new requests"
            )))),
            None => Err(RuntimeFacadeError::Claw(ClawError::NotFound(
                agent_id.to_string(),
            ))),
        }
    }

    async fn bind_agent_for(
        &self,
        lease: &RuntimeLease,
        agent_id: &str,
    ) -> Result<Agent, RuntimeFacadeError> {
        let profile = self
            .tool_profiles
            .read()
            .await
            .get(agent_id)
            .cloned()
            .unwrap_or_else(AgentToolProfile::all);
        Ok(lease.bind_agent()?.with_tool_profile(profile)?)
    }

    fn spawn_event_worker(
        self: &Arc<Self>,
        control: Arc<RunControl>,
        rx: mpsc::Receiver<QueuedEvent>,
    ) {
        let facade = Arc::clone(self);
        let receiver = EventReceiver {
            rx,
            control: Arc::clone(&control),
        };
        let worker = tokio::spawn(async move {
            let mut receiver = receiver;
            let control = Arc::clone(&receiver.control);
            let rx = &mut receiver.rx;
            loop {
                // Shutdown/recovery owns the lifecycle gate.  Check the flag
                // before polling the queue so a burst of already-buffered
                // events cannot starve the stop notification and publish
                // stale state after the compensating durable write.
                if control.worker_stop.load(Ordering::Acquire) {
                    facade.stop_event_worker(&control, rx);
                    break;
                }
                let work = tokio::select! {
                    biased;
                    _ = control.worker_stop_notify.notified() => None,
                    event = rx.recv() => event.map(|event| EventWorkItem::Event(Box::new(event))),
                    _ = control.failure_notify.notified(),
                        if control.failure_pending.load(Ordering::Acquire) => {
                        control.take_failure_marker().map(|pending| {
                            EventWorkItem::QueueFailure(control.failure_reason(), pending)
                        })
                    }
                    // Keep the stop branch unconditional. A conditional
                    // branch would be disabled when the select starts with
                    // `worker_stop == false`, and a later notification could
                    // then be lost indefinitely.
                };
                let Some(work) = work else {
                    facade.stop_event_worker(&control, rx);
                    break;
                };
                let is_failure_marker = matches!(&work, EventWorkItem::QueueFailure(..));
                let is_token_marker = matches!(
                    &work,
                    EventWorkItem::Event(event)
                        if matches!(&event.event.kind, RuntimeEventKind::Token { .. })
                );
                let is_ack_marker = matches!(
                    &work,
                    EventWorkItem::Event(event)
                        if matches!(&event.event.kind, RuntimeEventKind::AckRequired)
                );
                let (event, pending_guard) = match work {
                    EventWorkItem::Event(event) => {
                        let QueuedEvent { event, _pending } = *event;
                        (event, Some(_pending))
                    }
                    EventWorkItem::QueueFailure(ref reason, _pending) => (
                        PendingEvent {
                            state: RunLifecycleState::Failed,
                            kind: RuntimeEventKind::Failed {
                                error: RuntimeErrorInfo::from_error(&ClawError::Execution(
                                    reason.clone(),
                                )),
                            },
                            ecc: None,
                            action_id: None,
                        },
                        Some(_pending),
                    ),
                };
                if is_token_marker {
                    if let Some(runtime_event) = facade.prepare_volatile_token(&control).await {
                        let _ = facade.events.send(runtime_event);
                    }
                    drop(pending_guard);
                    continue;
                }
                let run_id = control.run_id.clone();
                let prepared = facade.prepare_runtime_event(&control, event).await;
                let persisted = facade.persist_runtime_event(&control, &prepared).await;
                if let Err(error) = persisted {
                    drop(pending_guard);
                    // Stop the event worker before writing the compensating
                    // projection.  Otherwise a queued event with a larger
                    // sequence could race the recovery update and reopen an
                    // already failed request.
                    facade.stop_event_worker(&control, rx);
                    facade
                        .enter_event_recovery(&control, &error, prepared.runtime_event.sequence)
                        .await;
                    tracing::error!(
                        run_id = %run_id,
                        sequence = prepared.runtime_event.sequence,
                        %error,
                        "runtime event persistence failed; run entered explicit recovery state"
                    );
                    break;
                }

                let runtime_event = prepared.runtime_event;
                if let RuntimeEventKind::ToolCompleted { action_id, .. } = &runtime_event.kind {
                    // Keep the action marked in-flight until its completion is
                    // durable. If persistence fails, recovery must retain the
                    // current tool identity and its side-effect semantics.
                    control.clear_inflight_action(action_id);
                }
                if runtime_event.state.is_terminal() {
                    let retention = facade.controller.current().config.runtime.clone();
                    match facade
                        .services
                        .session_manager()
                        .maintain_runtime_retention(
                            RUNTIME_NAMESPACE,
                            retention.terminal_retention_days,
                            retention.max_terminal_requests,
                        )
                        .await
                    {
                        Ok(deleted) => {
                            facade.retention_deleted_total.fetch_add(
                                u64::try_from(deleted).unwrap_or(u64::MAX),
                                Ordering::AcqRel,
                            );
                        }
                        Err(error) => {
                            // The terminal transition is already durable, so
                            // do not rewrite it as an uncertain action. Stop
                            // further admission until bounded maintenance can
                            // be restored instead of allowing silent growth.
                            tracing::error!(
                                run_id = %run_id,
                                %error,
                                "terminal runtime retention failed; runtime is quiescing"
                            );
                            *facade.phase.write().await = LifecyclePhase::Quiescing;
                        }
                    }
                }
                if !matches!(&runtime_event.kind, RuntimeEventKind::Token { .. }) {
                    let level = match &runtime_event.kind {
                        RuntimeEventKind::Failed { .. } => "error",
                        RuntimeEventKind::RecoveryRequired { .. }
                        | RuntimeEventKind::ConfirmationRequired { .. } => "warn",
                        _ => "info",
                    };
                    facade.services.log_manager().record(
                        level,
                        "runtime.event",
                        &format!(
                            "durable event run_id={} sequence={} state={:?}",
                            runtime_event.run_id.as_deref().unwrap_or("unknown"),
                            runtime_event.sequence,
                            runtime_event.state
                        ),
                    );
                }
                let _ = facade.events.send(runtime_event.clone());
                drop(pending_guard);
                if is_failure_marker
                    || is_ack_marker
                    || matches!(
                        runtime_event.state,
                        RunLifecycleState::Cancelled | RunLifecycleState::Failed
                    )
                {
                    facade.stop_event_worker(&control, rx);
                    facade.remove_control(&control).await;
                    break;
                }
            }
        });
        if let Ok(mut abort) = control.event_abort.lock() {
            *abort = Some(worker.abort_handle());
        }
        let supervisor_facade = Arc::clone(self);
        tokio::spawn(async move {
            let join_result = worker.await;
            if let Ok(mut abort) = control.event_abort.lock() {
                *abort = None;
            }
            // A stream failure is accounted for by a synthetic marker rather
            // than the bounded channel. If the worker was aborted before it
            // selected that marker, the supervisor owns the marker's guard.
            // `take_failure_marker` is idempotent with the normal drain path.
            drop(control.take_failure_marker());
            #[cfg(test)]
            if let Some(hook) = control
                .marker_test_hook
                .lock()
                .ok()
                .and_then(|hook| hook.clone())
            {
                hook.after_initial_drain.notify_one();
                hook.release_after_initial_drain.notified().await;
            }
            if let Err(join_error) = join_result {
                let _lifecycle_gate = control.lifecycle_gate.lock().await;
                if control.lifecycle_handed_off.load(Ordering::Acquire) {
                    tracing::debug!(
                        run_id = %control.run_id,
                        "event worker exited after shutdown lifecycle handoff"
                    );
                } else {
                    {
                        let _event_gate = match control.event_gate.lock() {
                            Ok(gate) => gate,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        control.event_failed.store(true, Ordering::Release);
                        control.worker_stop.store(true, Ordering::Release);
                    }
                    let (state, messages, sequence, recovery_action) = {
                        let snapshot = control.snapshot.lock().await;
                        let recovery_action = snapshot
                            .pending_action
                            .clone()
                            .or_else(|| control.recovery_action_for_inflight());
                        let state = if recovery_action.is_some() {
                            RunLifecycleState::RecoveryRequired
                        } else {
                            RunLifecycleState::Failed
                        };
                        (
                            state,
                            snapshot.messages.clone(),
                            snapshot.sequence,
                            recovery_action,
                        )
                    };
                    let persisted = supervisor_facade
                        .compensate_lifecycle(
                            control.as_ref(),
                            crate::RequestLifecycleUpdate {
                                namespace: RUNTIME_NAMESPACE,
                                thread_id: &control.request.thread_id,
                                request_id: &control.request.request_id,
                                lifecycle_state: state,
                                sequence,
                                messages: &messages,
                                ack_required: false,
                                recovery_action: recovery_action.as_ref(),
                            },
                        )
                        .await;
                    match persisted {
                        Ok(_) => {
                            let mut snapshot = control.snapshot.lock().await;
                            snapshot.state = state;
                            snapshot.recovery_required =
                                state == RunLifecycleState::RecoveryRequired;
                            snapshot.pending_action = recovery_action;
                            snapshot.updated_at = Some(chrono::Utc::now().to_rfc3339());
                            control.lifecycle_handed_off.store(true, Ordering::Release);
                            if state == RunLifecycleState::Failed {
                                control.terminal_claimed.store(true, Ordering::Release);
                            }
                            drop(snapshot);
                            // Abort only after the compensating lifecycle is durable.
                            supervisor_facade.abort_agent_worker(&control);
                        }
                        Err(error) => {
                            control
                                .event_compensation_failed
                                .store(true, Ordering::Release);
                            tracing::error!(
                                run_id = %control.run_id,
                                %join_error,
                                %error,
                                "event worker panic could not be durably compensated"
                            );
                            *supervisor_facade.phase.write().await = LifecyclePhase::Quiescing;
                        }
                    }
                }
            }
            control.worker_done_flag.store(true, Ordering::Release);
            // A sender can race the final compensation/handoff after the
            // supervisor's first marker drain. Publish worker completion and
            // claim that last marker before waking waiters so the synthetic
            // accounting cannot remain stranded.
            drop(control.take_failure_marker());
            control.worker_done.notify_waiters();
        });
    }

    async fn prepare_runtime_event(
        &self,
        control: &Arc<RunControl>,
        event: PendingEvent,
    ) -> PreparedRuntimeEvent {
        let snapshot = control.snapshot.lock().await;
        let sequence = control
            .sequence
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        // `messages` and `pending_action` are owned elsewhere (see
        // `MessagesWrite` / `PendingActionWrite`), so an event only contributes
        // to them when its kind declares an intent. `ack_required`, `error` and
        // `ecc` keep their inherited value.
        //
        // Those three are NOT exclusively written by this worker: `ack_required` is
        // also written by `acknowledge` and by `shutdown_control_after_grace`, each
        // after its own durable write. The inherited value is still the right one to
        // start from, but only because every writer publishes durable state first and
        // then writes memory -- there is no type-level proof of that ordering.
        // scripts/check-governance.ps1 fails closed if a new writer appears outside the
        // known publisher set.
        let mut messages = MessagesWrite::Keep;
        let mut pending_action = PendingActionWrite::Keep;
        let mut ack_required = snapshot.ack_required;
        let mut error = snapshot.error.clone();
        let mut snapshot_ecc = snapshot.ecc.clone();
        let state = owned_lifecycle_state(snapshot.state, event.state, &event.kind);
        // `recovery_required` is a compatibility projection of the lifecycle,
        // not an independent state machine. Derive it from the state this event
        // is allowed to publish so a later operator terminal state clears it.
        let recovery_required = state == RunLifecycleState::RecoveryRequired;
        match &event.kind {
            RuntimeEventKind::Completed { message } => {
                messages = MessagesWrite::Append(message.clone());
                ack_required = true;
            }
            RuntimeEventKind::ConfirmationRequired { tool_name, reason } => {
                // `event.action_id` carries the `agent:{trace}:tool:{call}`
                // graph run id taken from `ConfirmationRequired.run_id`. It is
                // already a durable run id and must be stored verbatim; this
                // variant has no separate bare tool call id.
                pending_action = PendingActionWrite::Set(ActionSummary {
                    run_id: event
                        .action_id
                        .clone()
                        .unwrap_or_else(|| control.run_id.clone()),
                    action_id: String::new(),
                    tool_name: tool_name.clone(),
                    reason: reason.clone(),
                });
            }
            RuntimeEventKind::RecoveryRequired {
                action_id,
                tool_name,
            } => {
                pending_action = PendingActionWrite::Set(ActionSummary {
                    run_id: format!("agent:{}:tool:{}", snapshot.trace_id, action_id),
                    action_id: action_id.clone(),
                    tool_name: tool_name.clone(),
                    reason: "uncertain side effect requires operator recovery".to_string(),
                });
            }
            RuntimeEventKind::Failed { error: event_error } => error = Some(event_error.clone()),
            RuntimeEventKind::Cancelled { .. } => pending_action = PendingActionWrite::Clear,
            RuntimeEventKind::EccUpdated { cycle } => snapshot_ecc = Some((**cycle).clone()),
            _ => {}
        }
        let runtime_event = RuntimeEvent {
            thread_id: snapshot.thread_id.clone(),
            request_id: snapshot.request_id.clone(),
            trace_id: snapshot.trace_id.clone(),
            run_id: Some(snapshot.run_id.clone()),
            agent_id: Some(snapshot.agent_id.clone()),
            sequence,
            snapshot_fingerprint: snapshot.snapshot_fingerprint.clone(),
            state,
            kind: event.kind,
        };
        PreparedRuntimeEvent {
            runtime_event,
            messages,
            pending_action,
            ack_required,
            recovery_required,
            error,
            ecc: event.ecc,
            snapshot_ecc,
        }
    }

    async fn prepare_volatile_token(&self, control: &Arc<RunControl>) -> Option<RuntimeEvent> {
        let content = control
            .token_accumulator
            .lock()
            .ok()
            .map(|mut value| std::mem::take(&mut *value))
            .unwrap_or_default();
        let resync = control.token_resync.swap(false, Ordering::AcqRel);
        control.token_marker_pending.store(false, Ordering::Release);
        if resync {
            self.token_resync_total.fetch_add(1, Ordering::AcqRel);
        }
        if content.is_empty() && !resync {
            return None;
        }
        let snapshot = control.snapshot.lock().await;
        Some(RuntimeEvent {
            thread_id: snapshot.thread_id.clone(),
            request_id: snapshot.request_id.clone(),
            trace_id: snapshot.trace_id.clone(),
            run_id: Some(snapshot.run_id.clone()),
            agent_id: Some(snapshot.agent_id.clone()),
            sequence: control
                .sequence
                .fetch_add(1, Ordering::AcqRel)
                .saturating_add(1),
            snapshot_fingerprint: snapshot.snapshot_fingerprint.clone(),
            state: snapshot.state,
            kind: RuntimeEventKind::Token { content },
        })
    }

    async fn persist_runtime_event(
        &self,
        control: &Arc<RunControl>,
        prepared: &PreparedRuntimeEvent,
    ) -> Result<(), ClawError> {
        // Resolve the two externally owned fields against the live projection.
        // The agent worker writes `messages` straight into the snapshot when its
        // provider call returns, so any list read while the event was being
        // prepared is already outdated by the time the durable write runs; the
        // only correct base for an append is the current list. Both the durable
        // columns and the in-memory snapshot are then written from this one
        // resolved value, so they cannot disagree.
        let (messages, pending_action) = {
            let snapshot = control.snapshot.lock().await;
            let mut messages = snapshot.messages.clone();
            if let MessagesWrite::Append(message) = &prepared.messages
                && messages
                    .last()
                    .is_none_or(|existing| existing.content != message.content)
            {
                messages.push(message.clone());
            }
            let pending_action = match &prepared.pending_action {
                PendingActionWrite::Keep => snapshot.pending_action.clone(),
                PendingActionWrite::Set(action) => Some(action.clone()),
                PendingActionWrite::Clear => None,
            };
            (messages, pending_action)
        };
        for attempt in 0..EVENT_PERSIST_RETRIES {
            match self
                .services
                .session_manager()
                .persist_runtime_event(
                    RUNTIME_NAMESPACE,
                    crate::RuntimeEventPersistence {
                        event: &prepared.runtime_event,
                        messages: &messages,
                        recovery_action: pending_action.as_ref(),
                        ack_required: prepared.ack_required,
                        ecc: prepared.ecc.as_ref(),
                    },
                )
                .await
            {
                Ok(()) => {
                    let mut snapshot = control.snapshot.lock().await;
                    snapshot.sequence = prepared.runtime_event.sequence;
                    snapshot.state = prepared.runtime_event.state;
                    snapshot.updated_at = Some(chrono::Utc::now().to_rfc3339());
                    snapshot.messages = messages;
                    snapshot.pending_action = pending_action;
                    snapshot.ack_required = prepared.ack_required;
                    snapshot.recovery_required = prepared.recovery_required;
                    snapshot.error = prepared.error.clone();
                    snapshot.ecc = prepared.snapshot_ecc.clone();
                    control
                        .sequence
                        .store(prepared.runtime_event.sequence, Ordering::Release);
                    return Ok(());
                }
                Err(error) if attempt + 1 < EVENT_PERSIST_RETRIES => {
                    sleep(Duration::from_millis(25 * (1_u64 << attempt))).await;
                    tracing::warn!(
                        run_id = ?prepared.runtime_event.run_id,
                        sequence = prepared.runtime_event.sequence,
                        attempt = attempt + 1,
                        %error,
                        "retrying runtime event persistence"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        Err(ClawError::Execution(
            "runtime event persistence retry budget exhausted".to_string(),
        ))
    }

    async fn enter_event_recovery(
        &self,
        control: &Arc<RunControl>,
        error: &ClawError,
        sequence: u64,
    ) {
        let fallback_action = ActionSummary {
            // Persistence itself failed, so no single tool call owns the
            // recovery: there is no graph run id to offer and the request run
            // id keeps `cancel_control` on its existing fail-closed path.
            run_id: control.run_id.clone(),
            action_id: String::new(),
            tool_name: "runtime_event_persistence".to_string(),
            reason: format!("durable event sequence {sequence} failed: {error}"),
        };
        {
            let _gate = match control.event_gate.lock() {
                Ok(gate) => gate,
                Err(poisoned) => poisoned.into_inner(),
            };
            control.event_failed.store(true, Ordering::Release);
            control.worker_stop.store(true, Ordering::Release);
            control.terminal_claimed.store(false, Ordering::Release);
        }
        let mut snapshot = control.snapshot.lock().await;
        let recovery_action = control
            .recovery_action_for_inflight()
            .or_else(|| snapshot.pending_action.clone())
            .unwrap_or(fallback_action);
        snapshot.sequence = sequence;
        snapshot.state = RunLifecycleState::RecoveryRequired;
        snapshot.updated_at = Some(chrono::Utc::now().to_rfc3339());
        snapshot.recovery_required = true;
        snapshot.pending_action = Some(recovery_action.clone());
        snapshot.error = Some(RuntimeErrorInfo::from_error(error));
        let messages = snapshot.messages.clone();
        drop(snapshot);

        // The failed event itself was not committed, so advance the durable
        // request directly to an operator-owned recovery state.  This keeps a
        // transient presentation-worker failure from leaving an Accepted or
        // Running ledger row behind.  If this write also fails, the control is
        // intentionally retained in memory and shutdown/projection will keep
        // reporting the durable failure instead of pretending it is terminal.
        if let Err(recovery_error) = self
            .compensate_lifecycle(
                control.as_ref(),
                crate::RequestLifecycleUpdate {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: &control.request.thread_id,
                    request_id: &control.request.request_id,
                    lifecycle_state: RunLifecycleState::RecoveryRequired,
                    sequence,
                    messages: &messages,
                    ack_required: false,
                    recovery_action: Some(&recovery_action),
                },
            )
            .await
        {
            control
                .event_compensation_failed
                .store(true, Ordering::Release);
            tracing::error!(
                run_id = %control.run_id,
                sequence,
                %recovery_error,
                "runtime event recovery projection could not be persisted"
            );
            *self.phase.write().await = LifecyclePhase::Quiescing;
        } else {
            control.lifecycle_handed_off.store(true, Ordering::Release);
        }
        // Once presentation durability is lost, the Agent must not continue
        // into another provider/tool iteration. The recovery write above is
        // attempted first so abort compensation can observe the conservative
        // snapshot. `spawn_agent_run` repeats this check after publishing the
        // handle to close the startup race.
        self.abort_agent_worker(control);
    }

    fn stop_event_worker(&self, control: &Arc<RunControl>, rx: &mut mpsc::Receiver<QueuedEvent>) {
        {
            let _gate = match control.event_gate.lock() {
                Ok(gate) => gate,
                Err(poisoned) => poisoned.into_inner(),
            };
            control.worker_stop.store(true, Ordering::Release);
        }
        control.worker_stop_notify.notify_one();
        // QueuedEvent owns an accounting guard, so draining or dropping the
        // receiver releases every abandoned event exactly once.
        while rx.try_recv().is_ok() {}
        // The synthetic failure marker is not in `rx`; claim and drop its
        // accounting guard just like the normal worker path does.
        drop(control.take_failure_marker());
    }

    async fn remove_control(&self, control: &Arc<RunControl>) {
        let mut controls = self.controls.write().await;
        if controls
            .get(&control.run_id)
            .is_some_and(|existing| Arc::ptr_eq(existing, control))
        {
            controls.remove(&control.run_id);
        }
    }

    fn spawn_agent_run(
        self: &Arc<Self>,
        control: Arc<RunControl>,
        permit: OwnedSemaphorePermit,
    ) -> bool {
        if control.execution_active.swap(true, Ordering::AcqRel) {
            return false;
        }
        let facade = Arc::clone(self);
        let worker_control = Arc::clone(&control);
        let worker = tokio::spawn(async move {
            let control = worker_control;
            let mut active_run = ActiveRunGuard {
                control: Arc::clone(&control),
                _permit: permit,
                normal_exit: false,
            };
            let trace_id = control.trace_id.clone();
            let message = control.request.user_message.clone();
            let (result, messages) = {
                let mut agent = control.agent.lock().await;
                let result = agent
                    .process_with_trace_and_events_with_ecc_and_input(
                        &trace_id,
                        &message,
                        &control.request.input_parts,
                        |event| {
                            let pending = match event {
                                StepEvent::Started { .. } => Some(PendingEvent {
                                    state: RunLifecycleState::Running,
                                    kind: RuntimeEventKind::Accepted,
                                    ecc: None,
                                    action_id: None,
                                }),
                                StepEvent::TextDelta { content, .. } => Some(PendingEvent {
                                    state: RunLifecycleState::Running,
                                    kind: RuntimeEventKind::Token { content },
                                    ecc: None,
                                    action_id: None,
                                }),
                                StepEvent::ToolCallPending {
                                    call_id,
                                    tool_name,
                                    arguments,
                                    ..
                                } => {
                                    let semantics = facade
                                        .services
                                        .kernel()
                                        .tool_semantics_for(&tool_name, &arguments);
                                    control.mark_inflight_action(InflightAction {
                                        action_id: call_id.clone(),
                                        tool_name: tool_name.clone(),
                                        semantics,
                                    });
                                    Some(PendingEvent {
                                        state: RunLifecycleState::Running,
                                        kind: RuntimeEventKind::ToolStarted {
                                            action_id: call_id.clone(),
                                            tool_name,
                                        },
                                        ecc: None,
                                        action_id: Some(call_id),
                                    })
                                }
                                StepEvent::ToolCallCompleted {
                                    call_id,
                                    tool_name,
                                    output_summary,
                                    ..
                                } => Some(PendingEvent {
                                    state: RunLifecycleState::Running,
                                    kind: RuntimeEventKind::ToolCompleted {
                                        action_id: call_id.clone(),
                                        tool_name,
                                        output: output_summary,
                                        is_error: false,
                                    },
                                    ecc: None,
                                    action_id: Some(call_id),
                                }),
                                StepEvent::ToolCallFailed {
                                    call_id,
                                    tool_name,
                                    error,
                                    ..
                                } => Some(PendingEvent {
                                    state: RunLifecycleState::Running,
                                    kind: RuntimeEventKind::ToolCompleted {
                                        action_id: call_id.clone(),
                                        tool_name,
                                        output: error,
                                        is_error: true,
                                    },
                                    ecc: None,
                                    action_id: Some(call_id),
                                }),
                                StepEvent::Completed { .. }
                                | StepEvent::MaxIterationsReached { .. }
                                | StepEvent::Error { .. } => None,
                            };
                            if let Some(pending) = pending {
                                let _ = control.send_event(pending);
                            }
                        },
                        |closure, candidate_reference| {
                            let cycle = ecc_projection(&control, closure, candidate_reference);
                            let state = if cycle.stage == EccStage::Escalated {
                                RunLifecycleState::RecoveryRequired
                            } else {
                                RunLifecycleState::Running
                            };
                            let _ = control.send_event(PendingEvent {
                                state,
                                kind: RuntimeEventKind::EccUpdated {
                                    cycle: Box::new(cycle.clone()),
                                },
                                ecc: Some(cycle),
                                action_id: None,
                            });
                        },
                    )
                    .await;
                let messages = agent.messages();
                (result, messages)
            };
            let _lifecycle_gate = control.lifecycle_gate.lock().await;
            if control.cancelled.load(Ordering::Acquire) {
                let reason = control
                    .cancel_reason
                    .lock()
                    .await
                    .clone()
                    .unwrap_or_else(|| "cancelled by user".to_string());
                if control.send_event(PendingEvent {
                    state: RunLifecycleState::Cancelled,
                    kind: RuntimeEventKind::Cancelled { reason },
                    ecc: None,
                    action_id: None,
                }) {
                    control.terminal_claimed.store(true, Ordering::Release);
                    control.lifecycle_handed_off.store(true, Ordering::Release);
                }
                active_run.complete();
                return;
            }
            match result {
                Ok(response) => {
                    if let Err(error) = facade
                        .services
                        .session_manager()
                        .save_messages(&control.request.thread_id, &messages)
                        .await
                    {
                        if control.send_event(PendingEvent {
                            state: RunLifecycleState::Failed,
                            kind: RuntimeEventKind::Failed {
                                error: RuntimeErrorInfo::from_error(&error),
                            },
                            ecc: None,
                            action_id: None,
                        }) {
                            control.terminal_claimed.store(true, Ordering::Release);
                            control.lifecycle_handed_off.store(true, Ordering::Release);
                        }
                        active_run.complete();
                        return;
                    }
                    control.snapshot.lock().await.messages = messages;
                    let completed_enqueued = control.send_event(PendingEvent {
                        state: RunLifecycleState::CompletedPendingAck,
                        kind: RuntimeEventKind::Completed {
                            message: Message {
                                role: claw_api::Role::Assistant,
                                content: response,
                                name: None,
                                tool_call_id: None,
                                tool_calls: None,
                            },
                        },
                        ecc: None,
                        action_id: None,
                    });
                    let ack_enqueued = completed_enqueued
                        && control.send_event(PendingEvent {
                            state: RunLifecycleState::CompletedPendingAck,
                            kind: RuntimeEventKind::AckRequired,
                            ecc: None,
                            action_id: None,
                        });
                    if ack_enqueued {
                        control.terminal_claimed.store(true, Ordering::Release);
                        control.lifecycle_handed_off.store(true, Ordering::Release);
                    }
                }
                Err(error) => {
                    let (state, kind, action_id) = match &error {
                        ClawError::ConfirmationRequired {
                            run_id,
                            tool_name,
                            reason,
                            ..
                        } => (
                            RunLifecycleState::WaitingConfirmation,
                            RuntimeEventKind::ConfirmationRequired {
                                tool_name: tool_name.clone(),
                                reason: reason.clone(),
                            },
                            Some(run_id.clone()),
                        ),
                        ClawError::RecoveryRequired {
                            action_id,
                            tool_name,
                            ..
                        } => (
                            RunLifecycleState::RecoveryRequired,
                            RuntimeEventKind::RecoveryRequired {
                                action_id: action_id.clone(),
                                tool_name: tool_name.clone(),
                            },
                            Some(action_id.clone()),
                        ),
                        _ => (
                            RunLifecycleState::Failed,
                            RuntimeEventKind::Failed {
                                error: RuntimeErrorInfo::from_error(&error),
                            },
                            None,
                        ),
                    };
                    if matches!(
                        state,
                        RunLifecycleState::WaitingConfirmation
                            | RunLifecycleState::RecoveryRequired
                    ) {
                        control.clear_all_inflight_actions();
                    }
                    if control.send_event(PendingEvent {
                        state,
                        kind,
                        ecc: None,
                        action_id,
                    }) {
                        if state == RunLifecycleState::Failed {
                            control.terminal_claimed.store(true, Ordering::Release);
                        }
                        control.lifecycle_handed_off.store(true, Ordering::Release);
                    }
                }
            }
            active_run.complete();
        });
        if let Ok(mut abort) = control.agent_abort.lock() {
            *abort = Some(worker.abort_handle());
        }
        if control.worker_stop.load(Ordering::Acquire) {
            self.abort_agent_worker(&control);
        }
        let supervisor_facade = Arc::clone(self);
        let supervisor_control = Arc::clone(&control);
        tokio::spawn(async move {
            let _worker_result = worker.await;
            if !supervisor_control
                .lifecycle_handed_off
                .load(Ordering::Acquire)
            {
                let (state, kind, messages, sequence, recovery_action) = {
                    let snapshot = supervisor_control.snapshot.lock().await;
                    let recovery_action = snapshot
                        .pending_action
                        .clone()
                        .or_else(|| supervisor_control.recovery_action_for_inflight());
                    let state = if recovery_action.is_some() {
                        RunLifecycleState::RecoveryRequired
                    } else {
                        RunLifecycleState::Failed
                    };
                    let kind = if state == RunLifecycleState::RecoveryRequired {
                        RuntimeEventKind::RecoveryRequired {
                            // `action_id` is the bare tool call id and is empty
                            // for confirmation-derived actions; fall back to the
                            // durable run id so an event never carries an empty
                            // identity.
                            action_id: recovery_action
                                .as_ref()
                                .map(|action| {
                                    if action.action_id.is_empty() {
                                        action.run_id.clone()
                                    } else {
                                        action.action_id.clone()
                                    }
                                })
                                .unwrap_or_else(|| supervisor_control.run_id.clone()),
                            tool_name: recovery_action
                                .as_ref()
                                .map(|action| action.tool_name.clone())
                                .unwrap_or_else(|| "inflight_action".to_string()),
                        }
                    } else {
                        RuntimeEventKind::Failed {
                            error: RuntimeErrorInfo::from_error(&ClawError::Execution(
                                "agent worker exited unexpectedly".to_string(),
                            )),
                        }
                    };
                    (
                        state,
                        kind,
                        snapshot.messages.clone(),
                        snapshot.sequence,
                        recovery_action,
                    )
                };
                if let Err(error) = supervisor_facade
                    .compensate_lifecycle(
                        supervisor_control.as_ref(),
                        crate::RequestLifecycleUpdate {
                            namespace: RUNTIME_NAMESPACE,
                            thread_id: &supervisor_control.request.thread_id,
                            request_id: &supervisor_control.request.request_id,
                            lifecycle_state: state,
                            sequence,
                            messages: &messages,
                            ack_required: false,
                            recovery_action: recovery_action.as_ref(),
                        },
                    )
                    .await
                {
                    supervisor_control
                        .agent_compensation_failed
                        .store(true, Ordering::Release);
                    tracing::error!(
                        run_id = %supervisor_control.run_id,
                        %error,
                        "agent worker lifecycle compensation could not be persisted"
                    );
                    *supervisor_facade.phase.write().await = LifecyclePhase::Quiescing;
                } else {
                    {
                        let mut snapshot = supervisor_control.snapshot.lock().await;
                        snapshot.state = state;
                        snapshot.recovery_required = state == RunLifecycleState::RecoveryRequired;
                        snapshot.pending_action = recovery_action;
                        snapshot.updated_at = Some(chrono::Utc::now().to_rfc3339());
                    }
                    supervisor_control
                        .lifecycle_handed_off
                        .store(true, Ordering::Release);
                    if state == RunLifecycleState::Failed {
                        supervisor_control
                            .terminal_claimed
                            .store(true, Ordering::Release);
                    }
                    let _ = supervisor_control.send_event(PendingEvent {
                        state,
                        kind,
                        ecc: None,
                        action_id: None,
                    });
                }
            }
            supervisor_control
                .agent_done_flag
                .store(true, Ordering::Release);
            supervisor_control.agent_done.notify_waiters();
        });
        true
    }
}

fn record_to_snapshot(record: crate::RequestRecord) -> RunSnapshot {
    let request_id = record.request_id.clone();
    let run_id = if record.run_id.is_empty() {
        request_id.clone()
    } else {
        record.run_id.clone()
    };
    RunSnapshot {
        thread_id: record.thread_id,
        request_id,
        run_id,
        trace_id: record.trace_id,
        agent_id: record.agent_id,
        snapshot_fingerprint: record.snapshot_fingerprint,
        state: record.lifecycle_state,
        sequence: record.last_sequence,
        messages: record.messages,
        pending_action: record.recovery_action,
        error: None,
        recovery_required: record.lifecycle_state == RunLifecycleState::RecoveryRequired,
        ack_required: record.ack_required,
        ecc: record.ecc,
        started_at: Some(record.created_at),
        updated_at: Some(record.updated_at),
    }
}

fn ecc_projection(
    control: &RunControl,
    closure: EccClosure,
    candidate_reference: Option<String>,
) -> EccCycleProjection {
    let now = chrono::Utc::now().to_rfc3339();
    let corrected_at = if closure.stage != EccStage::Observed {
        Some(now.clone())
    } else {
        None
    };
    let verified_at =
        matches!(closure.stage, EccStage::Verified | EccStage::Closed).then(|| now.clone());
    let closed_at = (closure.stage == EccStage::Closed).then(|| now.clone());
    let review_status = if candidate_reference.is_some() {
        EccReviewStatus::Pending
    } else {
        EccReviewStatus::NotRequired
    };
    let verdict_provenance = closure
        .verdict
        .as_ref()
        .map(|verdict| verdict.evidence.clone())
        .map(|evidence| serde_json::to_string(&evidence).unwrap_or_else(|_| "[]".to_string()));
    EccCycleProjection {
        cycle_id: format!("ecc:{}", control.run_id),
        run_id: control.run_id.clone(),
        request_id: control.request.request_id.clone(),
        snapshot_fingerprint: control.request.snapshot_fingerprint.clone(),
        stage: closure.stage,
        score: closure.score,
        signals: closure.signals,
        corrections: closure.corrections,
        candidate_reference,
        audit_reference: Some(format!("ecc:{}", closure.fingerprint)),
        review_status,
        observed_at: now.clone(),
        corrected_at,
        verified_at,
        closed_at,
        updated_at: now,
        verdict: closure
            .verdict
            .as_ref()
            .map(|verdict| verdict.outcome.clone()),
        verdict_source: closure
            .verdict
            .as_ref()
            .map(|verdict| verdict.source.clone()),
        verdict_provenance,
    }
}

fn is_terminal(state: RunLifecycleState) -> bool {
    state.is_terminal()
}

fn configured_custom_models(config: &claw_config::Config) -> Option<Vec<String>> {
    let active_model = &config.agent.model;
    config
        .providers
        .custom
        .iter()
        .find(|provider| {
            provider.enabled
                && (provider.name == *active_model
                    || provider.model == *active_model
                    || provider.models.iter().any(|model| model == active_model))
        })
        .filter(|provider| !provider.models.is_empty())
        .map(|provider| provider.models.clone())
}

fn resolve_model_discovery(
    discovered: Result<Vec<String>, ClawError>,
    fallback: Option<Vec<String>>,
) -> Result<Vec<String>, ClawError> {
    match discovered {
        Ok(models) if !models.is_empty() => Ok(models),
        Ok(models) => Ok(fallback.unwrap_or(models)),
        Err(error) => fallback.ok_or(error),
    }
}

#[cfg(test)]
mod configured_model_tests {
    use super::*;
    use async_trait::async_trait;
    use claw_api::{ChatRequest, Provider, Response, StreamChunk};
    use claw_config::Config;
    use tokio::time::timeout;

    struct NeverProvider;

    #[async_trait]
    impl Provider for NeverProvider {
        fn name(&self) -> &'static str {
            "facade-never"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
            std::future::pending().await
        }

        async fn stream_chat(
            &self,
            _request: &ChatRequest,
        ) -> Result<
            Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
            ClawError,
        > {
            Err(ClawError::Provider(
                "streaming is not used in this test".to_string(),
            ))
        }

        async fn warmup(&self) -> Result<(), ClawError> {
            Ok(())
        }

        async fn models(&self) -> Result<Vec<String>, ClawError> {
            Ok(vec!["facade-never".to_string()])
        }
    }

    async fn test_facade() -> (Arc<RuntimeFacade>, Arc<RuntimeServices>, tempfile::TempDir) {
        let directory = tempfile::tempdir().expect("test runtime directory should be created");
        let root = directory.path().to_path_buf();
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config.agent.stream = false;

        let services = Arc::new(
            RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
                .await
                .expect("shared runtime should start"),
        );
        let provider: Arc<dyn Provider> = Arc::new(NeverProvider);
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        ));
        let facade = RuntimeFacade::new(controller, Arc::clone(&services));
        facade.initialize().await.expect("facade should initialize");
        services
            .session_manager()
            .ensure_session("fault-thread", "Fault injection")
            .await
            .expect("test session should exist");
        (facade, services, directory)
    }

    async fn wait_for_flag(flag: &std::sync::atomic::AtomicBool) {
        timeout(Duration::from_secs(2), async {
            loop {
                if flag.load(Ordering::Acquire) {
                    return;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("worker should finish within the test deadline");
    }

    async fn wait_for_pending_events(facade: &RuntimeFacade, control: &RunControl) {
        // Shared by the shutdown-compensation tests. The requirement is unchanged
        // (accounting must converge to zero); only the harness budget is widened.
        //
        // The budget has to clear the supervisor's durable compensation write:
        // the last marker release (spawn_event_worker) happens *after*
        // compensate_lifecycle, so convergence is serialized behind one SQLite
        // write whose worst-case wait is the 5s busy_timeout / 5s
        // WORKER_STOP_TIMEOUT. A 2s deadline is therefore structurally short,
        // and measured convergence has a ~2.25s outlier mode (~9% of runs).
        // CPU contention was not the cause.
        let observed = timeout(Duration::from_secs(10), async {
            loop {
                if facade.pending_events.load(Ordering::Acquire) == 0 {
                    return 0u64;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| facade.pending_events.load(Ordering::Acquire));
        // Named locals only. A positional arg list silently shifted every label
        // by one when the ACCT block was prepended, which made the diagnostic
        // print real values under the wrong names.
        let acct = [
            ACCT[0].load(Ordering::Acquire),
            ACCT[1].load(Ordering::Acquire),
            ACCT[2].load(Ordering::Acquire),
            ACCT[3].load(Ordering::Acquire),
            ACCT[4].load(Ordering::Acquire),
        ];
        let failure_pending = control.failure_pending.load(Ordering::Acquire);
        let event_failed = control.event_failed.load(Ordering::Acquire);
        let worker_stop = control.worker_stop.load(Ordering::Acquire);
        let compensation_failed = control.event_compensation_failed.load(Ordering::Acquire);
        let handed_off = control.lifecycle_handed_off.load(Ordering::Acquire);
        let terminal = control.terminal_claimed.load(Ordering::Acquire);
        let exec_active = control.execution_active.load(Ordering::Acquire);
        let tx_closed = control.event_tx.is_closed();
        let agent_done = control.agent_done_flag.load(Ordering::Acquire);
        let worker_done = control.worker_done_flag.load(Ordering::Acquire);
        let controls = facade.controls.read().await.len();
        assert_eq!(
            observed, 0,
            "still pending: {observed} acct: {acct:?} failure_pending: {failure_pending} event_failed: {event_failed} worker_stop: {worker_stop} compensation_failed: {compensation_failed} handed_off: {handed_off} terminal: {terminal} exec_active: {exec_active} tx_closed: {tx_closed} agent_done: {agent_done} worker_done: {worker_done} controls: {controls}"
        );
    }

    async fn start_never_run(facade: &Arc<RuntimeFacade>) -> RunAccepted {
        facade
            .start(claw_api::CommandRequest {
                thread_id: "fault-thread".to_string(),
                request_id: uuid::Uuid::new_v4().to_string(),
                user_message: "exercise lifecycle compensation".to_string(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
            })
            .await
            .expect("test request should be accepted")
    }

    /// A control whose agent worker is parked inside its provider call.
    ///
    /// `NeverProvider` never returns, so the run emits its `Accepted` event and
    /// then nothing. That is exactly the window every interleaving below lives
    /// in: the agent has not yet published its message list, and the event
    /// worker is free to run one event at a time against it.
    async fn started_control(facade: &Arc<RuntimeFacade>) -> Arc<RunControl> {
        let accepted = start_never_run(facade).await;
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        wait_for_sequence(&control, 1).await;
        control
    }

    /// Wait until the event worker has durably persisted `sequence` events.
    async fn wait_for_sequence(control: &Arc<RunControl>, sequence: u64) {
        timeout(Duration::from_secs(10), async {
            loop {
                if control.snapshot.lock().await.sequence >= sequence {
                    return;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("event worker should persist sequence {sequence}"));
    }

    fn durable_record(services: &Arc<RuntimeServices>, run_id: &str) -> crate::RequestRecord {
        futures::executor::block_on(async {
            services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, run_id)
                .await
                .expect("durable request should remain queryable")
                .expect("durable request should exist")
        })
    }

    /// An escalated ECC cycle, as `Agent::process_*` publishes it on the error
    /// path for an uncertain side effect (`recovery_required` in the
    /// observation) -- this is the real producer of the stale `Running`
    /// projection, and `spawn_agent_run` maps `Escalated` to a
    /// `RecoveryRequired` lifecycle state.
    fn escalated_cycle(control: &RunControl) -> EccCycleProjection {
        let closure = crate::intelligence::EccLoop::evaluate(
            &crate::intelligence::EccObservation {
                response_chars: 0,
                reflection_issue: false,
                revision_applied: false,
                tool_failures: 1,
                recovery_required: true,
                context_tokens: 0,
                context_budget: 4096,
                env_success: None,
                env_evidence: Vec::new(),
            },
            crate::intelligence::ModelCapabilities::for_runtime(4096, 512, false),
        );
        assert_eq!(closure.stage, EccStage::Escalated);
        ecc_projection(control, closure, None)
    }

    fn tool_conversation(tool_name: &str, action_id: &str) -> Vec<Message> {
        vec![
            Message {
                role: claw_api::Role::User,
                content: "run the tool".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: String::new(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![claw_api::ToolCall {
                    id: action_id.to_string(),
                    function: claw_api::FunctionCall {
                        name: tool_name.to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
            },
            Message {
                role: claw_api::Role::Tool,
                content: "tool result".to_string(),
                name: Some(tool_name.to_string()),
                tool_call_id: Some(action_id.to_string()),
                tool_calls: None,
            },
        ]
    }

    /// Order-independence for `pending_action`.
    ///
    /// A run with an uncertain side effect has two producers for the same
    /// projection: the agent's ECC failure cycle (which carries no action
    /// identity) and the `RecoveryRequired` event (which does). Whichever the
    /// event worker dequeues first, the run must never publish an
    /// operator-gated state that an operator cannot act on, and it must end up
    /// holding the recovery action identity.
    ///
    /// The interleaving is built explicitly -- the escalated ECC event is queued
    /// and persisted *before* the `RecoveryRequired` event is even sent --
    /// because the real race is a producer-order race, and a test that merely
    /// "runs it once" cannot fail on the bug it is meant to pin.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn uncertain_run_keeps_its_recovery_action_under_ecc_interleaving() {
        let (facade, services, _directory) = test_facade().await;
        let control = started_control(&facade).await;
        let cycle = escalated_cycle(&control);

        // Producer order 1: the agent's ECC failure cycle lands first and, on
        // the buggy path, published `RecoveryRequired` with no action identity.
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::RecoveryRequired,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle),
            },
            ecc: None,
            action_id: None,
        }));
        wait_for_sequence(&control, 2).await;
        {
            let snapshot = control.snapshot.lock().await;
            assert!(
                !snapshot.state.requires_operator(),
                "an ECC cycle carries no action identity, so it must not gate the run: got {:?}",
                snapshot.state
            );
            assert!(!snapshot.recovery_required);
        }

        // Producer order 2: the authoritative event, then a *later* stale event
        // from the same interrupted iteration. The stale event must not take the
        // gate down, and must not take the action with it.
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::RecoveryRequired,
            kind: RuntimeEventKind::RecoveryRequired {
                action_id: "call-7".to_string(),
                tool_name: "effectful-tool".to_string(),
            },
            ecc: None,
            action_id: Some("call-7".to_string()),
        }));
        wait_for_sequence(&control, 3).await;
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::ToolCompleted {
                action_id: "call-7".to_string(),
                tool_name: "effectful-tool".to_string(),
                output: "late".to_string(),
                is_error: false,
            },
            ecc: None,
            action_id: Some("call-7".to_string()),
        }));
        wait_for_sequence(&control, 4).await;

        let snapshot = control.snapshot.lock().await;
        assert_eq!(snapshot.state, RunLifecycleState::RecoveryRequired);
        assert!(snapshot.recovery_required);
        let action = snapshot
            .pending_action
            .as_ref()
            .expect("an uncertain run must retain its graph action identity");
        assert_eq!(action.tool_name, "effectful-tool");
        assert_eq!(action.action_id, "call-7");
        assert_eq!(
            action.run_id,
            format!("agent:{}:tool:call-7", snapshot.trace_id),
            "the recovery action must address the durable graph run"
        );
        drop(snapshot);

        // The durable row is what survives a restart, so it carries the same
        // invariant rather than only the in-memory projection.
        let record = durable_record(&services, &control.run_id);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        let stored = record
            .recovery_action
            .as_ref()
            .expect("the durable recovery row must retain its action identity");
        assert_eq!(stored.tool_name, "effectful-tool");
        assert_eq!(stored.action_id, "call-7");

        drop(control);
        facade
            .shutdown()
            .await
            .expect("ownership regression run should shut down cleanly");
    }

    /// The reverse order of the same two producers must reach the same place.
    ///
    /// This is the interleaving that loses the action outright when
    /// `pending_action` carries an inherited snapshot value instead of a
    /// declared intent: the authoritative event has already stored its action
    /// when the stale cycle is prepared.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_ecc_after_recovery_does_not_erase_the_stored_action() {
        let (facade, services, _directory) = test_facade().await;
        let control = started_control(&facade).await;
        let cycle = escalated_cycle(&control);

        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::RecoveryRequired,
            kind: RuntimeEventKind::RecoveryRequired {
                action_id: "call-9".to_string(),
                tool_name: "effectful-tool".to_string(),
            },
            ecc: None,
            action_id: Some("call-9".to_string()),
        }));
        wait_for_sequence(&control, 2).await;
        // A late `Running` cycle from the iteration that was already gated.
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle),
            },
            ecc: None,
            action_id: None,
        }));
        wait_for_sequence(&control, 3).await;

        let snapshot = control.snapshot.lock().await;
        assert_eq!(snapshot.state, RunLifecycleState::RecoveryRequired);
        let action = snapshot
            .pending_action
            .as_ref()
            .expect("a stale ECC cycle must not erase the stored recovery action");
        assert_eq!(action.action_id, "call-9");
        drop(snapshot);

        let record = durable_record(&services, &control.run_id);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        assert!(
            record.recovery_action.is_some(),
            "a stale ECC cycle must not erase the durable recovery action"
        );

        drop(control);
        facade
            .shutdown()
            .await
            .expect("ownership regression run should shut down cleanly");
    }

    /// `pending_action` also has writers outside the event worker.
    ///
    /// `enter_event_recovery` and the agent worker's supervisor publish a
    /// recovery action straight into the snapshot when the event worker cannot
    /// finish, and the event worker may already hold an event it prepared before
    /// that happened. A kind with no intent for the field must leave whatever the
    /// compensation published alone; republishing the value it happened to read
    /// while preparing is how a durable recovery row ends up with no action.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_event_does_not_erase_an_action_compensated_mid_flight() {
        let (facade, services, _directory) = test_facade().await;
        let control = started_control(&facade).await;
        let cycle = escalated_cycle(&control);

        // Prepared while the run still has no action at all.
        let prepared = facade
            .prepare_runtime_event(
                &control,
                PendingEvent {
                    state: RunLifecycleState::Running,
                    kind: RuntimeEventKind::EccUpdated {
                        cycle: Box::new(cycle),
                    },
                    ecc: None,
                    action_id: None,
                },
            )
            .await;

        // The compensation path publishes the action mid-flight.
        let compensated = ActionSummary {
            run_id: format!("agent:{}:tool:call-3", control.trace_id),
            action_id: "call-3".to_string(),
            tool_name: "effectful-tool".to_string(),
            reason: "uncertain side effect requires operator recovery".to_string(),
        };
        control.snapshot.lock().await.pending_action = Some(compensated.clone());
        facade
            .persist_runtime_event(&control, &prepared)
            .await
            .expect("the cycle should persist");

        let snapshot = control.snapshot.lock().await;
        assert_eq!(
            snapshot.pending_action.as_ref(),
            Some(&compensated),
            "an event with no intent must not erase the compensated action"
        );
        drop(snapshot);
        assert_eq!(
            durable_record(&services, &control.run_id).recovery_action,
            Some(compensated),
            "the durable action must survive an event that has no intent for it"
        );

        drop(control);
        facade
            .shutdown()
            .await
            .expect("ownership regression run should shut down cleanly");
    }

    /// `messages` is owned by the agent worker's direct write.
    ///
    /// The agent worker publishes the provider's whole conversation into the
    /// snapshot the moment its call returns, while the event worker is still
    /// draining events that were queued during the call and were prepared against
    /// the pre-call (empty) list. The interleaving here is that exact one: the
    /// event is *prepared* first, the agent worker writes next, and only then does
    /// the prepared event persist.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prepared_event_does_not_truncate_the_agent_message_list() {
        let (facade, services, _directory) = test_facade().await;
        let control = started_control(&facade).await;

        let prepared = facade
            .prepare_runtime_event(
                &control,
                PendingEvent {
                    state: RunLifecycleState::Running,
                    kind: RuntimeEventKind::ToolCompleted {
                        action_id: "call-1".to_string(),
                        tool_name: "effectful-tool".to_string(),
                        output: "done".to_string(),
                        is_error: false,
                    },
                    ecc: None,
                    action_id: Some("call-1".to_string()),
                },
            )
            .await;
        // The agent worker's own write, exactly as `spawn_agent_run` performs it.
        control.snapshot.lock().await.messages = tool_conversation("effectful-tool", "call-1");
        facade
            .persist_runtime_event(&control, &prepared)
            .await
            .expect("the tool completion should persist");

        let conversation = tool_conversation("effectful-tool", "call-1");
        let snapshot = control.snapshot.lock().await;
        assert_eq!(
            snapshot.messages, conversation,
            "a stale event must not roll the conversation back"
        );
        drop(snapshot);
        assert_eq!(
            durable_record(&services, &control.run_id).messages,
            conversation,
            "a stale event must not roll the durable conversation back either"
        );

        // The terminal event appends to the conversation the agent owns rather
        // than replacing it with a list built from a stale read.
        let completed = facade
            .prepare_runtime_event(
                &control,
                PendingEvent {
                    state: RunLifecycleState::CompletedPendingAck,
                    kind: RuntimeEventKind::Completed {
                        message: Message {
                            role: claw_api::Role::Assistant,
                            content: "final answer".to_string(),
                            name: None,
                            tool_call_id: None,
                            tool_calls: None,
                        },
                    },
                    ecc: None,
                    action_id: None,
                },
            )
            .await;
        facade
            .persist_runtime_event(&control, &completed)
            .await
            .expect("the completion should persist");

        let mut expected = conversation;
        expected.push(Message {
            role: claw_api::Role::Assistant,
            content: "final answer".to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        assert_eq!(control.snapshot.lock().await.messages, expected);
        assert_eq!(
            durable_record(&services, &control.run_id).messages,
            expected
        );

        drop(control);
        facade
            .shutdown()
            .await
            .expect("ownership regression run should shut down cleanly");
    }

    /// An escalated cycle has to reach the durable `ecc_cycles` table.
    ///
    /// `SessionManager::persist_runtime_event` only writes the cycle when the
    /// event carries `ecc: Some(..)` -- the in-memory projection is written
    /// unconditionally, so the durable half of an ECC event can disappear while
    /// every in-memory assertion still passes. `spawn_agent_run` is the only
    /// producer that fills that field; this test sends the identical event, and
    /// then reads the run back through the two public entry points every
    /// operator surface uses (`RunCenterPanel` renders from these, not from the
    /// snapshot), so an operator signal that never landed cannot pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn escalated_ecc_cycle_is_readable_after_the_event_worker_persists_it() {
        let (facade, _services, _directory) = test_facade().await;
        let control = started_control(&facade).await;
        let cycle = escalated_cycle(&control);

        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::RecoveryRequired,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle.clone()),
            },
            ecc: Some(cycle.clone()),
            action_id: None,
        }));

        // Wait for the durable row itself rather than for an internal sequence
        // number. `snapshot.sequence` is also advanced by `enter_event_recovery`
        // when a persist fails, and the baseline before this test is not fixed
        // because NeverProvider may or may not publish its own event first, so
        // a sequence-based wait could return before this event was durable.
        // Polling the same read an operator surface performs keeps the wait
        // honest; removing the durable write still fails, by timeout.
        let stored = timeout(Duration::from_secs(10), async {
            loop {
                if let Some(found) = facade
                    .get_ecc_cycle(&control.run_id)
                    .await
                    .expect("the durable cycle query should succeed")
                {
                    break found;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("an escalated cycle must survive the durable event path");
        assert_eq!(stored.stage, EccStage::Escalated);
        assert_eq!(stored.run_id, control.run_id);
        assert_eq!(stored.request_id, control.request.request_id);
        assert_eq!(stored.cycle_id, cycle.cycle_id);
        assert_eq!(
            stored.review_status,
            EccReviewStatus::NotRequired,
            "the stored review status must be the one the run published"
        );
        assert_eq!(stored.candidate_reference, None);
        assert_eq!(
            stored.audit_reference, cycle.audit_reference,
            "an escalated cycle must keep the audit reference a reviewer follows"
        );
        assert!(
            stored
                .signals
                .contains(&claw_api::EccSignal::RecoveryRequired),
            "the durable signals must still show what escalated this cycle: {:?}",
            stored.signals
        );
        assert!(
            stored.corrected_at.is_some(),
            "a cycle past `observed` must carry its correction timestamp"
        );

        let listed = facade
            .list_ecc_cycles()
            .await
            .expect("the durable cycle listing should succeed");
        assert!(
            listed.contains(&stored),
            "the run-center listing must return the same durable cycle: {listed:?}"
        );

        drop(control);
        facade
            .shutdown()
            .await
            .expect("ecc persistence run should shut down cleanly");
    }

    /// The recovery gate must survive a stale event that proposes ordinary
    /// progress -- `Accepted` as well as `Running`.
    ///
    /// `Accepted` reaches `owned_lifecycle_state` from two producers: the
    /// control's own first event and the `StepEvent::Started` of an agent
    /// iteration that began before the run was gated. No operator action can
    /// legitimately produce it after the gate, because `RuntimeFacade::resume`
    /// accepts `WaitingConfirmation` only -- so there is no legitimate
    /// transition this rule could be blocking, and the gate must hold. The
    /// terminal states stay reachable so `cancel` can still reconcile an
    /// uncertain run; a gate that also blocked those would strand the run.
    #[test]
    fn a_recovery_gated_run_rejects_a_stale_accepted_or_running_event() {
        assert_eq!(
            owned_lifecycle_state(
                RunLifecycleState::RecoveryRequired,
                RunLifecycleState::Accepted,
                &RuntimeEventKind::Accepted,
            ),
            RunLifecycleState::RecoveryRequired,
            "a stale Accepted event must not take the recovery gate down"
        );
        assert_eq!(
            owned_lifecycle_state(
                RunLifecycleState::RecoveryRequired,
                RunLifecycleState::Running,
                &RuntimeEventKind::ToolCompleted {
                    action_id: "call-1".to_string(),
                    tool_name: "effectful-tool".to_string(),
                    output: "late".to_string(),
                    is_error: false,
                },
            ),
            RunLifecycleState::RecoveryRequired,
            "a stale tool result must not take the recovery gate down"
        );
        assert_eq!(
            owned_lifecycle_state(
                RunLifecycleState::RecoveryRequired,
                RunLifecycleState::Cancelled,
                &RuntimeEventKind::Cancelled {
                    reason: "cancelled by operator".to_string(),
                },
            ),
            RunLifecycleState::Cancelled,
            "a cancellation must still be able to reconcile a gated run"
        );
    }

    #[tokio::test]
    async fn abandoned_event_queue_releases_pending_accounting() {
        let pending_events = Arc::new(AtomicU64::new(0));
        let flush_notify = Arc::new(Notify::new());
        let (tx, rx) = mpsc::channel(1);
        tx.send(QueuedEvent {
            event: PendingEvent {
                state: RunLifecycleState::Running,
                kind: RuntimeEventKind::Token {
                    content: "pending".to_string(),
                },
                ecc: None,
                action_id: None,
            },
            _pending: PendingEventGuard::new(
                Arc::clone(&pending_events),
                Arc::clone(&flush_notify),
                1,
            ),
        })
        .await
        .expect("bounded test queue accepts one event");
        assert_eq!(pending_events.load(Ordering::Acquire), 1);

        // Aborting the event worker drops its receiver. Queued guards must then
        // repair the global count without depending on worker cleanup code.
        drop(rx);
        assert_eq!(pending_events.load(Ordering::Acquire), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn aborted_event_worker_is_durably_compensated() {
        let (facade, services, _directory) = test_facade().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .expect("the bounded fault script should be accepted");
        let accepted = start_never_run(&facade).await;
        faults.wait_until_blocked().await;

        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        facade.abort_event_worker(&control);
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_flag(&control.agent_done_flag).await;
        faults.clear();
        wait_for_pending_events(&facade, &control).await;

        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);
        assert_eq!(record.last_sequence, 0);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);
        drop(control);

        facade
            .shutdown()
            .await
            .expect("compensated run should allow clean shutdown");
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Closed);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn late_failure_marker_after_supervisor_drain_is_released() {
        let (facade, services, _directory) = test_facade().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .expect("the bounded fault script should be accepted");
        let accepted = start_never_run(&facade).await;
        faults.wait_until_blocked().await;

        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        let hook = Arc::new(EventWorkerMarkerHook {
            after_initial_drain: Notify::new(),
            release_after_initial_drain: Notify::new(),
        });
        control.install_marker_test_hook(Arc::clone(&hook));
        facade.abort_event_worker(&control);

        timeout(Duration::from_secs(2), hook.after_initial_drain.notified())
            .await
            .expect("event supervisor should reach the controlled marker window");
        assert!(!control.worker_done_flag.load(Ordering::Acquire));
        assert!(
            !control.send_event(PendingEvent {
                state: RunLifecycleState::Accepted,
                kind: RuntimeEventKind::Accepted,
                ecc: None,
                action_id: None,
            }),
            "a sender racing an aborted worker should observe a closed event stream"
        );
        // No exact `pending_events` count is asserted here on purpose: at the
        // marker window the supervisor has released the failure marker but
        // unrelated in-flight `PendingEventGuard`s may still be alive, so the
        // value is not a deterministic invariant. The convergence requirement
        // that actually matters is asserted after the release below.

        hook.release_after_initial_drain.notify_one();
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_flag(&control.agent_done_flag).await;
        faults.clear();
        wait_for_pending_events(&facade, &control).await;

        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
        drop(control);

        facade
            .shutdown()
            .await
            .expect("compensated run should allow clean shutdown");
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Closed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn exhausted_event_persistence_stops_agent_and_converges_recovery_snapshot() {
        let (facade, services, _directory) = test_facade().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[
                crate::session::LifecycleWriteFault::FailBeforeSql,
                crate::session::LifecycleWriteFault::FailBeforeSql,
                crate::session::LifecycleWriteFault::FailBeforeSql,
            ])
            .expect("the bounded retry-exhaustion script should be accepted");
        let accepted = start_never_run(&facade).await;
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should retain its recovery control");

        wait_for_flag(&control.worker_done_flag).await;
        wait_for_flag(&control.agent_done_flag).await;
        wait_for_pending_events(&facade, &control).await;

        let snapshot = facade
            .get_run_snapshot(&accepted.run_id)
            .await
            .expect("recovery snapshot should remain readable");
        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(snapshot.state, RunLifecycleState::RecoveryRequired);
        assert!(snapshot.recovery_required);
        assert_eq!(snapshot.sequence, record.last_sequence);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);

        drop(control);
        facade
            .shutdown()
            .await
            .expect("durably recovered event failure should allow clean shutdown");
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Closed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn aborted_failed_event_stream_releases_failure_marker() {
        let (facade, services, _directory) = test_facade().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .expect("the bounded fault script should be accepted");
        let accepted = start_never_run(&facade).await;
        faults.wait_until_blocked().await;

        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        control.fail_event_stream("test event stream failure");
        assert!(control.failure_pending.load(Ordering::Acquire));
        facade.abort_event_worker(&control);
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_flag(&control.agent_done_flag).await;
        faults.clear();
        // `worker_done_flag` is published before `drop(control.take_failure_marker())`
        // runs, and the two statements are adjacent with no await between them.
        // On a multi-thread runtime the test thread can be scheduled in that gap,
        // so settle the accounting before asserting on it -- otherwise the next
        // two assertions observe the pre-drop state.
        wait_for_pending_events(&facade, &control).await;

        assert!(!control.failure_pending.load(Ordering::Acquire));
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);

        drop(control);
        facade
            .shutdown()
            .await
            .expect("compensated event failure should allow clean shutdown");
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Closed);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_compensation_keeps_quiescing_until_storage_recovers() {
        let (facade, services, directory) = test_facade().await;
        let database_path = directory.path().join("memory.sqlite3");
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[
                crate::session::LifecycleWriteFault::BlockBeforeSql,
                crate::session::LifecycleWriteFault::FailBeforeSql,
            ])
            .expect("the bounded two-step fault script should be accepted");
        let accepted = start_never_run(&facade).await;
        faults.wait_until_blocked().await;

        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        facade.abort_event_worker(&control);
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_pending_events(&facade, &control).await;
        faults.clear();

        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Accepted);
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Quiescing);
        assert_eq!(
            facade.pending_events.load(Ordering::Acquire),
            0,
            "aborting the event worker must release every queued event"
        );
        drop(control);

        facade
            .shutdown_with_deadline(Duration::from_millis(100))
            .await
            .expect("shutdown retry should compensate after storage recovers");
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Closed);
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);
        drop(facade);
        drop(services);
        let reopened = crate::SessionManager::open(&database_path)
            .await
            .expect("recovered database should be reopenable");
        let recovered = reopened
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("recovered request should remain queryable")
            .expect("recovered request should exist");
        assert_eq!(recovered.lifecycle_state, RunLifecycleState::Failed);
        reopened.close().await;
    }

    /// A2 regression: a compensating write must not be rejected by its own
    /// stale expected sequence.
    ///
    /// The event worker can commit a durable sequence after the in-memory
    /// snapshot has been read. The compensation then carries an expected
    /// cursor the durable row already passed, and the fail-closed guard refuses
    /// it — leaving the run non-terminal. The compensation must re-observe the
    /// durable cursor and retry, while the guard itself stays unchanged.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lifecycle_compensation_retries_an_already_advanced_durable_cursor() {
        let (facade, services, _directory) = test_facade().await;
        let accepted = start_never_run(&facade).await;
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        // Stop the presentation worker first so only this test advances the
        // durable cursor; the run itself stays in flight.
        facade.stop_control_worker(&control);
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_pending_events(&facade, &control).await;

        // Reproduce the interleaving deterministically: a competing durable
        // write lands first, so the in-memory snapshot this compensation reads
        // is already behind the durable cursor.
        let (stale_sequence, messages) = {
            let snapshot = control.snapshot.lock().await;
            (snapshot.sequence, snapshot.messages.clone())
        };
        services
            .session_manager()
            .update_request_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: &accepted.thread_id,
                request_id: &accepted.request_id,
                lifecycle_state: RunLifecycleState::Running,
                sequence: stale_sequence + 1,
                messages: &messages,
                ack_required: false,
                recovery_action: None,
            })
            .await
            .expect("a competing durable write should advance the cursor");

        facade
            .compensate_lifecycle(
                control.as_ref(),
                crate::RequestLifecycleUpdate {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: &accepted.thread_id,
                    request_id: &accepted.request_id,
                    lifecycle_state: RunLifecycleState::Failed,
                    sequence: stale_sequence,
                    messages: &messages,
                    ack_required: false,
                    recovery_action: None,
                },
            )
            .await
            .expect("compensation must not be rejected by its own stale sequence");

        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);
        assert!(
            record.last_sequence > stale_sequence,
            "the retry must adopt the observed durable cursor, not invent one: {}",
            record.last_sequence
        );

        // The blocking provider keeps its agent worker alive, so shutdown is
        // out of scope for this test; the durable assertions above are the
        // contract under test.
        drop(control);
        drop(facade);
        drop(services);
    }

    /// The sequence guard itself must stay fail-closed: a compensation that is
    /// genuinely behind a terminal row is still refused, never silently
    /// reopening a cancelled/completed/failed request.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lifecycle_compensation_does_not_reopen_a_terminal_row() {
        let (facade, services, _directory) = test_facade().await;
        let accepted = start_never_run(&facade).await;
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .expect("started run should have an in-memory control");
        facade.stop_control_worker(&control);
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_pending_events(&facade, &control).await;

        let (stale_sequence, messages) = {
            let snapshot = control.snapshot.lock().await;
            (snapshot.sequence, snapshot.messages.clone())
        };
        services
            .session_manager()
            .update_request_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: &accepted.thread_id,
                request_id: &accepted.request_id,
                lifecycle_state: RunLifecycleState::Cancelled,
                sequence: stale_sequence + 1,
                messages: &messages,
                ack_required: false,
                recovery_action: None,
            })
            .await
            .expect("terminal durable write should be accepted");

        let error = facade
            .compensate_lifecycle(
                control.as_ref(),
                crate::RequestLifecycleUpdate {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: &accepted.thread_id,
                    request_id: &accepted.request_id,
                    lifecycle_state: RunLifecycleState::Failed,
                    sequence: stale_sequence,
                    messages: &messages,
                    ack_required: false,
                    recovery_action: None,
                },
            )
            .await
            .expect_err("a compensation must never reopen a terminal request");
        assert!(
            error.to_string().contains("stale lifecycle update"),
            "unexpected compensation error: {error}"
        );

        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Cancelled);
        assert_eq!(record.last_sequence, stale_sequence + 1);
        // No shutdown assertion here on purpose: this control is deliberately
        // left describing a run the durable ledger has already cancelled, so
        // shutdown legitimately reports that it cannot compensate. The point of
        // this test is only that the retry never reopens a terminal row.
        drop(control);
        drop(facade);
        drop(services);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_uses_one_grace_deadline_for_multiple_controls() {
        let (facade, services, _directory) = test_facade().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .expect("the bounded fault script should be accepted");
        let _blocked = start_never_run(&facade).await;
        faults.wait_until_blocked().await;
        let _second = start_never_run(&facade).await;

        let started = Instant::now();
        facade
            .shutdown_with_deadline(Duration::from_millis(20))
            .await
            .expect("shutdown should abort and durably compensate every control");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "multiple controls exceeded the shared shutdown budget: {elapsed:?}"
        );
        assert_eq!(*facade.phase.read().await, LifecyclePhase::Closed);
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
    }

    #[test]
    fn explicit_custom_models_do_not_require_live_discovery() {
        let mut config = claw_config::Config::default();
        config.agent.model = "step-3.7-flash".to_string();
        config
            .providers
            .custom
            .push(claw_config::CustomProviderConfig {
                name: "stepfun".to_string(),
                display_name: "StepFun".to_string(),
                base_url: "https://example.invalid/v1".to_string(),
                api_key: None,
                model: "step-3.7-flash".to_string(),
                api_format: "openai".to_string(),
                enabled: true,
                models: vec!["step-3.7-flash".to_string(), "step-router-v1".to_string()],
            });

        assert_eq!(
            configured_custom_models(&config),
            Some(vec![
                "step-3.7-flash".to_string(),
                "step-router-v1".to_string()
            ])
        );
    }

    #[test]
    fn configured_models_are_only_a_discovery_fallback() {
        let fallback = vec!["step-3.7-flash".to_string(), "step-router-v1".to_string()];
        let discovered = vec!["live-model".to_string()];

        let live_models =
            resolve_model_discovery(Ok(discovered.clone()), Some(fallback.clone())).unwrap();
        assert_eq!(live_models, discovered);

        let fallback_models = resolve_model_discovery(
            Err(ClawError::Config("model discovery unavailable".to_string())),
            Some(fallback.clone()),
        )
        .unwrap();
        assert_eq!(fallback_models, fallback);
    }
}
