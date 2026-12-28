//! Shared presentation-neutral runtime facade.
//!
//! CLI, TUI, and GUI use this module as the only request boundary. It owns
//! request idempotency, ordered lifecycle events, durable projections, and the
//! shutdown drain. Presentation layers only translate these results into
//! terminal or Tauri/React interactions.

use crate::budget::{
    ActivePermit, AdmissionBudget, AdmissionSnapshot, WaitingPermit, wait_for_permit,
};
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
    Action, ActionSummary, BudgetPhase, ClawError, CommandRequest, ConfigUpdateResult,
    EccCycleProjection, EccReviewDecision, EccReviewStatus, EccStage, ExecutionRequest,
    GovernanceDecision, GovernanceDomain, GovernanceProposal, GovernanceStatus, LifecyclePhase,
    Message, PolicyDecision, Projection, ProjectionState, RunInput, RunLifecycleState, RunSnapshot,
    RuntimeErrorInfo, RuntimeEvent, RuntimeEventKind, RuntimeLifecycleSnapshot, StepEvent,
    TaskBudget, ToolCall, ToolSemantics,
};
use futures::FutureExt;
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex as StdMutex, Weak,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::time::Instant;
use thiserror::Error;
use tokio::sync::{Mutex, Notify, RwLock, broadcast, mpsc, oneshot, watch};
use tokio::time::{Duration, Instant as TokioInstant, sleep, timeout_at};

const RUNTIME_NAMESPACE: &str = "runtime";
const EVENT_QUEUE_CAPACITY: usize = 1024;
/// Shared bounded wait for a cancel reply's mandatory projections to settle.
/// Ok-implies-durable never waits unbounded, and every wait site must use the
/// same budget so a repeated cancel cannot wait longer than the first.
const CANCEL_DURABILITY_WAIT: Duration = Duration::from_secs(10);
const EVENT_PERSIST_RETRIES: usize = 3;
/// Bounded compare-and-set retries for a compensating lifecycle write.
const LIFECYCLE_CAS_RETRIES: usize = 4;
const TOKEN_ACCUMULATOR_CAPACITY: usize = 64 * 1024;
const TOKEN_BATCH_BYTES: usize = 4 * 1024;
const TOKEN_BATCH_INTERVAL_MS: u64 = 16;
const MAX_INFLIGHT_ACTIONS: usize = 64;
const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

async fn wait_for_confirmation_projection(received: oneshot::Receiver<()>) -> bool {
    received.await.is_ok()
}

#[cfg(all(feature = "robot", unix))]
/// Drive an admitted/execution future under an opaque stop reservation.
///
/// Faithfully relocates the original stop-handoff select: cancel signal,
/// reservation revocation/deadline, or the awaited future itself. The generic
/// helper keeps `F::Output` (admission `Result` and spawn `()` both supported)
/// while the host holds only the opaque `ExtensionStopHandle`.
async fn drive_with_stop<F: std::future::Future>(
    handle: Arc<dyn claw_api::extension::ExtensionStopHandle>,
    future: F,
    cancellation: Option<watch::Receiver<bool>>,
) -> F::Output {
    let mut wait_revoked = handle.wait_revoked();
    let cancelled = async move {
        if let Some(mut cancellation) = cancellation {
            loop {
                if *cancellation.borrow_and_update() {
                    return;
                }
                if cancellation.changed().await.is_err() {
                    break;
                }
            }
        }
        std::future::pending::<()>().await;
    };
    tokio::pin!(future);
    tokio::select! {
        biased;
        () = cancelled => { handle.revoke(); future.await }
        () = &mut wait_revoked => { handle.revoke(); future.await }
        result = &mut future => result,
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RunAccepted {
    pub thread_id: String,
    pub request_id: String,
    pub run_id: String,
    pub trace_id: String,
    pub agent_id: String,
    pub snapshot_fingerprint: String,
    pub replay: bool,
    /// Fixed retry-window expiry; absent for legacy records with unknown expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_expires_at: Option<String>,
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

/// A start failure with the outcome of this admission attempt.
#[derive(Debug, Error)]
#[error("{error}")]
pub struct RunStartError {
    /// The original shared error, without changing its classification.
    #[source]
    pub error: RuntimeFacadeError,
    /// This attempt ended without creating a durable request. This does not
    /// settle an earlier uncertain attempt with the same request identity.
    pub request_not_admitted: bool,
}

impl RunStartError {
    fn rejected(error: impl Into<RuntimeFacadeError>) -> Self {
        Self {
            error: error.into(),
            request_not_admitted: true,
        }
    }
}

impl From<RuntimeFacadeError> for RunStartError {
    fn from(error: RuntimeFacadeError) -> Self {
        Self {
            error,
            request_not_admitted: false,
        }
    }
}

impl From<ClawError> for RunStartError {
    fn from(error: ClawError) -> Self {
        RuntimeFacadeError::from(error).into()
    }
}

impl From<RuntimeControllerError> for RunStartError {
    fn from(error: RuntimeControllerError) -> Self {
        RuntimeFacadeError::from(error).into()
    }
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

impl PendingEvent {
    fn interruption(error: &ClawError) -> Option<Self> {
        let (state, kind, run_id) = match error {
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
                run_id,
            ),
            ClawError::RecoveryRequired {
                run_id,
                action_id,
                tool_name,
                ..
            } => (
                RunLifecycleState::RecoveryRequired,
                RuntimeEventKind::RecoveryRequired {
                    action_id: action_id.clone(),
                    tool_name: tool_name.clone(),
                },
                run_id,
            ),
            ClawError::ContextRecoveryRequired { .. } => {
                return Some(Self {
                    state: RunLifecycleState::RecoveryRequired,
                    kind: RuntimeEventKind::Failed {
                        error: RuntimeErrorInfo::from_error(error),
                    },
                    ecc: None,
                    action_id: None,
                });
            }
            _ => return None,
        };
        Some(Self {
            state,
            kind,
            ecc: None,
            action_id: Some(run_id.clone()),
        })
    }
}

struct QueuedEvent {
    event: PendingEvent,
    _pending: Arc<PendingEventGuard>,
    work: Option<EventPermit>,
    completed: Option<oneshot::Sender<()>>,
}

#[derive(Clone)]
enum EventPermit {
    Request(claw_api::budget::WorkReservation),
    Control(Arc<ActivePermit>),
}

struct EventFailure {
    reason: String,
    work: Option<EventPermit>,
}

enum ManagedAckError {
    RunNotFound(String),
    Rejected(ClawError),
    Incomplete(ClawError),
}

impl From<crate::session::ManagedEventError> for ManagedAckError {
    fn from(error: crate::session::ManagedEventError) -> Self {
        match error {
            crate::session::ManagedEventError::NotCommitted(error) => Self::Rejected(error),
            crate::session::ManagedEventError::Incomplete(error) => Self::Incomplete(error),
        }
    }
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
/// 3=from_existing (synthetic failure marker), 4=fail_event_stream manual add,
/// 5=owned retention task, 6=retention caller.
#[cfg(test)]
static ACCT: [AtomicU64; 7] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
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

fn quiesce_if_running(phase: &watch::Sender<LifecyclePhase>) {
    phase.send_if_modified(|current| {
        if *current != LifecyclePhase::Running {
            return false;
        }
        *current = LifecyclePhase::Quiescing;
        true
    });
}

fn spawn_owned_retention(
    session: Arc<crate::SessionManager>,
    days: u32,
    maximum: usize,
    phase: watch::Sender<LifecyclePhase>,
    deleted_total: Arc<AtomicU64>,
    pending: PendingEventGuard,
) -> tokio::sync::oneshot::Receiver<Result<usize, ClawError>> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = std::panic::AssertUnwindSafe(session.maintain_runtime_retention(
            RUNTIME_NAMESPACE,
            days,
            maximum,
        ))
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            Err(ClawError::Execution(
                "runtime retention task panicked".into(),
            ))
        });
        match &result {
            Ok(deleted) => {
                deleted_total.fetch_add(
                    u64::try_from(*deleted).unwrap_or(u64::MAX),
                    Ordering::AcqRel,
                );
            }
            Err(error) => {
                tracing::error!(%error, "runtime retention failed");
                quiesce_if_running(&phase);
            }
        }
        drop(pending);
        if sender.send(result).is_err() {
            tracing::debug!("runtime retention waiter was dropped");
        }
    });
    receiver
}

#[cfg(test)]
struct EventWorkerMarkerHook {
    after_initial_drain: Notify,
    release_after_initial_drain: Notify,
}

#[cfg(test)]
struct ControlRegistrationHook {
    reached: Notify,
    release: Notify,
}

#[cfg(test)]
struct ShutdownSnapshotHook {
    reached: Notify,
    release: Notify,
    terminal_waiting: Notify,
    pause_terminal: bool,
}

/// Teardown handles of the run's detached provider work, shared with the
/// run's agent. `worker` is the in-flight provider call: its abort handle
/// stops a call parked past the run's durable terminal state and its death
/// receiver resolves when the worker's future is dropped, i.e. once its work
/// reservation has released the run's admission permit (the worker never
/// sends, so the receiver resolves through closure alone). `marker` is the
/// dependency's uncertain-marker write spawned by the cancellation unwind;
/// awaiting it awaits the same release for that write's work reservation.
pub(crate) struct ProviderWorkerTeardown {
    pub(crate) worker: Option<(tokio::task::AbortHandle, oneshot::Receiver<()>)>,
    pub(crate) marker: Option<tokio::task::JoinHandle<()>>,
}

/// Shared registration slot the agent writes its in-flight provider work
/// into and the shutdown takeover path drains.
pub(crate) type ProviderWorkerTeardownSlot = Arc<std::sync::Mutex<Option<ProviderWorkerTeardown>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunAdmission {
    Ordinary,
    Diagnostic,
    Stop,
}

struct RequestAdmission {
    // An unpolled worker drops these in field order, before shutdown can take the writer.
    waiting: WaitingPermit,
    gate: tokio::sync::OwnedRwLockReadGuard<()>,
    mode: RunAdmission,
    generation: u64,
    claim_started: oneshot::Sender<()>,
    #[cfg(all(feature = "robot", unix))]
    stop_handoff_ready: oneshot::Sender<Arc<dyn claw_api::extension::ExtensionStopHandle>>,
}

struct RunControl {
    request: CommandRequest,
    run_id: String,
    trace_id: String,
    agent_id: String,
    _lease: RuntimeLease,
    agent: Arc<Mutex<Agent>>,
    visible_tool_names: Arc<std::collections::BTreeSet<String>>,
    session: Arc<crate::SessionManager>,
    task_budget: Option<TaskBudget>,
    projection_admission: StdMutex<Weak<ActivePermit>>,
    admission_mode: RunAdmission,
    dedupe_expires_at: Option<String>,
    event_tx: mpsc::Sender<QueuedEvent>,
    sequence: AtomicU64,
    cancelled: std::sync::atomic::AtomicBool,
    cancel_reason: Mutex<Option<String>>,
    cancellation_permit: StdMutex<Option<EventPermit>>,
    /// Durability waiters for the mandatory Cancelling/Cancelled projections:
    /// each entry completes when the event worker has persisted that
    /// projection. `cancel_control` awaits them (bounded) before returning the
    /// Ok reply so success implies durability, not merely "enqueued"
    /// (design doc §7.2/§7.4, 2026-11-14 diagnostic round).
    cancellation_persist_waiters: StdMutex<Vec<tokio::sync::oneshot::Receiver<()>>>,
    /// Conclusion of this control's latest cancellation durability wait:
    /// `true` when every waiter settled, `false` on any failure. Published
    /// with `cancellation_durability_epoch` + `cancellation_durability_concluded`
    /// so a repeated cancel can wait for the in-flight wait instead of
    /// asserting a success it has not earned (2026-11-15 执行书 §三 rule 1).
    cancellation_settled: std::sync::atomic::AtomicBool,
    cancellation_durability_epoch: std::sync::atomic::AtomicU64,
    cancellation_durability_concluded: tokio::sync::Notify,
    provider_cancel: Option<watch::Sender<bool>>,
    snapshot: Mutex<RunSnapshot>,
    pending_events: Arc<AtomicU64>,
    flush_notify: Arc<Notify>,
    event_failed: std::sync::atomic::AtomicBool,
    event_compensation_failed: std::sync::atomic::AtomicBool,
    agent_compensation_failed: std::sync::atomic::AtomicBool,
    failure_pending: std::sync::atomic::AtomicBool,
    failure_reason: StdMutex<Option<EventFailure>>,
    failure_notify: Notify,
    worker_stop: std::sync::atomic::AtomicBool,
    worker_stop_notify: Notify,
    worker_done: Notify,
    worker_done_flag: std::sync::atomic::AtomicBool,
    agent_done: Notify,
    agent_done_flag: std::sync::atomic::AtomicBool,
    agent_abort: StdMutex<Option<tokio::task::AbortHandle>>,
    event_abort: StdMutex<Option<tokio::task::AbortHandle>>,
    /// Shared with the run's agent: the agent registers the in-flight
    /// provider worker's abort handle, its death signal, and the uncertain
    /// marker write of its cancellation unwind at spawn so the takeover path
    /// below can stop a provider call parked past the run's durable terminal
    /// state and await the release of the admission permits that their work
    /// reservations hold.
    provider_abort: ProviderWorkerTeardownSlot,
    /// Abort handle of the managed persistence task that is still inside its
    /// pre-SQL window. The task clears the slot once it holds the lifecycle
    /// gate, so an abort can never land between the storage reservation and
    /// the WAL receipt.
    inflight_persist: StdMutex<Option<tokio::task::AbortHandle>>,
    /// Death signal of the latest managed persistence task, cleared by its
    /// own completion or abort. It stays registered after the task enters
    /// SQL (unlike `inflight_persist`), so the shutdown takeover can await
    /// the release of the admission permit and lease that the task holds.
    inflight_persist_done: StdMutex<Option<oneshot::Receiver<()>>>,
    token_accumulator: StdMutex<String>,
    token_batch_peak: Arc<AtomicUsize>,
    token_marker_pending: std::sync::atomic::AtomicBool,
    token_resync: std::sync::atomic::AtomicBool,
    event_gate: StdMutex<()>,
    lifecycle_gate: Arc<Mutex<()>>,
    execution_active: std::sync::atomic::AtomicBool,
    terminal_claimed: std::sync::atomic::AtomicBool,
    lifecycle_handed_off: std::sync::atomic::AtomicBool,
    /// Known uncertain action, retained while its event awaits durable projection.
    known_recovery: StdMutex<Option<ActionSummary>>,
    #[cfg(test)]
    marker_test_hook: StdMutex<Option<Arc<EventWorkerMarkerHook>>>,
    /// Test-only: drop the next event completion notification after its SQL
    /// write commits, reproducing a lost durability signal so the cancel
    /// watchdog must re-query the ledger instead of trusting the oneshot.
    #[cfg(test)]
    test_drop_event_completion: std::sync::atomic::AtomicBool,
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
    fn store_cancellation_permit(&self, permit: EventPermit) -> Result<(), ClawError> {
        let mut current = self.cancellation_permit.lock().map_err(|_| {
            ClawError::Execution("cancellation permit lock is poisoned".to_string())
        })?;
        if current.is_some() {
            return Err(ClawError::Busy {
                scope: "cancellation".to_string(),
                limit: 1,
                active: 1,
            });
        }
        *current = Some(permit);
        Ok(())
    }

    fn take_cancellation_permit(&self) -> Option<EventPermit> {
        self.cancellation_permit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    fn remember_recovery(&self, action: ActionSummary) {
        let mut known = self
            .known_recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if known.is_none() {
            *known = Some(action);
        }
    }

    fn known_recovery(&self) -> Option<ActionSummary> {
        self.known_recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn recovery_error(&self, action: &ActionSummary) -> ClawError {
        ClawError::RecoveryRequired {
            trace_id: self.trace_id.clone(),
            run_id: action.run_id.clone(),
            action_id: action.action_id.clone(),
            tool_name: action.tool_name.clone(),
        }
    }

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
                .find(|action| !action.semantics.read_only && action.semantics.external_side_effect)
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
    fn event_work(&self, recovery: bool) -> Result<Option<EventPermit>, ClawError> {
        if !self.session.managed_wal_enabled() {
            return Ok(None);
        }
        let budget = self.task_budget.as_ref().ok_or_else(|| {
            ClawError::Execution(
                "managed runtime event requires the original task budget".to_string(),
            )
        })?;
        if !budget.has_work_lifetime() {
            return Err(ClawError::Execution(
                "managed runtime event requires the original admission permit".to_string(),
            ));
        }
        let phase = if recovery {
            BudgetPhase::Recovery
        } else {
            BudgetPhase::Ordinary
        };
        budget
            .try_begin_work(phase)
            .map(|work| Some(EventPermit::Request(work)))
            .map_err(|error| ClawError::Execution(error.to_string()))
    }

    fn send_event(self: &Arc<Self>, event: PendingEvent) -> bool {
        self.send_event_inner(event, None, None)
    }

    fn send_event_with_completion(
        self: &Arc<Self>,
        event: PendingEvent,
        completed: Option<oneshot::Sender<()>>,
    ) -> bool {
        self.send_event_inner(event, completed, None)
    }

    fn send_event_with_permit(self: &Arc<Self>, event: PendingEvent, permit: &EventPermit) -> bool {
        self.send_event_inner(event, None, Some(permit.clone()))
    }

    fn send_cancellation_event(
        self: &Arc<Self>,
        event: PendingEvent,
        permit: Option<&EventPermit>,
    ) -> bool {
        match permit {
            Some(permit) => self.send_event_with_permit(event, permit),
            None => self.send_event(event),
        }
    }

    /// Queue a mandatory cancellation projection and, in managed-WAL mode,
    /// register a durability waiter so the cancel reply can honor the
    /// ok-implies-durable contract instead of meaning "enqueued only"
    /// (2026-11-14 diagnostic round, design doc §7.2/§7.4).
    fn send_tracked_cancellation_event(
        self: &Arc<Self>,
        event: PendingEvent,
        permit: Option<&EventPermit>,
    ) -> bool {
        if !self.session.managed_wal_enabled() {
            return self.send_cancellation_event(event, permit);
        }
        let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
        // Carry the cancellation permit exactly like send_event_with_permit
        // did, in addition to the completion signal: dropping the permit from
        // the queued event leaks the permit accounting (the full suite caught
        // this as permits=3/4 at shutdown and a receipt-release timeout).
        let sent = self.send_event_inner(event, Some(completed_tx), permit.cloned());
        if sent {
            self.cancellation_persist_waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(completed_rx);
        }
        sent
    }

    fn send_event_inner(
        self: &Arc<Self>,
        event: PendingEvent,
        completed: Option<oneshot::Sender<()>>,
        supplied: Option<EventPermit>,
    ) -> bool {
        let _gate = match self.event_gate.lock() {
            Ok(gate) => gate,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let RuntimeEventKind::RecoveryRequired {
            action_id,
            tool_name,
        } = &event.kind
        {
            self.remember_recovery(ActionSummary {
                run_id: event
                    .action_id
                    .clone()
                    .unwrap_or_else(|| self.run_id.clone()),
                action_id: action_id.clone(),
                tool_name: tool_name.clone(),
                reason: "uncertain side effect requires operator recovery".to_string(),
            });
        }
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
        let recovery = crate::session::runtime_event_uses_recovery(event.state, &event.kind);
        let supplied_work = supplied.is_some();
        // These projections retain original admission until persisted or drained,
        // without keeping the task's active_work above zero.
        let volatile_ecc_projection = self.session.managed_wal_enabled()
            && (matches!(event.kind, RuntimeEventKind::EccUpdated { .. })
                || matches!(
                    event.kind,
                    RuntimeEventKind::Failed { .. } | RuntimeEventKind::RecoveryRequired { .. }
                ));
        let work = if let Some(permit) = supplied {
            if !recovery {
                self.fail_event_stream("control work requires a recovery event", None);
                return false;
            }
            Some(permit)
        } else if volatile_ecc_projection {
            let permit = match self.projection_admission.lock() {
                Ok(admission) => admission.upgrade(),
                Err(_) => {
                    self.fail_event_stream("projection admission lock is poisoned", None);
                    return false;
                }
            };
            let Some(permit) = permit else {
                self.fail_event_stream("original projection admission is unavailable", None);
                return false;
            };
            Some(EventPermit::Control(permit))
        } else {
            match self.event_work(recovery) {
                Ok(work) => work,
                Err(error) => {
                    // A cancelled budget refuses ordinary work by design. A
                    // non-recovery progress event cannot be persisted without
                    // it, but the mandatory Cancelling / Cancelled /
                    // RecoveryRequired projection still runs on recovery-phase
                    // work, so dropping the volatile event keeps the stream
                    // alive for that projection. Failing the stream here would
                    // latch `event_compensation_failed` even though every
                    // required durable write can still succeed.
                    if !recovery
                        && self
                            .task_budget
                            .as_ref()
                            .is_some_and(TaskBudget::is_cancelled)
                    {
                        return false;
                    }
                    self.fail_event_stream(&error.to_string(), None);
                    return false;
                }
            }
        };
        let queued = QueuedEvent {
            event,
            work,
            completed,
            _pending: Arc::new(PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                1,
            )),
        };
        match self.event_tx.try_send(queued) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(queued)) => {
                let failure_work =
                    if supplied_work || matches!(queued.work, Some(EventPermit::Control(_))) {
                        queued.work.clone()
                    } else {
                        self.event_work(true).ok().flatten()
                    };
                drop(queued);
                self.fail_event_stream("runtime event queue capacity exceeded", failure_work);
                false
            }
            Err(mpsc::error::TrySendError::Closed(queued)) => {
                let failure_work =
                    if supplied_work || matches!(queued.work, Some(EventPermit::Control(_))) {
                        queued.work.clone()
                    } else {
                        self.event_work(true).ok().flatten()
                    };
                drop(queued);
                self.fail_event_stream("runtime event worker closed unexpectedly", failure_work);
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
            work: None,
            completed: None,
            _pending: Arc::new(PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                site,
            )),
        };
        if self.event_tx.try_send(queued).is_err() {
            self.token_marker_pending.store(false, Ordering::Release);
            self.token_resync.store(true, Ordering::Release);
        }
    }

    fn fail_event_stream(&self, reason: &str, work: Option<EventPermit>) {
        if !self.event_failed.swap(true, Ordering::AcqRel) {
            // A stream failure never reached SQL, so it is a clean
            // not-committed outcome: it must not latch
            // `event_compensation_failed`, which is reserved for writes whose
            // settlement is uncertain. The synthetic failure marker keeps the
            // accounting and lets the supervisor compensate normally.
            if let Ok(mut failure_reason) = self.failure_reason.lock() {
                *failure_reason = Some(EventFailure {
                    reason: reason.to_string(),
                    work,
                });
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
            .and_then(|failure| failure.as_ref().map(|failure| failure.reason.clone()))
            .unwrap_or_else(|| "runtime event stream failed".to_string())
    }

    /// Take the single synthetic queue-failure marker, if one is pending.
    ///
    /// `fail_event_stream` accounts for this marker in `pending_events` even
    /// though it is not sent through the bounded channel. Both the event
    /// worker and its abort supervisor may race to consume it, so ownership is
    /// claimed with one atomic swap and represented by a guard. The guard's
    /// drop then decrements the accounting exactly once on either path.
    fn take_failure_marker(&self) -> Option<(Arc<PendingEventGuard>, Option<EventPermit>)> {
        self.failure_pending.swap(false, Ordering::AcqRel).then(|| {
            let work =
                self.failure_reason.lock().ok().and_then(|mut failure| {
                    failure.as_mut().and_then(|failure| failure.work.take())
                });
            (
                Arc::new(PendingEventGuard::from_existing(
                    Arc::clone(&self.pending_events),
                    Arc::clone(&self.flush_notify),
                )),
                work,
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

#[derive(Clone)]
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
    QueueFailure(String, Arc<PendingEventGuard>, Option<EventPermit>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancelDisposition {
    Accepted,
    AlreadyTerminal,
}

struct ActiveRunGuard {
    control: Arc<RunControl>,
    _permit: Arc<ActivePermit>,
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

#[cfg(all(feature = "robot", unix))]
struct MotionOperatorBinding {
    thread_id: String,
    principal: String,
    uid: u32,
    identity: Arc<()>,
}

/// Independently sampled counters from the runtime's actual admission gates.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RuntimeAdmissionSnapshot {
    pub ordinary: AdmissionSnapshot,
    pub diagnostic: AdmissionSnapshot,
    pub stop: AdmissionSnapshot,
}

/// The single request and lifecycle boundary shared by every host surface.
pub struct RuntimeFacade {
    started_at: Instant,
    #[cfg(all(feature = "robot", unix))]
    motion_operator: std::sync::OnceLock<MotionOperatorBinding>,
    controller: Arc<RuntimeController>,
    services: Arc<RuntimeServices>,
    events: broadcast::Sender<RuntimeEvent>,
    controls: Arc<RwLock<HashMap<String, Arc<RunControl>>>>,
    phase: watch::Sender<LifecyclePhase>,
    agents: Arc<RwLock<HashMap<String, AgentInfo>>>,
    /// Agent-local tool profiles.  A profile is copied into each new Agent
    /// lease; active runs keep their original immutable projection.
    tool_profiles: Arc<RwLock<HashMap<String, AgentToolProfile>>>,
    /// Admission gate shared by new/resumed runs and shutdown.
    run_admission_gate: Arc<RwLock<()>>,
    run_slots: Arc<AdmissionBudget>,
    diagnostic_slots: Arc<AdmissionBudget>,
    stop_slots: Arc<AdmissionBudget>,
    optional_work_paused: AtomicBool,
    optional_work_generation: AtomicU64,
    resource_config_error: Option<String>,
    run_capacity: usize,
    outstanding_capacity: usize,
    peak_run_used: AtomicUsize,
    outstanding_peak: AtomicUsize,
    rejected_total: AtomicU64,
    token_resync_total: AtomicU64,
    retention_deleted_total: Arc<AtomicU64>,
    maintenance_status: StdMutex<MaintenanceStatus>,
    maintenance_stop: watch::Sender<bool>,
    maintenance_worker: StdMutex<Option<tokio::task::JoinHandle<()>>>,
    #[cfg(test)]
    registration_hook: StdMutex<Option<Arc<ControlRegistrationHook>>>,
    #[cfg(test)]
    shutdown_snapshot_hook: StdMutex<Option<Arc<ShutdownSnapshotHook>>>,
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
    /// Volatile per-thread request version clock, shared with the services'
    /// agent bindings. Bumped once per fresh (non-replay) request claim.
    task_versions: Arc<crate::TaskVersionClock>,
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
    /// Accounting from the same immutable request assembly used for compression.
    pub budget: claw_api::budget::ContextBudgetSnapshot,
}

/// Observed work performed by this facade's periodic maintenance worker.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct MaintenanceStatus {
    pub attempts: u64,
    pub completed: u64,
    pub removed_requests: u64,
    pub probes_attempted: u64,
    pub busy: u64,
    pub deferred: u64,
    pub failures: u64,
    pub last_error: Option<String>,
    /// Last observed media collection report; absent before any report arrives.
    #[serde(default)]
    pub last_media: Option<crate::media::MediaGcReport>,
    /// Capture time of the last successful maintenance report, including busy/deferred work.
    #[serde(default)]
    pub last_report_at: Option<String>,
}

/// Availability of one workspace sub-capability exposed through the facade.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct WorkspaceCapability {
    pub state: ProjectionState,
    pub reason: Option<String>,
}

impl WorkspaceCapability {
    fn unavailable(reason: &str) -> Self {
        Self {
            state: ProjectionState::Unavailable,
            reason: Some(reason.to_string()),
        }
    }
}

/// Read-only workspace projection owned by the runtime.
///
/// The active root and managed roots come from the durable config snapshot.
/// The file tree, git status, and unified diff read surfaces are not wired to a
/// runtime backend yet; they are reported explicitly as `Unavailable` instead of
/// synthesizing a second filesystem or git fact source.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct WorkspaceProjection {
    pub active_root: String,
    pub managed_roots: Vec<String>,
    pub tree: WorkspaceCapability,
    pub git_status: WorkspaceCapability,
    pub diff: WorkspaceCapability,
}

impl RuntimeFacade {
    /// Bind the trusted host's authenticated operator before admitting tasks.
    /// The host must verify its OS peer and principal; tool/request fields cannot bind it.
    ///
    /// # Errors
    /// Rejects missing sessions, live tasks, or replacement of the original binding.
    #[cfg(all(feature = "robot", unix))]
    pub async fn bind_motion_operator(
        &self,
        thread_id: &str,
        principal: &str,
        uid: u32,
    ) -> Result<(), ClawError> {
        if thread_id.is_empty() || principal.is_empty() || principal.len() > 64 {
            return Err(ClawError::PermissionDenied(
                "invalid authenticated motion operator".into(),
            ));
        }
        let _admission = self.run_admission_gate.write().await;
        if !self.controls.read().await.is_empty() {
            return Err(ClawError::PermissionDenied(
                "motion operator must be bound before tasks start".into(),
            ));
        }
        self.services
            .session_manager()
            .get(thread_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(thread_id.into()))?;
        if let Some(existing) = self.motion_operator.get() {
            return if existing.thread_id == thread_id
                && existing.principal == principal
                && existing.uid == uid
            {
                Ok(())
            } else {
                Err(ClawError::PermissionDenied(
                    "motion operator binding is immutable".into(),
                ))
            };
        }
        self.motion_operator
            .set(MotionOperatorBinding {
                thread_id: thread_id.into(),
                principal: principal.into(),
                uid,
                identity: Arc::new(()),
            })
            .map_err(|_| ClawError::PermissionDenied("motion operator was already bound".into()))
    }

    #[cfg(all(feature = "robot", unix))]
    pub(crate) async fn resolve_motion_scope(
        &self,
        context: &claw_api::ToolExecutionContext,
        arguments: &serde_json::Value,
    ) -> Result<claw_api::extension::MotionScope, ClawError> {
        let motion_tool = self
            .services
            .motion_reservation()
            .map(|reservation| reservation.motion_tool_name().to_string())
            .ok_or_else(|| ClawError::PermissionDenied("no motion reservation is bound".into()))?;
        let control = self
            .controls
            .read()
            .await
            .values()
            .find(|control| control.trace_id == context.trace_id)
            .cloned()
            .ok_or_else(|| {
                ClawError::PermissionDenied("motion parent control is unavailable".into())
            })?;
        let budget = control.task_budget.clone().ok_or_else(|| {
            ClawError::ResourceLimit("motion parent budget is unavailable".into())
        })?;
        if control.cancelled.load(Ordering::Acquire) || budget.is_cancelled() {
            return Err(ClawError::ResourceLimit(
                "motion parent was cancelled".into(),
            ));
        }
        let fingerprint = control._lease.fingerprint().to_string();
        if context.snapshot_fingerprint.as_deref() != Some(fingerprint.as_str())
            || !control.visible_tool_names.contains(&motion_tool)
        {
            return Err(ClawError::PermissionDenied(
                "motion original lease or tool profile does not match".into(),
            ));
        }
        let run_id = context.run_id.as_deref().ok_or_else(|| {
            ClawError::PermissionDenied("motion parent graph is unavailable".into())
        })?;
        let checkpoint =
            crate::CheckpointStore::load(self.services.checkpoint_store().as_ref(), run_id)
                .await?
                .ok_or_else(|| {
                    ClawError::PermissionDenied("motion graph was not persisted".into())
                })?;
        let owner = crate::GraphOwner {
            namespace: RUNTIME_NAMESPACE.into(),
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            trace_id: control.trace_id.clone(),
        };
        if checkpoint.owner.as_ref() != Some(&owner)
            || checkpoint.state.snapshot_fingerprint.as_deref() != Some(fingerprint.as_str())
            || checkpoint.state.action.id != context.action_id
            || checkpoint.state.action.name != motion_tool
            || checkpoint.state.action.arguments != *arguments
        {
            return Err(ClawError::PermissionDenied(
                "motion action does not match its original durable request".into(),
            ));
        }
        let record = crate::CheckpointStore::load_action(
            self.services.checkpoint_store().as_ref(),
            run_id,
            &context.action_id,
        )
        .await?
        .ok_or_else(|| {
            ClawError::PermissionDenied("motion action was not prepared durably".into())
        })?;
        if record.run_id != run_id
            || record.action_id != context.action_id
            || record.phase != crate::ToolActionPhase::Prepared
            || record.tool_name != motion_tool
        {
            return Err(ClawError::PermissionDenied(
                "motion action is outside its original Prepared boundary".into(),
            ));
        }
        let identity: Arc<dyn Send + Sync> = if let Some(binding) = self.motion_operator.get() {
            if binding.thread_id != owner.thread_id {
                return Err(ClawError::PermissionDenied(
                    "motion thread is outside the authenticated host binding".into(),
                ));
            }
            binding.identity.clone()
        } else {
            // Unbound hosts can only use this exact original control. A matching
            // thread, trace or snapshot from another run never grants ownership.
            control
        };
        Ok(claw_api::extension::MotionScope::new(
            identity,
            fingerprint,
            budget,
        ))
    }

    /// Resolve only an action already admitted by this facade's original control.
    pub(crate) async fn resolve_skill_scope(
        &self,
        context: &claw_api::ToolExecutionContext,
        arguments: &serde_json::Value,
    ) -> Result<crate::skill_run::RunScope, ClawError> {
        let control = self
            .controls
            .read()
            .await
            .values()
            .find(|control| control.trace_id == context.trace_id)
            .cloned()
            .ok_or_else(|| {
                ClawError::PermissionDenied("skill parent control is unavailable".into())
            })?;
        let budget = control
            .task_budget
            .clone()
            .ok_or_else(|| ClawError::ResourceLimit("skill parent budget is unavailable".into()))?;
        if control.cancelled.load(Ordering::Acquire) || budget.is_cancelled() {
            return Err(ClawError::ResourceLimit(
                "skill parent was cancelled".into(),
            ));
        }
        let fingerprint = control._lease.fingerprint();
        if context.snapshot_fingerprint.as_deref() != Some(fingerprint) {
            return Err(ClawError::PermissionDenied(
                "skill snapshot does not match the original lease".into(),
            ));
        }
        let run_id = context.run_id.as_deref().ok_or_else(|| {
            ClawError::PermissionDenied("skill parent graph is unavailable".into())
        })?;
        let checkpoint =
            crate::CheckpointStore::load(self.services.checkpoint_store().as_ref(), run_id)
                .await?
                .ok_or_else(|| {
                    ClawError::PermissionDenied("skill parent graph was not persisted".into())
                })?;
        let owner = crate::GraphOwner {
            namespace: RUNTIME_NAMESPACE.into(),
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            trace_id: control.trace_id.clone(),
        };
        if checkpoint.owner.as_ref() != Some(&owner)
            || checkpoint.state.snapshot_fingerprint.as_deref() != Some(fingerprint)
            || checkpoint.state.action.id != context.action_id
            || checkpoint.state.action.name != crate::skill_run::SKILL_RUN_TOOL
            || checkpoint.state.action.arguments != *arguments
        {
            return Err(ClawError::PermissionDenied(
                "skill action does not match the original durable request".into(),
            ));
        }
        let plan = checkpoint
            .state
            .skill_plan
            .ok_or_else(|| ClawError::RecoveryRequired {
                trace_id: control.trace_id.clone(),
                run_id: run_id.into(),
                action_id: context.action_id.clone(),
                tool_name: crate::skill_run::SKILL_RUN_TOOL.into(),
            })?;
        let size = plan.verify(
            arguments,
            budget
                .checkpoint()
                .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
                .limits
                .max_item_bytes,
        )?;
        let plan_bytes = budget
            .reserve_bytes(size)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        Ok(crate::skill_run::RunScope {
            owner,
            snapshot_fingerprint: fingerprint.into(),
            budget,
            visible_tools: Arc::clone(&control.visible_tool_names),
            plan,
            _plan_bytes: plan_bytes,
        })
    }

    #[must_use]
    pub fn new(controller: Arc<RuntimeController>, services: Arc<RuntimeServices>) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let pending_events = Arc::new(AtomicU64::new(0));
        let flush_notify = Arc::new(Notify::new());
        let (maintenance_stop, _) = watch::channel(false);
        #[cfg(feature = "robot")]
        let snapshot_fingerprint = controller.current().fingerprint.clone();
        let resources = &controller.current().config.runtime.resources;
        let run_slots = services.kernel().admission_budget();
        let admission_snapshot = run_slots.snapshot();
        let run_capacity = admission_snapshot
            .active
            .saturating_add(admission_snapshot.available_active);
        let resource_config_error = resources.validate().err();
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
        let task_version_clock = services.task_version_clock();
        let facade = Arc::new(Self {
            started_at: Instant::now(),
            #[cfg(all(feature = "robot", unix))]
            motion_operator: std::sync::OnceLock::new(),
            controller,
            services,
            events,
            controls: Arc::new(RwLock::new(HashMap::new())),
            phase: watch::Sender::new(LifecyclePhase::Running),
            agents: Arc::new(RwLock::new(agents)),
            tool_profiles: Arc::new(RwLock::new(HashMap::from([(
                "default-agent".to_string(),
                AgentToolProfile::all(),
            )]))),
            run_admission_gate: Arc::new(RwLock::new(())),
            run_capacity,
            outstanding_capacity,
            run_slots,
            diagnostic_slots: Arc::new(AdmissionBudget::new(1, 0).unwrap_or_else(|error| {
                tracing::error!(%error, "diagnostic admission unavailable");
                AdmissionBudget::closed()
            })),
            stop_slots: Arc::new(AdmissionBudget::new(1, 0).unwrap_or_else(|error| {
                tracing::error!(%error, "stop admission unavailable");
                AdmissionBudget::closed()
            })),
            optional_work_paused: AtomicBool::new(false),
            optional_work_generation: AtomicU64::new(0),
            resource_config_error,
            peak_run_used: AtomicUsize::new(0),
            outstanding_peak: AtomicUsize::new(0),
            rejected_total: AtomicU64::new(0),
            token_resync_total: AtomicU64::new(0),
            retention_deleted_total: Arc::new(AtomicU64::new(0)),
            maintenance_status: StdMutex::new(MaintenanceStatus::default()),
            maintenance_stop,
            maintenance_worker: StdMutex::new(None),
            #[cfg(test)]
            registration_hook: StdMutex::new(None),
            #[cfg(test)]
            shutdown_snapshot_hook: StdMutex::new(None),
            token_batch_peak: Arc::new(AtomicUsize::new(0)),
            request_claim_gates: std::array::from_fn(|_| Mutex::new(())),
            outstanding_gate: Mutex::new(()),
            agent_state_gate: RwLock::new(()),
            task_versions: task_version_clock,
            pending_events,
            flush_notify,
            shutdown_gate: Mutex::new(()),
        });
        #[cfg(feature = "robot")]
        facade
            .services
            .set_robot_safety_snapshot_fingerprint(&snapshot_fingerprint);
        match facade.services.skill_run_wiring.bind_facade(&facade) {
            Ok(()) => facade.start_maintenance_worker(),
            Err(error) => tracing::error!(%error, "skill facade binding rejected"),
        }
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
        let available = self.run_slots.snapshot().available_active;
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

    /// Read each real admission gate without acquiring or changing its permits.
    #[must_use]
    pub fn admission_snapshot(&self) -> RuntimeAdmissionSnapshot {
        RuntimeAdmissionSnapshot {
            ordinary: self.run_slots.snapshot(),
            diagnostic: self.diagnostic_slots.snapshot(),
            stop: self.stop_slots.snapshot(),
        }
    }

    /// Report the same admission counters used by execution.
    #[must_use]
    pub fn resource_snapshot(&self) -> AdmissionSnapshot {
        self.run_slots.snapshot()
    }

    /// Live counters for the independent, non-queued trusted-stop admission.
    #[must_use]
    pub fn stop_resource_snapshot(&self) -> AdmissionSnapshot {
        self.stop_slots.snapshot()
    }

    /// Maintenance counters for this same runtime instance, never estimates.
    #[must_use]
    pub fn maintenance_status(&self) -> MaintenanceStatus {
        self.maintenance_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Read-only workspace root and managed-roots projection from the durable config snapshot.
    ///
    /// The facade exposes no add/remove/activate-root write entry; the presentation
    /// layer must not mutate the managed-root list through this surface. Tree, git
    /// status, and diff remain explicitly `Unavailable` until a runtime backend is wired.
    #[must_use]
    pub fn workspace_projection(&self) -> Projection<WorkspaceProjection> {
        let config = self.services.config();
        let projection = WorkspaceProjection {
            active_root: config.workspace.root.to_string_lossy().into_owned(),
            managed_roots: config
                .workspace
                .managed_roots
                .iter()
                .map(|root| root.to_string_lossy().into_owned())
                .collect(),
            tree: WorkspaceCapability::unavailable("runtime file-tree capability is not wired"),
            git_status: WorkspaceCapability::unavailable(
                "runtime git-status capability is not wired",
            ),
            diff: WorkspaceCapability::unavailable("runtime unified-diff capability is not wired"),
        };
        Projection::ready(projection)
    }

    /// Read the shared storage ledger on demand, without starting another runtime.
    pub async fn storage_status(&self) -> Result<crate::StorageStatus, RuntimeFacadeError> {
        Ok(self.services.storage_status().await?)
    }

    fn start_maintenance_worker(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(self);
        let mut stop = self.maintenance_stop.subscribe();
        let worker = runtime.spawn(async move {
            let period = Duration::from_secs(5);
            let mut interval = tokio::time::interval_at(TokioInstant::now() + period, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    changed = stop.changed() => {
                        if changed.is_err() || *stop.borrow() { break; }
                    }
                    _ = interval.tick() => {
                        let Some(facade) = weak.upgrade() else { break; };
                        if *facade.phase.borrow() != LifecyclePhase::Running { break; }
                        let result = facade.services.maintenance_once().await;
                        let mut status = facade.maintenance_status.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        status.attempts = status.attempts.saturating_add(1);
                        match result {
                            Ok(report) => {
                                if !report.busy && !report.deferred {
                                    status.completed = status.completed.saturating_add(1);
                                }
                                status.removed_requests = status.removed_requests.saturating_add(
                                    u64::try_from(report.removed_requests).unwrap_or(u64::MAX));
                                status.probes_attempted = status.probes_attempted.saturating_add(report.probes_attempted);
                                status.busy = status.busy.saturating_add(u64::from(report.busy));
                                status.deferred = status.deferred.saturating_add(u64::from(report.deferred));
                                status.last_media = Some(report.media);
                                status.last_report_at = Some(chrono::Utc::now().to_rfc3339());
                                facade.retention_deleted_total.fetch_add(
                                    u64::try_from(report.removed_requests).unwrap_or(u64::MAX), Ordering::AcqRel);
                            }
                            Err(error) => {
                                status.failures = status.failures.saturating_add(1);
                                status.last_error = Some(error.to_string().chars().take(512).collect());
                                tracing::warn!(%error, "periodic maintenance failed; retained state is preserved");
                            }
                        }
                    }
                }
            }
        });
        *self
            .maintenance_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(worker);
    }

    fn enter_run(&self) -> Result<WaitingPermit, RuntimeFacadeError> {
        if let Some(error) = &self.resource_config_error {
            return Err(ClawError::Config(error.clone()).into());
        }
        self.run_slots.try_enter().map_err(|error| {
            self.rejected_total.fetch_add(1, Ordering::AcqRel);
            error.into()
        })
    }

    fn ensure_running(&self) -> Result<(), RuntimeFacadeError> {
        let phase = *self.phase.borrow();
        if phase != LifecyclePhase::Running {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }
        Ok(())
    }

    async fn start_admitted_work(
        &self,
        waiting: WaitingPermit,
        budget: &TaskBudget,
    ) -> Result<ActivePermit, RuntimeFacadeError> {
        self.ensure_running()?;
        let expired = || {
            ClawError::Execution(
                "request deadline expired or request cancelled while waiting".to_string(),
            )
        };
        let permit = if waiting.has_active_slot() {
            waiting.start().await?
        } else {
            let acquire = wait_for_permit(budget, BudgetPhase::Ordinary, waiting.start());
            tokio::select! {
                biased;
                permit = acquire => permit.ok_or_else(expired)??,
                _ = async {
                    let mut phase = self.phase.subscribe();
                    let _ = phase.wait_for(|value| *value != LifecyclePhase::Running).await;
                } => return Err(RuntimeFacadeError::NotAccepting(*self.phase.borrow())),
            }
        };
        // The permit and a shutdown notification may be ready in the same poll.
        self.ensure_running()?;
        if budget.remaining(BudgetPhase::Ordinary).is_zero() {
            return Err(expired().into());
        }
        self.peak_run_used
            .fetch_max(self.resource_snapshot().active, Ordering::AcqRel);
        Ok(permit)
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

    async fn register_retention_caller(&self) -> Result<PendingEventGuard, RuntimeFacadeError> {
        let pending = {
            let _admission = self.run_admission_gate.read().await;
            let phase = *self.phase.borrow();
            if !matches!(phase, LifecyclePhase::Running | LifecyclePhase::Quiescing) {
                return Err(RuntimeFacadeError::NotAccepting(phase));
            }
            PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                6,
            )
        };
        #[cfg(test)]
        self.wait_registration_hook().await;
        Ok(pending)
    }

    async fn maintain_retention_owned(
        &self,
        days: u32,
        maximum: usize,
    ) -> Result<usize, ClawError> {
        let pending = PendingEventGuard::new(
            Arc::clone(&self.pending_events),
            Arc::clone(&self.flush_notify),
            5,
        );
        spawn_owned_retention(
            Arc::clone(self.services.session_manager()),
            days,
            maximum,
            self.phase.clone(),
            Arc::clone(&self.retention_deleted_total),
            pending,
        )
        .await
        .map_err(|error| ClawError::Execution(format!("runtime retention task failed: {error}")))?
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

    /// Clear desktop history only if it is idle and still matches the loaded session.
    ///
    /// # Errors
    /// Returns an error if the session is missing, busy, changed, or cannot be stored.
    pub async fn clear_session_history(&self, session_id: &str) -> Result<(), ClawError> {
        let session = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(session_id.to_string()))?;
        if !self
            .services
            .session_manager()
            .save_messages_if_unchanged(&session, &[])
            .await?
        {
            return Err(ClawError::Execution(
                "session changed or has pending work; reload before clearing history".to_string(),
            ));
        }
        Ok(())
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

    /// Preview a session working window using one new lease, without model I/O or writes.
    /// This describes a prospective request, not an active run's original snapshot.
    pub async fn session_context_preview(
        &self,
        session_id: &str,
    ) -> Result<(crate::Session, claw_api::budget::ContextBudgetSnapshot), RuntimeFacadeError> {
        let session = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::Claw(ClawError::NotFound(session_id.to_string())))?;
        let lease = self.controller.lease().await?;
        let mut agent = self
            .bind_agent_for(
                &lease,
                session.agent_id.as_deref().unwrap_or("default-agent"),
            )
            .await?;
        agent.context.replace_messages(session.messages.clone());
        let budget = agent.request_context_budget()?;
        Ok((session, budget))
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
        let before_tokens = crate::TokenEstimator::estimate_messages(&session.messages);
        agent.context.replace_messages(session.messages.clone());
        let budget = agent.compress_for_provider().map_err(|error| match error {
            ClawError::Context(message) => ClawError::ResourceLimit(message),
            other => other,
        })?;
        let messages = agent.messages();
        let after_tokens = crate::TokenEstimator::estimate_messages(&messages);
        if !self
            .services
            .session_manager()
            .save_messages_if_unchanged(&session, &messages)
            .await?
        {
            return Err(ClawError::Execution(
                "session changed or has pending work; reload before compressing".to_string(),
            )
            .into());
        }
        let entries_removed = session.messages.len().saturating_sub(messages.len());
        Ok(ContextCompressionResult {
            messages,
            before_tokens,
            after_tokens,
            entries_removed,
            budget,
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
        self.ensure_running()?;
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
        let result = self.controller.activate(prepared).await?;
        let retention = self.controller.current().config.runtime.clone();
        self.services.set_retention_limits(
            retention.terminal_retention_days,
            retention.max_terminal_requests,
        )?;
        Ok(result)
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

    /// Prepare a model proposal that binds both complete immutable snapshots.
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
        let prepared = self
            .controller
            .prepare(claw_config::ConfigPatch {
                agent: Some(claw_config::AgentConfigPatch {
                    model: Some(model),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await?;
        let (before, after) = prepared.fingerprints();
        let (before_fingerprint, after_fingerprint) = (before.to_string(), after.to_string());
        drop(prepared);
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

    /// Apply a reviewed candidate, or reconcile its complete already-persisted
    /// snapshot without activating it again. Model-only legacy digests fail closed.
    pub async fn apply_approved_model_change(
        &self,
        proposal_id: &str,
        model: String,
    ) -> Result<ConfigUpdateResult, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        self.ensure_running()?;
        let proposal = self
            .services
            .session_manager()
            .get_governance_proposal(RUNTIME_NAMESPACE, proposal_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::RunNotFound(proposal_id.to_string()))?;
        if proposal.domain != GovernanceDomain::Model
            || proposal.target != "config.agent.model"
            || !matches!(
                proposal.status,
                GovernanceStatus::Approved | GovernanceStatus::Applied
            )
        {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "model proposal does not match the reviewed application".to_string(),
            }
            .into());
        }
        let model = model.trim().to_string();
        if model.is_empty() || model.len() > 256 {
            return Err(
                ClawError::Config("model identifier must contain 1-256 bytes".to_string()).into(),
            );
        }
        let applied_result = |snapshot: &crate::RuntimeSnapshot| ConfigUpdateResult {
            generation: snapshot.generation,
            fingerprint: snapshot.fingerprint.clone(),
            changed_fields: vec!["agent.model".to_string()],
            active_for_new_requests: true,
            restart_required: false,
        };
        let current = self.current_snapshot();
        let result = if current.fingerprint == proposal.after_fingerprint {
            if current.config.agent.model != model {
                return Err(ClawError::GovernanceStale {
                    proposal_id: proposal_id.to_string(),
                    reason: "model candidate does not match the applied snapshot".to_string(),
                }
                .into());
            }
            applied_result(&current)
        } else {
            if proposal.status != GovernanceStatus::Approved
                || current.fingerprint != proposal.before_fingerprint
            {
                return Err(ClawError::GovernanceStale {
                    proposal_id: proposal_id.to_string(),
                    reason: "active runtime snapshot changed after review".to_string(),
                }
                .into());
            }
            let prepared = self
                .controller
                .prepare(claw_config::ConfigPatch {
                    agent: Some(claw_config::AgentConfigPatch {
                        model: Some(model.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .await?;
            let (before, after) = prepared.fingerprints();
            if before != proposal.before_fingerprint || after != proposal.after_fingerprint {
                return Err(ClawError::GovernanceStale {
                    proposal_id: proposal_id.to_string(),
                    reason: "proposal does not bind this complete runtime candidate".to_string(),
                }
                .into());
            }
            match self.controller.activate(prepared).await {
                Ok(result) => result,
                Err(error @ RuntimeControllerError::Conflict { .. }) => {
                    let current = self.current_snapshot();
                    if current.fingerprint != proposal.after_fingerprint
                        || current.config.agent.model != model
                    {
                        return Err(error.into());
                    }
                    applied_result(&current)
                }
                Err(error) => return Err(error.into()),
            }
        };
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
        if let Some(profile) = self.tool_profiles.read().await.get(agent_id).cloned() {
            return Ok(profile);
        }
        let profile = self
            .services
            .session_manager()
            .get_agent(agent_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(agent_id.to_string()))?
            .tool_profile;
        self.tool_profiles
            .write()
            .await
            .insert(agent_id.to_string(), profile.clone());
        Ok(profile)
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
        self: &Arc<Self>,
        proposal_id: &str,
        agent_id: &str,
        profile: AgentToolProfile,
    ) -> Result<AgentToolProfile, RuntimeFacadeError> {
        let facade = Arc::clone(self);
        let proposal_id = proposal_id.to_string();
        let agent_id = agent_id.to_string();
        // The reviewed write and its projection keep their gates if the caller leaves.
        tokio::spawn(async move {
            facade
                .apply_approved_agent_tool_profile_inner(&proposal_id, &agent_id, profile)
                .await
        })
        .await
        .map_err(|error| {
            ClawError::Execution(format!("tool profile application worker failed: {error}"))
        })?
    }

    async fn apply_approved_agent_tool_profile_inner(
        &self,
        proposal_id: &str,
        agent_id: &str,
        profile: AgentToolProfile,
    ) -> Result<AgentToolProfile, RuntimeFacadeError> {
        let _run_admission = self.run_admission_gate.read().await;
        self.ensure_running()?;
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
        ) || !matches!(
            proposal.status,
            claw_api::GovernanceStatus::Approved | claw_api::GovernanceStatus::Applied
        ) || proposal.target != format!("agent:{agent_id}/tool-profile")
        {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "tool profile proposal is not approved for this agent".to_string(),
            }
            .into());
        }
        if fingerprint_serializable(&profile)? != proposal.after_fingerprint {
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
        if let Err(error) = self
            .services
            .session_manager()
            .apply_approved_agent_tool_profile(RUNTIME_NAMESPACE, proposal_id, agent_id, &profile)
            .await
        {
            // Commit/receipt failure may be uncertain; never retain a stale projection.
            let persisted = self.services.session_manager().get_agent(agent_id).await;
            let mut profiles = self.tool_profiles.write().await;
            if let Ok(Some(agent)) = persisted {
                profiles.insert(agent_id.to_string(), agent.tool_profile);
            } else {
                profiles.remove(agent_id);
            }
            return Err(error.into());
        }
        self.tool_profiles
            .write()
            .await
            .insert(agent_id.to_string(), profile.clone());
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

    /// Validate and preview an explicit fixed plan without model, tool, or persistent writes.
    pub async fn preview_skills(
        &self,
        agent_id: &str,
        invocations: &[claw_api::SkillInvocation],
    ) -> Result<crate::SkillPlanPreview, RuntimeFacadeError> {
        claw_api::skill::validate_invocations(invocations)?;
        let lease = self.controller.lease().await?;
        let snapshot = lease.snapshot();
        let profile = self.agent_tool_profile(agent_id).await?;
        let resolved = profile
            .resolve(&self.services.kernel().tool_catalog())
            .map_err(|error| ClawError::PermissionDenied(error.to_string()))?;
        let arguments = serde_json::json!({"invocations":invocations});
        let plan = crate::skill_run::freeze_plan(
            snapshot.skill_templates(),
            &arguments,
            snapshot.config.runtime.resources.max_item_bytes,
        )?;
        crate::skill_run::validate_plan_visibility(&plan, &resolved.visible_tools)?;
        Ok(crate::skill_run::preview_plan(
            &plan,
            snapshot.fingerprint.clone(),
        )?)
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

    /// Check an already provisioned SOP source without changing live bindings.
    /// New TOML sources are configured in `extensions.skills` before assembly.
    ///
    /// # Errors
    /// Rejects a source that was not captured by the runtime's immutable bindings.
    pub async fn load_skill_sequences(&self, toml: &str) -> Result<(), RuntimeFacadeError> {
        use sha2::{Digest, Sha256};
        if toml.len() > 256 * 1024 {
            return Err(ClawError::ResourceLimit("SOP source exceeds 256 KiB".into()).into());
        }
        let fingerprint = format!("{:x}", Sha256::digest(toml.as_bytes()));
        if self.services.skills().iter().any(|skill| {
            skill
                .source
                .extension()
                .is_some_and(|extension| extension == "toml")
                && skill.fingerprint == fingerprint
        }) {
            return Ok(());
        }
        Err(ClawError::Execution("SOP sources are immutable after assembly; configure extensions.skills with the TOML path before starting the runtime".into()).into())
    }

    /// Start a provisioned fixed skill through the canonical request lifecycle.
    /// Observe, confirm, cancel and acknowledge the returned original run via the facade.
    ///
    /// # Errors
    /// Rejects unknown skills or any failure of the original request admission.
    pub async fn dispatch_skill_sequence(
        self: &Arc<Self>,
        name: &str,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        if !self.services.skills().iter().any(|skill| skill.id == name) {
            return Err(ClawError::Tool(format!("unknown skill '{name}'")).into());
        }
        let thread_id = "skill-sequences";
        self.services
            .session_manager()
            .ensure_session(thread_id, "Skill sequences")
            .await?;
        self.start(CommandRequest {
            thread_id: thread_id.into(),
            request_id: uuid::Uuid::new_v4().to_string(),
            user_message: format!("Run fixed skill {name}"),
            snapshot_fingerprint: self.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: Some(vec![claw_api::SkillInvocation {
                skill: name.into(),
                arguments: serde_json::json!({}),
            }]),
        })
        .await
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        self.events.subscribe()
    }

    /// Reconcile the in-memory projection with the durable agent registry at
    /// host startup. Existing agents remain intact; the default identity is
    /// created only when the database has no such record.
    pub async fn initialize(&self) -> Result<(), RuntimeFacadeError> {
        if !self.services.skill_run_wiring.belongs_to(self) {
            return Err(ClawError::Execution(
                "runtime services belong to another live facade".into(),
            )
            .into());
        }
        let _caller_pending = self.register_retention_caller().await?;
        if self.services.reconciliation_required() {
            return self.sync_agents_from_store().await;
        }
        let snapshot = self.controller.current();
        let model = snapshot.agent_config.model.clone().unwrap_or_default();
        self.services
            .session_manager()
            .ensure_agent("default-agent", "Default Agent", &model)
            .await?;
        let retention = snapshot.config.runtime.clone();
        self.maintain_retention_owned(
            retention.terminal_retention_days,
            retention.max_terminal_requests,
        )
        .await?;
        self.sync_agents_from_store().await
    }

    pub async fn start(
        self: &Arc<Self>,
        request: CommandRequest,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        self.start_with_admission(request)
            .await
            .map_err(|failure| failure.error)
    }

    /// Start through the shared durable chain and report whether this attempt
    /// was rejected. Timeouts and post-claim failures retain uncertain status;
    /// callers must retry the original identity rather than create another run.
    pub async fn start_with_admission(
        self: &Arc<Self>,
        request: CommandRequest,
    ) -> Result<RunAccepted, RunStartError> {
        let budget = TaskBudget::new(
            self.controller.current().config.runtime.resources.clone(),
            Instant::now(),
        )
        .map_err(|error| RunStartError::rejected(ClawError::Execution(error.to_string())))?;
        self.start_in_mode(request, budget, None, RunAdmission::Ordinary)
            .await
    }

    /// Start a request with a budget established by a trusted host entry point.
    /// Retries still resolve the original durable request before new execution.
    pub async fn start_with_budget(
        self: &Arc<Self>,
        request: CommandRequest,
        budget: TaskBudget,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        self.start_in_mode(request, budget, None, RunAdmission::Ordinary)
            .await
            .map_err(|failure| failure.error)
    }

    /// Start one frozen tool through the original request, lease and durable Agent chain.
    ///
    /// # Errors
    /// Rejects mixed modes, invalid tools, missing context, or exhausted admission.
    /// Retrying the original request identity never repeats a committed action.
    pub async fn start_tool(
        self: &Arc<Self>,
        request: CommandRequest,
        tool_call: ToolCall,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        request.validate()?;
        if request.skill_invocations.is_some() {
            return Err(
                ClawError::Config("explicit request modes are mutually exclusive".into()).into(),
            );
        }
        let tool_call = crate::session::normalize_tool_call(&tool_call)?;
        let mode = self.single_tool_admission(&tool_call);
        let budget = TaskBudget::new(
            self.controller.current().config.runtime.resources.clone(),
            Instant::now(),
        )
        .map_err(|error| ClawError::Execution(error.to_string()))?;
        self.start_in_mode(request, budget, Some(tool_call), mode)
            .await
            .map_err(|failure| failure.error)
    }

    fn single_tool_admission(&self, call: &ToolCall) -> RunAdmission {
        #[cfg(not(all(feature = "robot", unix)))]
        {
            let _ = call;
            RunAdmission::Ordinary
        }
        #[cfg(all(feature = "robot", unix))]
        {
            let Some(motion_tool) = self
                .services
                .motion_reservation()
                .map(|reservation| reservation.motion_tool_name().to_string())
            else {
                return RunAdmission::Ordinary;
            };
            if call.function.name == motion_tool
                && self
                    .services
                    .kernel()
                    .tool_registration_source(&call.function.name)
                    == Some("builtin")
                && let Ok(arguments) =
                    serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                && arguments.get("action").and_then(serde_json::Value::as_str) == Some("stop")
                && self
                    .services
                    .kernel()
                    .recovery_snapshot_for(&call.function.name, &arguments)
                    .is_some_and(|snapshot| {
                        snapshot.physical_resource.is_some() && snapshot.safety_action
                    })
            {
                return RunAdmission::Stop;
            }
            RunAdmission::Ordinary
        }
    }

    fn enter_admission(&self, mode: RunAdmission) -> Result<WaitingPermit, RuntimeFacadeError> {
        match mode {
            RunAdmission::Ordinary => self.enter_run(),
            RunAdmission::Diagnostic => self.diagnostic_slots.try_enter().map_err(Into::into),
            RunAdmission::Stop => self.stop_slots.try_enter().map_err(Into::into),
        }
    }

    /// Inspect a single-tool parent's owned result without executing or charging a new task.
    ///
    /// # Errors
    /// Rejects unknown parents, missing original modes, and inconsistent durable identities.
    pub async fn tool_outcome(
        &self,
        parent_run_id: &str,
    ) -> Result<crate::GraphOutcome, RuntimeFacadeError> {
        let record = self
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, parent_run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(parent_run_id.into()))?;
        validate_durable_replay_identity(&record)?;
        let call = record.tool_call.as_ref().ok_or_else(|| {
            ClawError::Execution("request has no retained single-tool identity".into())
        })?;
        let owner = crate::GraphOwner {
            namespace: record.namespace.clone(),
            thread_id: record.thread_id.clone(),
            request_id: record.request_id.clone(),
            trace_id: record.trace_id.clone(),
        };
        self.services
            .graph_runner()
            .owned_tool_outcome(
                &format!("agent:{}:tool:{}", record.trace_id, call.id),
                call,
                &owner,
                &record.snapshot_fingerprint,
            )
            .await
            .map_err(Into::into)
    }

    /// Admit a trusted host's local diagnostic through one non-queued slot.
    /// The kernel independently rejects every side-effecting tool for this run.
    pub async fn start_read_only_with_budget(
        self: &Arc<Self>,
        request: CommandRequest,
        budget: TaskBudget,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        budget.restrict_to_read_only();
        self.start_in_mode(request, budget, None, RunAdmission::Diagnostic)
            .await
            .map_err(|failure| failure.error)
    }

    async fn start_in_mode(
        self: &Arc<Self>,
        request: CommandRequest,
        budget: TaskBudget,
        tool_call: Option<ToolCall>,
        admission_mode: RunAdmission,
    ) -> Result<RunAccepted, RunStartError> {
        let admission_generation = self.optional_work_generation.load(Ordering::Acquire);
        self.check_optional_admission(admission_mode)
            .map_err(RunStartError::rejected)?;
        let mut allowed = self.controller.current().config.runtime.resources.clone();
        let requested = budget
            .checkpoint()
            .map_err(|error| RunStartError::rejected(ClawError::Execution(error.to_string())))?
            .limits;
        if requested.run.max_duration_ms > allowed.run.max_duration_ms {
            return Err(RunStartError::rejected(ClawError::Config(
                "host request cannot extend its task deadline".to_string(),
            )));
        }
        allowed.run.max_duration_ms = requested.run.max_duration_ms;
        if requested != allowed {
            return Err(RunStartError::rejected(ClawError::Config(
                "host request limits differ from the runtime snapshot".to_string(),
            )));
        }
        // Shutdown holds the writer while draining slots. Never reserve a slot behind it.
        let gate = match Arc::clone(&self.run_admission_gate).try_read_owned() {
            Ok(gate) => gate,
            Err(_) => {
                self.ensure_running().map_err(RunStartError::rejected)?;
                // Binding a motion operator can also briefly hold the writer during startup.
                wait_for_permit(
                    &budget,
                    BudgetPhase::Ordinary,
                    Arc::clone(&self.run_admission_gate).read_owned(),
                )
                .await
                .ok_or_else(|| {
                    let reason = if budget.is_cancelled() {
                        "request cancelled before reservation"
                    } else {
                        "request admission deadline expired before reservation"
                    };
                    RunStartError::rejected(ClawError::Execution(reason.into()))
                })?
            }
        };
        // The writer may already have finished or timed out before we acquired the gate.
        let waiting = {
            let phase = self.phase.borrow();
            if *phase != LifecyclePhase::Running {
                return Err(RunStartError::rejected(RuntimeFacadeError::NotAccepting(
                    *phase,
                )));
            }
            self.enter_admission(admission_mode)
                .map_err(RunStartError::rejected)?
        };
        let remaining = budget.remaining(BudgetPhase::Ordinary);
        let facade = Arc::clone(self);
        let worker_budget = budget.clone();
        let (_caller, mut disconnected) = oneshot::channel::<()>();
        let (claim_started, mut claim_handoff) = oneshot::channel();
        #[cfg(all(feature = "robot", unix))]
        let (stop_handoff_ready, stop_handoff_wait) = oneshot::channel();
        let admission = RequestAdmission {
            waiting,
            gate,
            mode: admission_mode,
            generation: admission_generation,
            claim_started,
            #[cfg(all(feature = "robot", unix))]
            stop_handoff_ready,
        };
        // Only durable claim work outlives its caller; abandoned preparation releases admission.
        let worker = tokio::spawn(async move {
            let start = facade.start_budgeted_inner(request, worker_budget, tool_call, admission);
            #[cfg(all(feature = "robot", unix))]
            let start = async move {
                tokio::pin!(start);
                tokio::select! {
                    handle = stop_handoff_wait => match handle {
                        Ok(handle) => drive_with_stop(handle, start, None).await,
                        Err(_) => start.await,
                    },
                    result = &mut start => result,
                }
            };
            tokio::pin!(start);
            let (result, handed_off) = tokio::select! {
                biased;
                handoff = &mut claim_handoff => (start.await, handoff.is_ok()),
                _ = &mut disconnected => return Err(RunStartError::rejected(ClawError::Execution("request caller left before its durable claim".into()))),
                result = &mut start => (result, matches!(claim_handoff.try_recv(), Ok(()))),
            };
            result.map_err(|mut failure| {
                if !handed_off {
                    failure.request_not_admitted = true;
                }
                failure
            })
        });
        match tokio::time::timeout(remaining, worker).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(ClawError::Execution(format!("request admission worker failed: {error}")).into()),
            Err(_) => Err(ClawError::Execution("request admission deadline expired; retry the original request identity to query its result".to_string()).into()),
        }
    }

    async fn start_budgeted_inner(
        self: &Arc<Self>,
        mut request: CommandRequest,
        budget: TaskBudget,
        tool_call: Option<ToolCall>,
        admission: RequestAdmission,
    ) -> Result<RunAccepted, RunStartError> {
        let RequestAdmission {
            gate: _run_admission,
            waiting,
            mode: admission_mode,
            generation: admission_generation,
            claim_started,
            #[cfg(all(feature = "robot", unix))]
            stop_handoff_ready,
        } = admission;
        let _agent_state = self.agent_state_gate.read().await;
        request.validate()?;
        budget
            .check_item_bytes(request.user_message.len())
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        self.ensure_running()?;

        let _claim_gate = self
            .request_claim_gate(&request.thread_id, &request.request_id)
            .lock()
            .await;
        // Once inside the bounded entry, replay precedes execution-slot waiting
        // and agent lookup. A full entry rejects every new caller, including
        // duplicates, so replay traffic cannot create unlimited waiting work.
        // It also intentionally precedes session
        // lookup: the durable request row is the source of truth for a replay,
        // so a temporarily unavailable presentation session must not turn an
        // existing run into a false NotFound error.
        if let Some(record) = self
            .services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
            .await?
        {
            if !crate::session::request_payload_matches_with_tool(
                &record,
                &request.user_message,
                &request.input_parts,
                request.skill_invocations.as_deref(),
                tool_call.as_ref(),
            ) {
                return Err(ClawError::IdempotencyConflict {
                    thread_id: request.thread_id.clone(),
                    request_id: request.request_id.clone(),
                }
                .into());
            }
            validate_durable_replay_identity(&record)?;
            return Ok(RunAccepted {
                thread_id: record.thread_id,
                request_id: record.request_id,
                run_id: record.run_id,
                trace_id: record.trace_id,
                agent_id: record.agent_id,
                snapshot_fingerprint: record.snapshot_fingerprint,
                replay: true,
                dedupe_expires_at: record.dedupe_expires_at.map(|time| time.to_rfc3339()),
            });
        }
        // Reject malformed history before consuming this request's identity.
        let session_agent_id = self
            .get_session(&request.thread_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(request.thread_id.clone()))?
            .agent_id;
        let agent_id = request
            .agent_id
            .clone()
            .or(session_agent_id)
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
            .with_input_parts(request.input_parts.clone())?
            .with_skill_invocations(request.skill_invocations.clone())?
            .with_tool_call(tool_call.clone())?
            .with_task_budget(budget.clone())
            .with_request_ledger(Arc::clone(self.services.session_manager()));
        #[cfg(all(feature = "robot", unix))]
        let mut stop_handoff: Option<Arc<dyn claw_api::extension::ExtensionStopHandle>> = None;
        if let Some(call) = &tool_call {
            let bytes = claw_api::budget::serialized_json_size(
                &(&request, call),
                budget
                    .checkpoint()
                    .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
                    .limits
                    .max_item_bytes,
            )?;
            budget
                .check_item_bytes(bytes)
                .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
            if admission_mode == RunAdmission::Stop {
                let arguments = serde_json::from_str(&call.function.arguments)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                let tool = self
                    .services
                    .kernel()
                    .get_tool(&call.function.name)
                    .ok_or_else(|| ClawError::NotFound(call.function.name.clone()))?;
                let execution = ExecutionRequest::new(
                    &trace_id,
                    &request.user_message,
                    Action::new(&call.id, tool.action_kind(), &call.function.name, arguments),
                )
                .with_snapshot_fingerprint(request.snapshot_fingerprint.clone());
                let prepared = self
                    .services
                    .kernel()
                    .prepare_tool(&execution, None)
                    .await?;
                if let PolicyDecision::Deny { reason } = self
                    .services
                    .kernel()
                    .selected_policy_decision(&prepared, &execution.action.arguments)
                {
                    return Err(ClawError::PermissionDenied(reason).into());
                }
                #[cfg(all(feature = "robot", unix))]
                if let Some(motion) = self.services.motion_reservation()
                    && self
                        .motion_operator
                        .get()
                        .is_none_or(|binding| binding.thread_id == request.thread_id)
                {
                    if !agent.visible_tool_names.contains(motion.motion_tool_name()) {
                        return Err(ClawError::PermissionDenied(
                            "stop tool is outside the original profile".into(),
                        )
                        .into());
                    }
                    let owner: Arc<dyn Send + Sync> =
                        if let Some(binding) = self.motion_operator.get() {
                            binding.identity.clone()
                        } else {
                            // A fresh unbound request cannot borrow another run's control.
                            Arc::new(())
                        };
                    stop_handoff = match motion.reserve_stop_handoff(
                        claw_api::extension::MotionScope::new(
                            owner,
                            request.snapshot_fingerprint.clone(),
                            budget.clone(),
                        ),
                        claw_api::ToolExecutionContext::new(&trace_id, &call.id)
                            .with_run_id(Some(format!("agent:{trace_id}:tool:{}", call.id)))
                            .with_snapshot_fingerprint(Some(request.snapshot_fingerprint.clone())),
                    ) {
                        Ok(Some(handoff)) => Some(handoff),
                        Ok(None) => None,
                        Err(error) => {
                            // The original durable dispatch still owns rejected stop outcomes.
                            tracing::debug!(%error, "stop handoff was not reserved");
                            None
                        }
                    };
                }
            }
        }
        #[cfg(all(feature = "robot", unix))]
        if let Some(handoff) = &stop_handoff {
            let _ = stop_handoff_ready.send(Arc::clone(handoff));
        }
        if let Some(invocations) = &request.skill_invocations {
            let plan = crate::skill_run::freeze_plan(
                self.services.skills(),
                &serde_json::json!({"invocations":invocations}),
                budget
                    .checkpoint()
                    .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
                    .limits
                    .max_item_bytes,
            )?;
            crate::skill_run::validate_plan_visibility(&plan, &agent.visible_tool_names)?;
        }
        let permit = Arc::new(self.start_admitted_work(waiting, &budget).await?);
        let lifetime: Arc<dyn Send + Sync> = permit.clone();
        budget
            .attach_work_lifetime(lifetime)
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let outstanding_gate = self.outstanding_gate.lock().await;
        let outstanding_limit = self.outstanding_capacity;
        let retained_controls = self.controls.read().await.len();
        if retained_controls >= outstanding_limit {
            self.rejected_total.fetch_add(1, Ordering::AcqRel);
            return Err(RuntimeFacadeError::Busy {
                scope: "runtime_controls".to_string(),
                limit: outstanding_limit,
                active: retained_controls,
            }
            .into());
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
            }
            .into());
        }
        self.outstanding_peak
            .fetch_max(outstanding.saturating_add(1), Ordering::AcqRel);
        if budget.remaining(BudgetPhase::Ordinary).is_zero() {
            return Err(ClawError::Execution(
                "request expired or cancelled before its durable claim".to_string(),
            )
            .into());
        }
        let budget_checkpoint = budget
            .checkpoint()
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let work = budget
            .try_begin_work(BudgetPhase::Ordinary)
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let _ = claim_started.send(());
        let start = self
            .services
            .session_manager()
            .begin_request_with_task_budget(
                identity,
                &request.user_message,
                &agent_id,
                &run_id,
                &tool_profile,
                &request.input_parts,
                request.skill_invocations.as_deref(),
                tool_call.as_ref(),
                Some(outstanding_limit),
                &budget_checkpoint,
                budget.clone(),
                work,
            )
            .await;
        let start = match start {
            Ok(start) => start,
            Err(crate::session::RequestClaimError::Rejected(error)) => {
                return Err(RunStartError::rejected(error));
            }
            Err(crate::session::RequestClaimError::PersistenceIncomplete(error)) => {
                tracing::error!(%error, "request claim persistence is incomplete");
                quiesce_if_running(&self.phase);
                return Err(error.into());
            }
        };
        let created_record = match start {
            crate::RequestStart::Existing(record) => {
                validate_durable_replay_identity(&record)?;
                return Ok(RunAccepted {
                    thread_id: record.thread_id,
                    request_id: record.request_id,
                    run_id: record.run_id,
                    trace_id: record.trace_id,
                    agent_id: record.agent_id,
                    snapshot_fingerprint: record.snapshot_fingerprint,
                    replay: true,
                    dedupe_expires_at: record.dedupe_expires_at.map(|time| time.to_rfc3339()),
                });
            }
            crate::RequestStart::Created(record) => record,
        };

        // Only a created claim can supersede an in-flight model decision.
        self.task_versions.bump(&request.thread_id);

        let dedupe_expires_at = created_record
            .dedupe_expires_at
            .map(|time| time.to_rfc3339());
        agent.bind_saved_input_parts(created_record.input_parts.clone())?;
        request.input_parts.clone_from(&created_record.input_parts);
        agent.set_graph_owner(crate::GraphOwner {
            namespace: created_record.namespace,
            thread_id: created_record.thread_id,
            request_id: created_record.request_id,
            trace_id: created_record.trace_id,
        });

        let provider_cancel = agent.provider_cancel_signal();
        let visible_tool_names = Arc::clone(&agent.visible_tool_names);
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
            visible_tool_names,
            agent,
            session: Arc::clone(self.services.session_manager()),
            task_budget: Some(budget),
            projection_admission: StdMutex::new(Arc::downgrade(&permit)),
            admission_mode,
            dedupe_expires_at: dedupe_expires_at.clone(),
            event_tx,
            sequence: AtomicU64::new(0),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            cancel_reason: Mutex::new(None),
            cancellation_permit: StdMutex::new(None),
            cancellation_persist_waiters: StdMutex::new(Vec::new()),
            cancellation_settled: std::sync::atomic::AtomicBool::new(false),
            cancellation_durability_epoch: std::sync::atomic::AtomicU64::new(0),
            cancellation_durability_concluded: tokio::sync::Notify::new(),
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
            provider_abort: Arc::new(StdMutex::new(None)),
            inflight_persist: StdMutex::new(None),
            inflight_persist_done: StdMutex::new(None),
            token_accumulator: StdMutex::new(String::new()),
            token_batch_peak: Arc::clone(&self.token_batch_peak),
            token_marker_pending: std::sync::atomic::AtomicBool::new(false),
            token_resync: std::sync::atomic::AtomicBool::new(false),
            event_gate: StdMutex::new(()),
            lifecycle_gate: Arc::new(Mutex::new(())),
            execution_active: std::sync::atomic::AtomicBool::new(false),
            terminal_claimed: std::sync::atomic::AtomicBool::new(false),
            lifecycle_handed_off: std::sync::atomic::AtomicBool::new(false),
            known_recovery: StdMutex::new(None),
            #[cfg(test)]
            marker_test_hook: StdMutex::new(None),
            #[cfg(test)]
            test_drop_event_completion: std::sync::atomic::AtomicBool::new(false),
            inflight_actions: StdMutex::new(BTreeMap::new()),
            inflight_overflow: std::sync::atomic::AtomicBool::new(false),
        });
        if let Err(error) = self
            .register_control(
                Arc::clone(&control),
                admission_generation,
                Arc::clone(&permit),
            )
            .await
        {
            self.remove_control(&control).await;
            if let Err(cleanup_error) = self
                .services
                .session_manager()
                .mark_request_failed(
                    RUNTIME_NAMESPACE,
                    &control.request,
                    "budget persistence failed",
                )
                .await
            {
                return Err(ClawError::Execution(format!(
                    "{error}; durable claim cleanup failed: {cleanup_error}"
                ))
                .into());
            }
            return Err(error.into());
        }
        drop(outstanding_gate);
        drop(_claim_gate);
        self.spawn_event_worker(Arc::clone(&control), event_rx);
        let accepted_event_sent = control.send_event(PendingEvent {
            state: RunLifecycleState::Accepted,
            kind: RuntimeEventKind::Accepted,
            ecc: None,
            action_id: None,
        });
        if !accepted_event_sent && control.session.managed_wal_enabled() {
            // A budget cancelled at registration refuses ordinary work by
            // design (see `send_event_inner`): the accepted projection is
            // dropped without failing the stream, and the run proceeds on its
            // cancellation path instead of failing admission.
            let budget_cancelled = control
                .task_budget
                .as_ref()
                .is_some_and(TaskBudget::is_cancelled);
            let stream_intact = !control.event_failed.load(Ordering::Acquire)
                && !control.worker_stop.load(Ordering::Acquire);
            if !(budget_cancelled && stream_intact) {
                control.agent_done_flag.store(true, Ordering::Release);
                control.agent_done.notify_waiters();
                control
                    .event_compensation_failed
                    .store(true, Ordering::Release);
                quiesce_if_running(&self.phase);
                return Err(ClawError::Execution(format!(
                    "could not queue the accepted runtime event: {}",
                    control.failure_reason()
                ))
                .into());
            }
        }
        if !self.spawn_agent_run(
            Arc::clone(&control),
            permit,
            None,
            #[cfg(all(feature = "robot", unix))]
            stop_handoff,
        ) {
            let error = ClawError::Execution("agent worker spawn was rejected".to_string());
            // Drain/drop the Accepted event before compensating the durable
            // claim.  Otherwise that already queued event could be persisted
            // after this update and reopen the request as Accepted.
            control.terminal_claimed.store(true, Ordering::Release);
            if !self.stop_control_worker_and_wait(&control).await {
                self.remove_control(&control).await;
                return Err(ClawError::Execution(
                    "agent worker spawn cleanup timed out".to_string(),
                )
                .into());
            }
            if let Err(cleanup_error) = self
                .services
                .session_manager()
                .mark_request_failed(RUNTIME_NAMESPACE, &control.request, "worker spawn rejected")
                .await
            {
                self.remove_control(&control).await;
                return Err(cleanup_error.into());
            }
            self.remove_control(&control).await;
            return Err(error.into());
        }
        Ok(RunAccepted {
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            run_id,
            trace_id: control.trace_id.clone(),
            agent_id: control.agent_id.clone(),
            snapshot_fingerprint: control.request.snapshot_fingerprint.clone(),
            replay: false,
            dedupe_expires_at,
        })
    }

    pub async fn resume(
        self: &Arc<Self>,
        run_id: &str,
        approved: bool,
    ) -> Result<RunAccepted, RuntimeFacadeError> {
        let admission_generation = self.optional_work_generation.load(Ordering::Acquire);
        let _run_admission = self.run_admission_gate.read().await;
        let _agent_state = self.agent_state_gate.read().await;
        self.ensure_running()?;
        let pending = (!approved).then(|| {
            PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                6,
            )
        });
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
            self.attach_durable_control(record, admission_generation)
                .await?
        };
        let lifecycle_gate = Arc::clone(&control.lifecycle_gate).lock_owned().await;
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
            if self
                .cancel_control(&control, "confirmation rejected", lifecycle_gate, pending)
                .await?
                == CancelDisposition::AlreadyTerminal
            {
                return Err(
                    ClawError::Config(format!("run '{run_id}' is already terminal")).into(),
                );
            }
            return Ok(RunAccepted {
                thread_id: control.request.thread_id.clone(),
                request_id: control.request.request_id.clone(),
                run_id: control.run_id.clone(),
                trace_id: control.trace_id.clone(),
                agent_id: control.agent_id.clone(),
                snapshot_fingerprint: control.request.snapshot_fingerprint.clone(),
                replay: true,
                dedupe_expires_at: control.dedupe_expires_at.clone(),
            });
        }
        self.check_optional_admission(control.admission_mode)?;
        let record = self
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(run_id.into()))?;
        if let Some(reason) = self.request_mode_error(&record).await? {
            return Err(ClawError::ContextRecoveryRequired {
                trace_id: record.trace_id,
                run_id: record.run_id,
                reason,
            }
            .into());
        }
        if control.execution_active.load(Ordering::Acquire) {
            return Err(RuntimeFacadeError::Claw(ClawError::Config(format!(
                "run '{run_id}' is already being resumed"
            ))));
        }
        {
            let agent = control.agent.lock().await;
            if agent.tool_call != record.tool_call
                || agent.skill_invocations != record.skill_invocations
            {
                return Err(ClawError::ContextRecoveryRequired {
                    trace_id: record.trace_id,
                    run_id: record.run_id,
                    reason: "saved request mode differs from its original lease".into(),
                }
                .into());
            }
        }
        // Reacquire the run slot before resolving the graph confirmation: the
        // approval path may execute the durable tool immediately.
        let budget = control.task_budget.as_ref().ok_or_else(|| {
            ClawError::Execution("legacy request has no verifiable original budget; autonomous resume is unavailable".to_string())
        })?;
        if budget.is_cancelled() {
            return Err(ClawError::Execution(
                "cancelled task budget cannot resume the pending action".to_string(),
            )
            .into());
        }
        let permit = Arc::new(
            self.start_admitted_work(self.enter_admission(control.admission_mode)?, budget)
                .await?,
        );
        let lifetime: Arc<dyn Send + Sync> = permit.clone();
        budget
            .attach_work_lifetime(lifetime)
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        *control.projection_admission.lock().map_err(|_| {
            ClawError::Execution("projection admission lock is poisoned".to_string())
        })? = Arc::downgrade(&permit);
        // The original worker owns approval execution, cancellation and final projection.
        if !self.spawn_agent_run(
            control.clone(),
            permit,
            Some(durable_run_id),
            #[cfg(all(feature = "robot", unix))]
            None,
        ) {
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
            dedupe_expires_at: control.dedupe_expires_at.clone(),
        })
    }

    pub async fn cancel(
        self: &Arc<Self>,
        run_id: &str,
        reason: &str,
    ) -> Result<(), RuntimeFacadeError> {
        match self.cancel_run(run_id, reason, false).await? {
            CancelDisposition::Accepted => Ok(()),
            CancelDisposition::AlreadyTerminal => {
                Err(ClawError::Config(format!("run '{run_id}' is already terminal")).into())
            }
        }
    }

    async fn cancel_run(
        self: &Arc<Self>,
        run_id: &str,
        reason: &str,
        shutdown_holds_admission: bool,
    ) -> Result<CancelDisposition, RuntimeFacadeError> {
        let pending = if shutdown_holds_admission {
            PendingEventGuard::new(
                Arc::clone(&self.pending_events),
                Arc::clone(&self.flush_notify),
                6,
            )
        } else {
            self.register_retention_caller().await?
        };
        let admission_generation = self.optional_work_generation.load(Ordering::Acquire);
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
            if record.lifecycle_state == RunLifecycleState::Cancelled {
                return Ok(CancelDisposition::Accepted);
            }
            if is_terminal(record.lifecycle_state) {
                return Ok(CancelDisposition::AlreadyTerminal);
            }
            self.attach_durable_control(record, admission_generation)
                .await?
        };
        let lifecycle_gate = Arc::clone(&control.lifecycle_gate).lock_owned().await;
        let (state, projected_recovery) = {
            let snapshot = control.snapshot.lock().await;
            (snapshot.state, snapshot.pending_action.clone())
        };
        if let Some(action) = control.known_recovery().or_else(|| {
            (state == RunLifecycleState::RecoveryRequired)
                .then_some(projected_recovery)
                .flatten()
        }) {
            return Err(control.recovery_error(&action).into());
        }
        if state == RunLifecycleState::RecoveryRequired {
            return Err(ClawError::Execution(
                "run requires recovery but its action identity is unavailable".to_string(),
            )
            .into());
        }
        // Repeating an accepted cancellation does not assert that in-flight
        // work stopped, but Ok must still mean the mandatory projections
        // settled (2026-11-15 执行书 §三 rule 1): ground the reply in the
        // durable record, or wait — bounded — for the first cancel's
        // durability conclusion instead of asserting a success it has not
        // earned. The gate guard is released first so the projection writes
        // are not blocked while the reply waits.
        if state == RunLifecycleState::Cancelled
            || (control.cancelled.load(Ordering::Acquire) && !is_terminal(state))
        {
            drop(lifecycle_gate);
            return self.settle_repeated_cancel(&control).await;
        }
        if control.terminal_claimed.load(Ordering::Acquire) {
            return Ok(CancelDisposition::AlreadyTerminal);
        }
        self.cancel_control(&control, reason, lifecycle_gate, Some(pending))
            .await
    }

    async fn cancel_control(
        self: &Arc<Self>,
        control: &Arc<RunControl>,
        reason: &str,
        lifecycle_gate: tokio::sync::OwnedMutexGuard<()>,
        pending: Option<PendingEventGuard>,
    ) -> Result<CancelDisposition, RuntimeFacadeError> {
        if !control.session.managed_wal_enabled() {
            let _lifecycle_gate = lifecycle_gate;
            let _pending = pending;
            return self.cancel_control_inner(control, reason, None).await;
        }
        let permit = control
            .task_budget
            .as_ref()
            .filter(|budget| budget.has_work_lifetime())
            .and_then(|budget| budget.try_begin_work(BudgetPhase::Recovery).ok())
            .map(EventPermit::Request);
        let permit = match permit {
            Some(permit) => permit,
            None => {
                EventPermit::Control(Arc::new(self.diagnostic_slots.try_enter()?.start().await?))
            }
        };
        let facade = Arc::clone(self);
        let control = Arc::clone(control);
        // Kept for the post-worker durability wait: the worker task moves its
        // own clone, and the wait must observe the control after the gates drop.
        let control_for_durability = Arc::clone(&control);
        let reason = reason.to_string();
        let task = tokio::spawn(async move {
            let _lifecycle_gate = lifecycle_gate;
            let _pending = pending;
            control.store_cancellation_permit(permit.clone())?;
            let result = std::panic::AssertUnwindSafe(facade.cancel_control_inner(
                &control,
                &reason,
                Some(&permit),
            ))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                Err(RuntimeFacadeError::Claw(ClawError::Execution(
                    "cancellation worker panicked".to_string(),
                )))
            });
            if !matches!(&result, Ok(CancelDisposition::Accepted)) {
                drop(control.take_cancellation_permit());
            }
            if control.session.managed_wal_enabled()
                && (control.event_failed.load(Ordering::Acquire)
                    || control.agent_done_flag.load(Ordering::Acquire))
            {
                // A closed event stream can never deliver a queued
                // cancellation event, and an exited agent worker can never
                // consume the stored permit either. Keep the one-slot
                // diagnostic budget available instead of pinning it until
                // the agent supervisor drains.
                drop(control.take_cancellation_permit());
            }
            if let Err(error) = &result
                && !matches!(
                    error,
                    RuntimeFacadeError::Claw(ClawError::RecoveryRequired { .. })
                )
            {
                control
                    .agent_compensation_failed
                    .store(true, Ordering::Release);
                quiesce_if_running(&facade.phase);
                tracing::error!(%error, run_id = %control.run_id, "cancellation did not complete");
            }
            result
        });
        let disposition = match task.await.map_err(|error| {
            RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "cancellation worker failed: {error}"
            )))
        }) {
            Ok(Ok(disposition)) => disposition,
            Ok(Err(error)) | Err(error) => {
                // The worker task failed before its durability wait could
                // run: drain the waiters it pushed so they cannot linger in
                // the registry, and report the failure honestly. The queued
                // projections still settle on their own; their oneshots
                // simply have no listener once drained.
                let drained = {
                    let mut waiters = control_for_durability
                        .cancellation_persist_waiters
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    std::mem::take(&mut *waiters).len()
                };
                if drained > 0 {
                    tracing::error!(
                        run_id = %control_for_durability.run_id,
                        drained_waiters = drained,
                        "cancellation worker failed before its durability wait; \
                         drained its durability waiters",
                    );
                }
                return Err(error);
            }
        };
        // The worker task has ended, so its lifecycle-gate guard is released
        // and the queued mandatory projections can persist. Wait — bounded —
        // before replying so Ok means durable; otherwise surface the failure
        // instead of claiming a success that only meant "enqueued".
        self.await_cancellation_durability(&control_for_durability)
            .await?;
        Ok(disposition)
    }

    /// Ok cancellation replies must imply the mandatory Cancelling/Cancelled
    /// projections are durable, not merely queued: the reply contract claims
    /// the cancellation flow completed, and a pending durable projection is
    /// part of that completion (2026-11-14 diagnostic round, design doc
    /// §7.2/§7.4). Called after the cancellation worker released its
    /// lifecycle-gate guard so the persist tasks can proceed while we wait.
    async fn await_cancellation_durability(
        self: &Arc<Self>,
        control: &Arc<RunControl>,
    ) -> Result<(), RuntimeFacadeError> {
        let waiters = {
            let mut waiters = control
                .cancellation_persist_waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *waiters)
        };
        if waiters.is_empty() {
            // A concurrent durability wait may own this control's projections;
            // publishing a conclusion here would let a repeated cancel skip
            // its wait on an unproven claim. Stay silent — settle_repeated_cancel
            // grounds such replies in the durable record instead.
            return Ok(());
        }
        let deadline = TokioInstant::now() + CANCEL_DURABILITY_WAIT;
        let outstanding = waiters.len();
        let mut outcome: Result<(), RuntimeFacadeError> = Ok(());
        for waiter in waiters {
            let settled = tokio::time::timeout_at(deadline, waiter).await;
            let failure_reason = match settled {
                // The oneshot fires only after the projection's durable write
                // succeeded (the event worker sends it past persist success).
                Ok(Ok(())) => continue,
                // The worker dropped the sender without persisting: persist
                // failure, late-event discard, or a worker stop that drained
                // the queue. Treating RecvError as "persisted" would resurrect
                // the ok_but_not_persisted contradiction on this path.
                Ok(Err(_)) => "the event worker discarded the projection without persisting it",
                Err(_) => "the reply deadline elapsed",
            };
            // A durable terminal winner remains authoritative after its event worker stops.
            let stream_healthy = !control.event_failed.load(Ordering::Acquire)
                && !control.worker_stop.load(Ordering::Acquire);
            if let Some(record) = self
                .services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
                .await?
                && record.trace_id == control.trace_id
                && record.thread_id == control.request.thread_id
                && record.request_id == control.request.request_id
            {
                if record.lifecycle_state == RunLifecycleState::Cancelled
                    || (record.lifecycle_state == RunLifecycleState::Cancelling && stream_healthy)
                {
                    continue;
                }
                if is_terminal(record.lifecycle_state) {
                    outcome = Err(ClawError::Config(format!(
                        "run '{}' is already terminal ({:?})",
                        control.run_id, record.lifecycle_state
                    ))
                    .into());
                    break;
                }
            }
            tracing::error!(
                run_id = %control.run_id,
                outstanding_projections = outstanding,
                pending_events = control.pending_events.load(Ordering::Acquire),
                event_failed = control.event_failed.load(Ordering::Acquire),
                worker_stop = control.worker_stop.load(Ordering::Acquire),
                failure_reason,
                "cancellation durable projection did not settle before the reply deadline",
            );
            outcome = Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "cancellation for run '{}' was accepted but its durable projection did not settle within {CANCEL_DURABILITY_WAIT:?} ({failure_reason})",
                control.run_id,
            ))));
            break;
        }
        // Publish the conclusion for repeated cancels: they must not report
        // Ok ahead of this wait, and they must not wait forever when it
        // concluded with a failure. The epoch is bumped before the settled
        // store so a waiter that observes the epoch change can re-read the
        // newer settled value.
        control
            .cancellation_durability_epoch
            .fetch_add(1, Ordering::AcqRel);
        control
            .cancellation_settled
            .store(outcome.is_ok(), Ordering::Release);
        control.cancellation_durability_concluded.notify_waiters();
        outcome
    }

    /// Ground a repeated cancel's reply in durable facts: a record already
    /// Cancelled needs no wait; a record already otherwise terminal answers
    /// with the established already-terminal disposition; anything else waits
    /// — bounded — for the in-flight first cancel's durability conclusion and
    /// reports the honest outcome instead of a success it has not earned.
    async fn settle_repeated_cancel(
        self: &Arc<Self>,
        control: &Arc<RunControl>,
    ) -> Result<CancelDisposition, RuntimeFacadeError> {
        if let Ok(Some(record)) = self
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
        {
            if record.lifecycle_state == RunLifecycleState::Cancelled {
                return Ok(CancelDisposition::Accepted);
            }
            if is_terminal(record.lifecycle_state) {
                return Ok(CancelDisposition::AlreadyTerminal);
            }
            // The mandatory Cancelling projection itself is durable and the
            // stream is healthy: the accepted cancellation is settled even
            // though the terminal Cancelled event may still be in flight. A
            // latched stream means the record's advance cannot be trusted —
            // fall through to the in-flight conclusion below.
            if record.lifecycle_state == RunLifecycleState::Cancelling
                && !control.event_failed.load(Ordering::Acquire)
                && !control.worker_stop.load(Ordering::Acquire)
            {
                return Ok(CancelDisposition::Accepted);
            }
        }
        let start_epoch = control
            .cancellation_durability_epoch
            .load(Ordering::Acquire);
        let deadline = TokioInstant::now() + CANCEL_DURABILITY_WAIT;
        loop {
            if control.cancellation_settled.load(Ordering::Acquire) {
                return Ok(CancelDisposition::Accepted);
            }
            if control
                .cancellation_durability_epoch
                .load(Ordering::Acquire)
                != start_epoch
            {
                // The first cancel's durability wait concluded without full
                // settlement: repeating it must not claim success either.
                // Re-read settled after the epoch observation — the publisher
                // stores settled after bumping the epoch, so the newer value
                // is already visible once the epoch changed.
                if control.cancellation_settled.load(Ordering::Acquire) {
                    return Ok(CancelDisposition::Accepted);
                }
                return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                    "cancellation for run '{}' was accepted earlier but its durable projection did not settle",
                    control.run_id
                ))));
            }
            match timeout_at(
                deadline,
                control.cancellation_durability_concluded.notified(),
            )
            .await
            {
                Ok(_) => continue,
                Err(_) => {
                    if control.cancellation_settled.load(Ordering::Acquire) {
                        return Ok(CancelDisposition::Accepted);
                    }
                    return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                        "cancellation for run '{}' was accepted earlier but its durable projection did not settle within {CANCEL_DURABILITY_WAIT:?}",
                        control.run_id
                    ))));
                }
            }
        }
    }

    async fn cancel_control_inner(
        &self,
        control: &Arc<RunControl>,
        reason: &str,
        permit: Option<&EventPermit>,
    ) -> Result<CancelDisposition, RuntimeFacadeError> {
        if let Some(action) = control.known_recovery() {
            return Err(control.recovery_error(&action).into());
        }
        if let Some(budget) = &control.task_budget {
            budget.cancel();
            if let Some(signal) = &control.provider_cancel {
                let _ = signal.send(true);
            }
            let checkpoint = budget
                .checkpoint()
                .map_err(|error| ClawError::Execution(error.to_string()))?;
            let owner = crate::GraphOwner {
                namespace: RUNTIME_NAMESPACE.to_string(),
                thread_id: control.request.thread_id.clone(),
                request_id: control.request.request_id.clone(),
                trace_id: control.trace_id.clone(),
            };
            match permit {
                Some(EventPermit::Request(work)) => {
                    control
                        .session
                        .update_request_budget_for_owner(&owner, &checkpoint, work.clone())
                        .await?
                }
                Some(EventPermit::Control(permit)) => {
                    control
                        .session
                        .update_request_budget_for_control(&owner, &checkpoint, Arc::clone(permit))
                        .await?
                }
                None => {
                    self.services
                        .session_manager()
                        .update_request_budget(
                            RUNTIME_NAMESPACE,
                            &control.request.thread_id,
                            &control.request.request_id,
                            &checkpoint,
                        )
                        .await?
                }
            }
        }
        let run_id = &control.run_id;
        if control.terminal_claimed.load(Ordering::Acquire) {
            return Ok(CancelDisposition::AlreadyTerminal);
        }
        let (state, projected_action) = {
            let snapshot = control.snapshot.lock().await;
            (snapshot.state, snapshot.pending_action.clone())
        };
        if state == RunLifecycleState::RecoveryRequired {
            return Err(match projected_action {
                Some(action) => control.recovery_error(&action),
                None => ClawError::Execution(
                    "run requires recovery but its action identity is unavailable".to_string(),
                ),
            }
            .into());
        }
        let action_hint = control.recovery_action_for_inflight().or(projected_action);
        let durable_run_id = action_hint
            .as_ref()
            .map(|action| action.run_id.clone())
            .unwrap_or_else(|| run_id.clone());
        if is_terminal(state) {
            return Ok(CancelDisposition::AlreadyTerminal);
        }
        if control.cancelled.swap(true, Ordering::AcqRel) {
            return Ok(CancelDisposition::Accepted);
        }
        *control.cancel_reason.lock().await = Some(reason.to_string());
        let cancelling_sent = control.send_tracked_cancellation_event(
            PendingEvent {
                state: RunLifecycleState::Cancelling,
                kind: RuntimeEventKind::Cancelled {
                    reason: format!("cancellation requested: {reason}"),
                },
                ecc: None,
                action_id: None,
            },
            permit,
        );
        if !cancelling_sent && control.session.managed_wal_enabled() {
            // The event stream closed earlier (its failure is latched). Fall
            // back to the synchronous managed compensation so the
            // cancellation still settles durably instead of erroring out;
            // repeated cancels stay idempotent through the `cancelled` flag.
            // The compensation is a new durable event: its sequence must
            // advance past the ledger's current cursor (the CAS guard refuses
            // same-cursor writes).
            let durable = self
                .services
                .session_manager()
                .get_request(
                    RUNTIME_NAMESPACE,
                    &control.request.thread_id,
                    &control.request.request_id,
                )
                .await?
                .ok_or_else(|| ClawError::NotFound(control.run_id.clone()))?;
            let held_permit = match permit {
                Some(EventPermit::Control(permit)) => Some(Arc::clone(permit)),
                _ => None,
            };
            self.compensate_lifecycle_with_permit(
                control,
                crate::RequestLifecycleUpdate {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: &control.request.thread_id,
                    request_id: &control.request.request_id,
                    lifecycle_state: RunLifecycleState::Cancelling,
                    sequence: durable.last_sequence + 1,
                    messages: &[],
                    ack_required: false,
                    recovery_action: None,
                },
                held_permit,
            )
            .await
            .map_err(|error| match error {
                crate::session::ManagedEventError::NotCommitted(error)
                | crate::session::ManagedEventError::Incomplete(error) => error,
            })?;
        }
        if let Some(sender) = &control.provider_cancel {
            sender.send_replace(true);
        }
        let command = crate::GraphCommand::Cancel {
            run_id: durable_run_id.clone(),
            reason: reason.to_string(),
        };
        let outcome = if let Some(budget) = &control.task_budget {
            self.services
                .graph_runner()
                .command_with_owner_and_budget(
                    command,
                    Some(crate::GraphOwner {
                        namespace: RUNTIME_NAMESPACE.into(),
                        thread_id: control.request.thread_id.clone(),
                        request_id: control.request.request_id.clone(),
                        trace_id: control.trace_id.clone(),
                    }),
                    budget.clone(),
                )
                .await
        } else {
            self.services.graph_runner().command(command).await
        };
        match outcome {
            crate::GraphOutcome::Cancelled => {
                self.cancel_waiting_skill_parents(control, &durable_run_id, reason)
                    .await?;
                let cancelled_sent = control.send_tracked_cancellation_event(
                    PendingEvent {
                        state: RunLifecycleState::Cancelled,
                        kind: RuntimeEventKind::Cancelled {
                            reason: reason.to_string(),
                        },
                        ecc: None,
                        action_id: None,
                    },
                    permit,
                );
                if !cancelled_sent && control.session.managed_wal_enabled() {
                    // Synchronous fallback for the terminal Cancelled event
                    // when the event stream is closed (see the Cancelling
                    // fallback above).
                    let durable = self
                        .services
                        .session_manager()
                        .get_request(
                            RUNTIME_NAMESPACE,
                            &control.request.thread_id,
                            &control.request.request_id,
                        )
                        .await?
                        .ok_or_else(|| ClawError::NotFound(control.run_id.clone()))?;
                    let held_permit = match permit {
                        Some(EventPermit::Control(permit)) => Some(Arc::clone(permit)),
                        _ => None,
                    };
                    self.compensate_lifecycle_with_permit(
                        control,
                        crate::RequestLifecycleUpdate {
                            namespace: RUNTIME_NAMESPACE,
                            thread_id: &control.request.thread_id,
                            request_id: &control.request.request_id,
                            lifecycle_state: RunLifecycleState::Cancelled,
                            sequence: durable.last_sequence + 1,
                            messages: &[],
                            ack_required: false,
                            recovery_action: None,
                        },
                        held_permit,
                    )
                    .await
                    .map_err(|error| match error {
                        crate::session::ManagedEventError::NotCommitted(error)
                        | crate::session::ManagedEventError::Incomplete(error) => error,
                    })?;
                }
                if cancelled_sent && control.session.managed_wal_enabled() {
                    control.terminal_claimed.store(true, Ordering::Release);
                    control.lifecycle_handed_off.store(true, Ordering::Release);
                    drop(control.take_cancellation_permit());
                }
                Ok(CancelDisposition::Accepted)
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
                    if !control.send_cancellation_event(pending, permit) {
                        return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                            "durable cancellation event could not be queued".to_string(),
                        )));
                    }
                    if control.session.managed_wal_enabled() {
                        control.lifecycle_handed_off.store(true, Ordering::Release);
                        drop(control.take_cancellation_permit());
                    }
                }
                Ok(CancelDisposition::Accepted)
            }
            crate::GraphOutcome::Completed(_) | crate::GraphOutcome::Recovered(_) => {
                // Defensive: the cancel command never answers Completed. A
                // graph-level refusal leaves the run's own lifecycle intact,
                // so the reply stays an honest retryable error and queues no
                // synthetic Failed projection — forging one would create a
                // second terminal state and stop the event worker through the
                // terminal-event branch (2026-11-15 执行书 §三 rule 2 / §四).
                Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                    "durable cancellation failed for run '{run_id}': the graph answered Completed"
                ))))
            }
            crate::GraphOutcome::Failed(message) => {
                // Terminal-race refusals fold into the established "already
                // terminal" business vocabulary; every other failure (busy
                // slots, store errors, worker panics) stays a retryable system
                // refusal carrying the graph's real reason. Neither queues a
                // synthetic Failed projection (same contract as above).
                if message.contains(crate::graph::CANCEL_COMPLETED_RUN_REFUSAL)
                    || message.contains(crate::graph::CANCEL_FAILED_RUN_REFUSAL)
                {
                    return Ok(CancelDisposition::AlreadyTerminal);
                }
                Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                    "durable cancellation failed for run '{run_id}': {message}"
                ))))
            }
            crate::GraphOutcome::Interrupted(crate::Interrupt::Busy { .. }) => {
                // Cancellation is registered; the original worker still owns its permits.
                Ok(CancelDisposition::Accepted)
            }
            crate::GraphOutcome::Interrupted(crate::Interrupt::UncertainSideEffect {
                action_id,
                tool_name,
            }) => {
                let action = ActionSummary {
                    run_id: durable_run_id.clone(),
                    action_id: action_id.clone(),
                    tool_name: tool_name.clone(),
                    reason: "uncertain side effect requires operator recovery".to_string(),
                };
                control.remember_recovery(action.clone());
                let _ = control.send_cancellation_event(
                    PendingEvent {
                        state: RunLifecycleState::RecoveryRequired,
                        kind: RuntimeEventKind::RecoveryRequired {
                            action_id,
                            tool_name,
                        },
                        ecc: None,
                        action_id: Some(durable_run_id.clone()),
                    },
                    permit,
                );
                Err(control.recovery_error(&action).into())
            }
            crate::GraphOutcome::Interrupted(interrupt) => Err(interrupt
                .into_error(control.trace_id.clone(), durable_run_id)
                .into()),
        }
    }

    async fn cancel_waiting_skill_parents(
        &self,
        control: &RunControl,
        child_run_id: &str,
        reason: &str,
    ) -> Result<(), RuntimeFacadeError> {
        let Some(checkpoint) = self
            .services
            .checkpoint_manager()
            .load(&control.trace_id)
            .await?
        else {
            return Ok(());
        };
        let owner = crate::GraphOwner {
            namespace: RUNTIME_NAMESPACE.into(),
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            trace_id: control.trace_id.clone(),
        };
        for call in checkpoint.pending_tool_calls {
            if call.function.name != crate::skill_run::SKILL_RUN_TOOL {
                continue;
            }
            let parent_run = format!("agent:{}:tool:{}", control.trace_id, call.id);
            let Some(parent) = crate::CheckpointStore::load(
                self.services.checkpoint_store().as_ref(),
                &parent_run,
            )
            .await?
            else {
                continue;
            };
            let Some(crate::Interrupt::Child(interruption)) = &parent.interrupt else {
                continue;
            };
            if interruption.run_id() != child_run_id {
                continue;
            }
            if parent.owner.as_ref() != Some(&owner) {
                return Err(ClawError::PermissionDenied(
                    "skill cancellation owner mismatch".into(),
                )
                .into());
            }
            let budget = control.task_budget.as_ref().ok_or_else(|| {
                ClawError::Execution("skill cancellation requires its original budget".into())
            })?;
            let child = self
                .services
                .graph_runner()
                .child_checkpoint(&parent, interruption, budget)
                .await
                .map_err(ClawError::Execution)?;
            if child.status != crate::RunStatus::Cancelled {
                return Err(ClawError::Execution(
                    "skill child cancellation has not settled".into(),
                )
                .into());
            }
            match self
                .services
                .graph_runner()
                .command_with_owner_and_budget(
                    crate::GraphCommand::Cancel {
                        run_id: parent_run,
                        reason: reason.into(),
                    },
                    Some(owner.clone()),
                    budget.clone(),
                )
                .await
            {
                crate::GraphOutcome::Cancelled => {}
                outcome => {
                    return Err(ClawError::Execution(format!(
                        "skill parent cancellation did not settle: {outcome:?}"
                    ))
                    .into());
                }
            }
        }
        Ok(())
    }

    async fn request_mode_error(
        &self,
        record: &crate::RequestRecord,
    ) -> Result<Option<String>, ClawError> {
        let checkpoint = self
            .services
            .checkpoint_manager()
            .load(&record.trace_id)
            .await?;
        Ok(match checkpoint {
            Some(checkpoint)
                if checkpoint.phase == crate::AgentCheckpointPhase::ToolsPending
                    && checkpoint.tool_call.as_ref().is_some_and(|call| {
                        checkpoint.pending_tool_calls.as_slice() != std::slice::from_ref(call)
                    }) =>
            {
                Some("single-tool checkpoint lost its original pending action".into())
            }
            Some(checkpoint)
                if checkpoint.tool_call != record.tool_call
                    || checkpoint.skill_invocations != record.skill_invocations =>
            {
                Some("request and checkpoint execution modes do not match".into())
            }
            Some(checkpoint)
                if checkpoint.phase == crate::AgentCheckpointPhase::ToolsPending
                    && checkpoint.tool_call.is_none()
                    && checkpoint.skill_invocations.is_none()
                    && record
                        .budget
                        .as_ref()
                        .is_some_and(|budget| budget.usage.provider_calls == 0) =>
            {
                Some("pending tool has no established request mode".into())
            }
            None if record.tool_call.is_some() => {
                Some("single-tool checkpoint is unavailable".into())
            }
            _ => None,
        })
    }

    /// Rebuild an in-memory control for an active durable run after a host
    /// restart. This never calls the provider; it only restores the exact
    /// snapshot, Agent conversation and durable graph identity needed for a
    /// subsequent resume or cancel.
    async fn attach_durable_control(
        self: &Arc<Self>,
        mut record: crate::RequestRecord,
        admission_generation: u64,
    ) -> Result<Arc<RunControl>, RuntimeFacadeError> {
        record.ecc = self
            .services
            .session_manager()
            .get_ecc_cycle(RUNTIME_NAMESPACE, &record.run_id)
            .await?;
        let lease = self.controller.lease_for(&record.snapshot_fingerprint);
        let task_budget = record
            .budget
            .as_ref()
            .map(|checkpoint| {
                TaskBudget::from_checkpoint(checkpoint.clone(), Instant::now(), chrono::Utc::now())
                    .map_err(|error| ClawError::Execution(error.to_string()))
            })
            .transpose();
        let tracked = self
            .services
            .session_manager()
            .graph_retention_tracked(&record.namespace, &record.thread_id, &record.request_id)
            .await?;
        let mode_error = self.request_mode_error(&record).await?;
        let reason = match (&lease, &task_budget) {
            (Err(RuntimeControllerError::SnapshotNotFound { .. }), _) => {
                Some("original runtime snapshot is unavailable".to_string())
            }
            (_, Ok(None)) => Some("original task budget is unavailable".to_string()),
            (_, Err(error)) => Some(format!("original task budget cannot be restored: {error}")),
            _ if !tracked => Some("original graph ownership is unavailable".to_string()),
            _ if mode_error.is_some() => mode_error,
            _ => None,
        };
        if let Some(reason) = reason {
            let error = ClawError::ContextRecoveryRequired {
                trace_id: record.trace_id.clone(),
                run_id: record.run_id.clone(),
                reason,
            };
            let owner = crate::GraphOwner {
                namespace: record.namespace.clone(),
                thread_id: record.thread_id.clone(),
                request_id: record.request_id.clone(),
                trace_id: record.trace_id.clone(),
            };
            self.services
                .session_manager()
                .restore_request_recovery(
                    &owner,
                    &record.snapshot_fingerprint,
                    record.recovery_action.as_ref(),
                    Some(&RuntimeErrorInfo::from_error(&error)),
                )
                .await?;
            return Err(error.into());
        }
        let lease = lease?;
        let task_budget = task_budget?;
        self.ensure_agent_active_unlocked(&record.agent_id).await?;
        let session = self
            .services
            .session_manager()
            .get(&record.thread_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(record.thread_id.clone()))?;
        let mut agent = lease
            .bind_agent()?
            .with_tool_profile(record.tool_profile.clone())?
            .with_restored_skill_invocations(record.skill_invocations.clone())?
            .with_tool_call(record.tool_call.clone())?;
        agent.bind_saved_input_parts(record.input_parts.clone())?;
        if let Some(budget) = &task_budget {
            agent = agent.with_task_budget(budget.clone());
        }
        agent = agent.with_request_ledger(Arc::clone(self.services.session_manager()));
        agent.replace_messages(session.messages);
        if tracked {
            agent.set_graph_owner(crate::GraphOwner {
                namespace: record.namespace.clone(),
                thread_id: record.thread_id.clone(),
                request_id: record.request_id.clone(),
                trace_id: record.trace_id.clone(),
            });
        }
        let provider_cancel = agent.provider_cancel_signal();
        let visible_tool_names = Arc::clone(&agent.visible_tool_names);
        let agent = Arc::new(Mutex::new(agent));
        let snapshot = record_to_snapshot(record.clone());
        let admission_mode = if task_budget.as_ref().is_some_and(TaskBudget::is_read_only) {
            RunAdmission::Diagnostic
        } else {
            record
                .tool_call
                .as_ref()
                .map_or(RunAdmission::Ordinary, |call| {
                    self.single_tool_admission(call)
                })
        };
        let known_recovery = (snapshot.state == RunLifecycleState::RecoveryRequired)
            .then(|| snapshot.pending_action.clone())
            .flatten();
        let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        let control = Arc::new(RunControl {
            request: CommandRequest {
                skill_invocations: record.skill_invocations.clone(),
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
            visible_tool_names,
            agent,
            session: Arc::clone(self.services.session_manager()),
            admission_mode,
            task_budget,
            projection_admission: StdMutex::new(Weak::new()),
            dedupe_expires_at: record.dedupe_expires_at.map(|time| time.to_rfc3339()),
            event_tx,
            sequence: AtomicU64::new(snapshot.sequence),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            cancel_reason: Mutex::new(None),
            cancellation_permit: StdMutex::new(None),
            cancellation_persist_waiters: StdMutex::new(Vec::new()),
            cancellation_settled: std::sync::atomic::AtomicBool::new(false),
            cancellation_durability_epoch: std::sync::atomic::AtomicU64::new(0),
            cancellation_durability_concluded: tokio::sync::Notify::new(),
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
            provider_abort: Arc::new(StdMutex::new(None)),
            inflight_persist: StdMutex::new(None),
            inflight_persist_done: StdMutex::new(None),
            token_accumulator: StdMutex::new(String::new()),
            token_batch_peak: Arc::clone(&self.token_batch_peak),
            token_marker_pending: std::sync::atomic::AtomicBool::new(false),
            token_resync: std::sync::atomic::AtomicBool::new(false),
            event_gate: StdMutex::new(()),
            lifecycle_gate: Arc::new(Mutex::new(())),
            execution_active: std::sync::atomic::AtomicBool::new(false),
            terminal_claimed: std::sync::atomic::AtomicBool::new(false),
            lifecycle_handed_off: std::sync::atomic::AtomicBool::new(false),
            known_recovery: StdMutex::new(known_recovery),
            #[cfg(test)]
            marker_test_hook: StdMutex::new(None),
            #[cfg(test)]
            test_drop_event_completion: std::sync::atomic::AtomicBool::new(false),
            inflight_actions: StdMutex::new(BTreeMap::new()),
            inflight_overflow: std::sync::atomic::AtomicBool::new(false),
        });
        {
            let mut agent = control.agent.lock().await;
            agent.provider_worker_abort = Some(Arc::clone(&control.provider_abort));
        }
        #[cfg(test)]
        self.wait_registration_hook().await;
        let (selected, inserted) = {
            let mut controls = self.controls.write().await;
            let existing = controls.get(&control.run_id).cloned();
            let selected = existing.clone().unwrap_or_else(|| Arc::clone(&control));
            if selected.admission_mode == RunAdmission::Ordinary
                && (self.optional_work_paused.load(Ordering::Acquire)
                    || self.optional_work_generation.load(Ordering::Acquire)
                        != admission_generation)
            {
                if let Some(budget) = &selected.task_budget {
                    budget.cancel();
                }
                if let Some(signal) = &selected.provider_cancel {
                    let _ = signal.send(true);
                }
            }
            if existing.is_none() {
                controls.insert(selected.run_id.clone(), Arc::clone(&selected));
            }
            (selected, existing.is_none())
        };
        if let Err(error) = self.persist_cancelled_budget(&selected, None).await {
            if inserted {
                self.remove_control(&selected).await;
            }
            return Err(error);
        }
        if inserted {
            self.spawn_event_worker(Arc::clone(&selected), event_rx);
        }
        Ok(selected)
    }

    pub async fn acknowledge(&self, run_id: &str) -> Result<(), RuntimeFacadeError> {
        let phase = *self.phase.borrow();
        if !matches!(phase, LifecyclePhase::Running | LifecyclePhase::Quiescing) {
            return Err(RuntimeFacadeError::NotAccepting(phase));
        }
        // Completion and AckRequired are separate durable events. Wait until
        // the event worker has committed the complete terminal sequence before
        // advancing the request ledger, otherwise a late AckRequired event
        // could reopen an already acknowledged run.
        let control = { self.controls.read().await.get(run_id).cloned() };
        let flushed = if let Some(control) = control {
            timeout_at(TokioInstant::now() + WORKER_STOP_TIMEOUT, async {
                self.wait_event_worker_completion(&control).await;
                self.wait_agent_worker_completion(&control).await;
            })
            .await
            .is_ok()
        } else {
            true
        };
        // Register after the flush so this call does not wait on itself, but
        // before touching the request ledger or starting retention.
        let caller_pending = self.register_retention_caller().await?;
        if !flushed {
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                "runtime event flush timed out before acknowledgement".to_string(),
            )));
        }
        if self.services.session_manager().managed_wal_enabled() {
            return self.acknowledge_managed(run_id, caller_pending).await;
        }
        let _caller_pending = caller_pending;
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
        if snapshot.pending_action.is_some() || snapshot.recovery_required {
            return Err(ClawError::Execution(
                "request still requires recovery; acknowledgment is unavailable".into(),
            )
            .into());
        }
        if let Some(control) = self.controls.read().await.get(run_id).cloned()
            && control.task_budget.as_ref().is_some_and(|budget| {
                budget.active_work() > 0 || budget.snapshot().retained_work > 0
            })
        {
            return Err(ClawError::Execution(
                "original task still has retained work; acknowledgment is unavailable".into(),
            )
            .into());
        }
        let owner = crate::GraphOwner {
            namespace: RUNTIME_NAMESPACE.into(),
            thread_id: snapshot.thread_id.clone(),
            request_id: snapshot.request_id.clone(),
            trace_id: snapshot.trace_id.clone(),
        };
        let operation = self
            .services
            .checkpoint_manager()
            .verify_owner_has_no_recovery(&owner)
            .await?;
        self.services
            .session_manager()
            .update_request_lifecycle_for_trace(
                crate::RequestLifecycleUpdate {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: &snapshot.thread_id,
                    request_id: &snapshot.request_id,
                    lifecycle_state: RunLifecycleState::Completed,
                    sequence: snapshot.sequence,
                    messages: &snapshot.messages,
                    ack_required: false,
                    recovery_action: None,
                },
                &snapshot.trace_id,
            )
            .await?;
        drop(operation);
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
        self.maintain_retention_owned(
            retention.terminal_retention_days,
            retention.max_terminal_requests,
        )
        .await?;
        self.finish_acknowledged_control(run_id).await
    }

    async fn acknowledge_managed(
        &self,
        run_id: &str,
        pending: PendingEventGuard,
    ) -> Result<(), RuntimeFacadeError> {
        let permit = Arc::new(self.diagnostic_slots.try_enter()?.start().await?);
        let services = Arc::clone(&self.services);
        let controls = Arc::clone(&self.controls);
        let phase = self.phase.clone();
        let owned_run_id = run_id.to_string();
        let task = tokio::spawn(async move {
            let _pending = pending;
            let result = std::panic::AssertUnwindSafe(async {
                // 2026-11-15 pairing round1 root cause: the 5-second periodic
                // maintenance thread holds the single-slot acknowledgment gate
                // while a probe ack arrives, and the gate returns Busy before
                // any state change. Both refused scopes are pre-mutation
                // try-lock refusals, so the whole attempt body can rerun: every
                // re-entry re-acquires the gate and re-reads the record, and a
                // rerun after an already-applied ack takes the idempotent
                // completed path. Other refusals keep the fail-fast behavior.
                const ACK_LOCK_RETRIES: u32 = 5;
                const ACK_LOCK_RETRY_BACKOFF: std::time::Duration =
                    std::time::Duration::from_millis(100);
                let mut result =
                    Self::acknowledge_attempt(&services, &controls, &permit, &owned_run_id).await;
                for _ in 0..ACK_LOCK_RETRIES {
                    let retryable = matches!(
                        &result,
                        Err(ManagedAckError::Rejected(ClawError::Busy { scope, .. }))
                            if scope.as_str() == "storage_maintenance"
                                || scope.as_str() == "database_lock"
                    );
                    if !retryable {
                        break;
                    }
                    tokio::time::sleep(ACK_LOCK_RETRY_BACKOFF).await;
                    result =
                        Self::acknowledge_attempt(&services, &controls, &permit, &owned_run_id)
                            .await;
                }
                result
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                Err(ManagedAckError::Incomplete(ClawError::Execution(
                    "acknowledgment worker panicked".to_string(),
                )))
            });
            if let Err(ManagedAckError::Incomplete(error)) = &result {
                quiesce_if_running(&phase);
                tracing::error!(%error, "acknowledgment persistence is incomplete");
            }
            result
        });
        let performed_cleanup = match task.await {
            Ok(Ok(performed_cleanup)) => performed_cleanup,
            Ok(Err(ManagedAckError::RunNotFound(run_id))) => {
                return Err(RuntimeFacadeError::RunNotFound(run_id));
            }
            Ok(Err(ManagedAckError::Rejected(error) | ManagedAckError::Incomplete(error))) => {
                return Err(error.into());
            }
            Err(error) => {
                quiesce_if_running(&self.phase);
                return Err(
                    ClawError::Execution(format!("acknowledgment worker failed: {error}")).into(),
                );
            }
        };
        if performed_cleanup {
            let retention = self.controller.current().config.runtime.clone();
            self.maintain_retention_owned(
                retention.terminal_retention_days,
                retention.max_terminal_requests,
            )
            .await?;
        }
        self.finish_acknowledged_control(run_id).await
    }

    /// One full managed acknowledgment attempt: acquire the maintenance gate,
    /// re-read the request record, apply the ack sequence, and release the
    /// tail. The bounded retry in `acknowledge_managed` calls this repeatedly
    /// so each re-entry re-acquires the gate and re-reads the record instead
    /// of replaying stale captures.
    async fn acknowledge_attempt(
        services: &Arc<RuntimeServices>,
        controls: &RwLock<HashMap<String, Arc<RunControl>>>,
        permit: &Arc<ActivePermit>,
        run_id: &str,
    ) -> Result<bool, ManagedAckError> {
        let session = services.session_manager();
        let maintenance = session
            .try_ack_maintenance()
            .await
            .map_err(ManagedAckError::Rejected)?;
        let record = session
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await
            .map_err(ManagedAckError::Rejected)?
            .ok_or_else(|| ManagedAckError::RunNotFound(run_id.to_string()))?;
        if !matches!(
            record.lifecycle_state,
            RunLifecycleState::CompletedPendingAck | RunLifecycleState::Completed
        ) {
            return Err(ManagedAckError::Rejected(ClawError::Config(format!(
                "run '{run_id}' is not awaiting acknowledgment"
            ))));
        }
        if record.run_id != run_id
            || record.trace_id.trim().is_empty()
            || record.recovery_action.is_some()
            || (record.lifecycle_state == RunLifecycleState::CompletedPendingAck
                && !record.ack_required)
            || (record.lifecycle_state == RunLifecycleState::Completed && record.ack_required)
        {
            return Err(ManagedAckError::Rejected(ClawError::Execution(
                "request is not safely awaiting acknowledgment".to_string(),
            )));
        }
        let owner = crate::GraphOwner {
            namespace: record.namespace.clone(),
            thread_id: record.thread_id.clone(),
            request_id: record.request_id.clone(),
            trace_id: record.trace_id.clone(),
        };
        let has_tail = session
            .has_request_tail(&owner.trace_id)
            .await
            .map_err(ManagedAckError::Rejected)?;
        if !has_tail && record.lifecycle_state == RunLifecycleState::CompletedPendingAck {
            return Err(ManagedAckError::Rejected(ClawError::Execution(
                "original request WAL tail is unavailable".to_string(),
            )));
        }
        let operation = services
            .checkpoint_manager()
            .verify_owner_has_no_recovery(&owner)
            .await
            .map_err(ManagedAckError::Rejected)?;
        if let Some(control) = controls.read().await.get(run_id).cloned()
            && control.task_budget.as_ref().is_some_and(|budget| {
                budget.active_work() > 0 || budget.snapshot().retained_work > 0
            })
        {
            return Err(ManagedAckError::Rejected(ClawError::Execution(
                "original task still has retained work; acknowledgment is unavailable".into(),
            )));
        }
        if has_tail {
            session
                .acknowledge_request_with_control(
                    crate::RequestLifecycleUpdate {
                        namespace: &owner.namespace,
                        thread_id: &owner.thread_id,
                        request_id: &owner.request_id,
                        lifecycle_state: RunLifecycleState::Completed,
                        sequence: record.last_sequence,
                        messages: &record.messages,
                        ack_required: false,
                        recovery_action: None,
                    },
                    &owner.trace_id,
                    permit,
                )
                .await?;
            // The durable completed fence now rejects any new graph write by this owner.
            drop(operation);
            services
                .checkpoint_manager()
                .acknowledge_completed(&owner.trace_id)
                .await
                .map_err(|error| match error {
                    ClawError::Busy { .. } | ClawError::ResourceLimit(_) => {
                        ManagedAckError::Rejected(error)
                    }
                    error => ManagedAckError::Incomplete(error),
                })?;
            session
                .delete_runtime_event_details_with_control(
                    &owner.namespace,
                    &owner.thread_id,
                    &owner.request_id,
                    &owner.trace_id,
                    permit,
                )
                .await?;
        } else {
            drop(operation);
        }
        let operation = services
            .checkpoint_manager()
            .verify_owner_has_no_recovery(&owner)
            .await
            .map_err(ManagedAckError::Rejected)?;
        session
            .release_acknowledged_tail_with_control(&owner, permit)
            .await?;
        drop(operation);
        services
            .checkpoint_wals_guarded(Arc::clone(&maintenance))
            .await
            .map_err(ManagedAckError::Incomplete)?;
        drop(maintenance);
        let control = { controls.read().await.get(run_id).cloned() };
        if let Some(control) = control {
            let mut snapshot = control.snapshot.lock().await;
            snapshot.state = RunLifecycleState::Completed;
            snapshot.ack_required = false;
        }
        Ok(has_tail)
    }

    async fn finish_acknowledged_control(&self, run_id: &str) -> Result<(), RuntimeFacadeError> {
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

    /// Read the latest durable run in a thread without admitting or executing work.
    pub async fn get_latest_run_snapshot(
        &self,
        thread_id: &str,
    ) -> Result<Option<RunSnapshot>, RuntimeFacadeError> {
        Ok(self
            .services
            .session_manager()
            .get_latest_request(RUNTIME_NAMESPACE, thread_id)
            .await?
            .map(record_to_snapshot))
    }

    /// Read original failed chat input for explicit editing into a new request.
    /// This never changes the source run, renews its budget or re-executes its work.
    pub async fn get_failed_run_input(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Result<RunInput, RuntimeFacadeError> {
        let record = self
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::RunNotFound(run_id.to_string()))?;
        if record.thread_id != thread_id {
            return Err(ClawError::PermissionDenied(
                "failed input belongs to another thread".into(),
            )
            .into());
        }
        if record.state != crate::RequestState::Failed
            || record.lifecycle_state != RunLifecycleState::Failed
            || !record.error.as_ref().is_some_and(|error| {
                matches!(error.code.as_str(), "context" | "resource_limit")
                    && !error.recovery_required
            })
            || record.recovery_action.is_some()
            || record.skill_invocations.is_some()
            || record.tool_call.is_some()
        {
            return Err(ClawError::Config(
                "original failed chat input is unavailable for editing".into(),
            )
            .into());
        }
        validate_durable_replay_identity(&record)?;
        let owner = crate::GraphOwner {
            namespace: record.namespace,
            thread_id: record.thread_id.clone(),
            request_id: record.request_id.clone(),
            trace_id: record.trace_id,
        };
        let mut input = RunInput {
            thread_id: record.thread_id,
            request_id: record.request_id,
            run_id: record.run_id,
            user_message: record.user_message,
            input_parts: record.input_parts,
        };
        if input.input_parts.len() > claw_api::MAX_MULTIMODAL_PARTS {
            return Err(ClawError::ResourceLimit("stored input has too many parts".into()).into());
        }
        let limit = self
            .current_snapshot()
            .config
            .runtime
            .resources
            .max_item_bytes;
        fn json_size<T: serde::Serialize>(value: &T, limit: usize) -> Result<usize, ClawError> {
            claw_api::budget::serialized_json_size(value, limit)
                .map_err(|error| ClawError::ResourceLimit(error.to_string()))
        }
        let mut encoded_bytes = json_size(&input, limit)?;
        // Bound the complete reply before reading any image or allocating Base64.
        for part in &input.input_parts {
            if let claw_api::ContentPart::ImageRef {
                reference, detail, ..
            } = part
            {
                let encoded_image = reference
                    .length
                    .checked_add(2)
                    .map(|length| length / 3)
                    .and_then(|length| length.checked_mul(4))
                    .and_then(|length| usize::try_from(length).ok())
                    .ok_or_else(|| {
                        ClawError::ResourceLimit("stored input encoded length overflow".into())
                    })?;
                let empty = claw_api::ContentPart::ImageBase64 {
                    media_type: reference.mime_type.clone(),
                    data: String::new(),
                    detail: *detail,
                };
                let overhead = json_size(&empty, limit)?;
                encoded_bytes = encoded_bytes
                    .checked_sub(json_size(part, limit)?)
                    .and_then(|bytes| bytes.checked_add(encoded_image))
                    .and_then(|bytes| bytes.checked_add(overhead))
                    .filter(|bytes| *bytes <= limit)
                    .ok_or_else(|| {
                        ClawError::ResourceLimit(
                            "original input does not fit the complete encoded reply".into(),
                        )
                    })?;
            }
        }
        for (index, part) in input.input_parts.iter_mut().enumerate() {
            if let claw_api::ContentPart::ImageRef {
                reference, detail, ..
            } = part
            {
                let data = self
                    .services
                    .media_store()
                    .read_user_input(reference, &owner, index)
                    .await?;
                *part = claw_api::ContentPart::ImageBase64 {
                    media_type: reference.mime_type.clone(),
                    data: claw_api::media::encode_image_base64(&data),
                    detail: *detail,
                };
            }
        }
        json_size(&input, limit)?;
        Ok(input)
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

    /// Sample an active run's original graph-write progress without waiting or reading storage.
    ///
    /// `None` means a required observation lock is busy or no live control is available;
    /// it does not establish whether an unknown or inactive run exists in storage.
    /// `Some` contains an owner-filtered bounded sample, which may have no current writes.
    /// A finished write scope does not establish a successful commit.
    ///
    /// # Errors
    /// Returns an error when the original graph-write observation is poisoned.
    pub fn try_run_graph_writes(
        &self,
        run_id: &str,
    ) -> Result<Option<crate::GraphWriteDiagnosticPage>, RuntimeFacadeError> {
        let owner = {
            let Ok(controls) = self.controls.try_read() else {
                return Ok(None);
            };
            let Some(control) = controls.get(run_id) else {
                return Ok(None);
            };
            crate::GraphOwner {
                namespace: RUNTIME_NAMESPACE.into(),
                thread_id: control.request.thread_id.clone(),
                request_id: control.request.request_id.clone(),
                trace_id: control.trace_id.clone(),
            }
        };
        Ok(self
            .services
            .graph_runner()
            .try_graph_write_diagnostics_for_owner(&owner)?)
    }

    /// Read bounded original run/child identities and accounting without executing anything.
    pub async fn run_diagnostics(
        &self,
        run_id: &str,
        cursor: Option<&str>,
    ) -> Result<crate::RunDiagnostics, RuntimeFacadeError> {
        let record = self
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await?
            .ok_or_else(|| RuntimeFacadeError::RunNotFound(run_id.into()))?;
        let owner = crate::GraphOwner {
            namespace: record.namespace.clone(),
            thread_id: record.thread_id.clone(),
            request_id: record.request_id.clone(),
            trace_id: record.trace_id.clone(),
        };
        let graph_writes = self
            .services
            .graph_runner()
            .graph_write_diagnostics_for_owner(&owner)
            .await?;
        let storage_tail = self
            .services
            .storage_limiter()
            .request_tail_status(&record.trace_id)
            .await?;
        let control = self.controls.read().await.get(run_id).cloned();
        let budget = control
            .as_ref()
            .and_then(|control| control.task_budget.as_ref())
            .map(TaskBudget::snapshot);
        let agent_context_budget = control
            .as_ref()
            .and_then(|control| control.task_budget.as_ref())
            .map(TaskBudget::agent_context_budget)
            .transpose()
            .map_err(|error| ClawError::Execution(error.to_string()))?
            .flatten()
            .or_else(|| {
                record
                    .budget
                    .as_ref()
                    .and_then(|budget| budget.agent_context_budget)
            });
        let cancelled = control
            .as_ref()
            .is_some_and(|control| control.cancelled.load(Ordering::Acquire))
            || record
                .budget
                .as_ref()
                .is_some_and(|budget| budget.cancelled);
        let worker_settled = control.as_ref().map(|control| {
            control.worker_done_flag.load(Ordering::Acquire)
                && control.agent_done_flag.load(Ordering::Acquire)
                && !control.execution_active.load(Ordering::Acquire)
        });
        let page = self.services.diagnostic_graph_page(&owner, cursor).await?;
        let mut actions = Vec::new();
        for checkpoint in page.checkpoints {
            let action = self
                .services
                .graph_runner()
                .load_owned_action(&checkpoint.run_id, &checkpoint.state.action.id, &owner)
                .await?;
            let media = action
                .as_ref()
                .and_then(|action| action.output.as_ref())
                .into_iter()
                .flat_map(|output| output.content.iter())
                .filter_map(|content| match content {
                    claw_api::ToolContent::Media { reference } => Some(reference.clone()),
                    _ => None,
                })
                .collect();
            actions.push(crate::RunActionDiagnostic {
                run_id: checkpoint.run_id,
                parent_run_id: record.run_id.clone(),
                action_id: checkpoint.state.action.id,
                tool_name: checkpoint.state.action.name,
                status: checkpoint.status,
                node: checkpoint.current_node,
                sequence: checkpoint.sequence,
                action_phase: action.as_ref().map(|action| action.phase),
                plan_fingerprint: checkpoint
                    .state
                    .skill_plan
                    .as_ref()
                    .map(|plan| plan.fingerprint.clone()),
                completion_evidence: action
                    .as_ref()
                    .and_then(|action| action.recovery.as_ref())
                    .map(|recovery| recovery.capabilities.completion),
                physical_resource: action
                    .as_ref()
                    .and_then(|action| action.recovery.as_ref())
                    .and_then(|recovery| recovery.physical_resource.clone()),
                media,
                updated_at: checkpoint.updated_at,
            });
        }
        let result = crate::RunDiagnostics {
            run_id: record.run_id,
            snapshot_fingerprint: record.snapshot_fingerprint,
            budget,
            persisted_budget: record.budget,
            agent_context_budget,
            storage_tail,
            graph_writes,
            cancelled,
            worker_settled,
            actions,
            next_graph_cursor: page.next_run_id,
        };
        claw_api::budget::serialized_json_size(&result, 256 * 1024)?;
        Ok(result)
    }

    /// Read an owned event page before a host starts any network write.
    pub async fn runtime_events_page(
        &self,
        run_id: &str,
        after_sequence: u64,
        max_rows: usize,
        max_bytes: usize,
    ) -> Result<crate::session::RuntimeEventPage, RuntimeFacadeError> {
        let snapshot = self.get_run_snapshot(run_id).await?;
        let limits = &self.controller.current().config.runtime.resources;
        if max_rows == 0 || max_bytes == 0 {
            return Err(ClawError::Config("event page limits must be positive".to_string()).into());
        }
        Ok(self
            .services
            .session_manager()
            .runtime_events_page(
                RUNTIME_NAMESPACE,
                &snapshot.thread_id,
                &snapshot.request_id,
                after_sequence,
                (
                    max_rows.min(limits.event_page_rows),
                    max_bytes.min(limits.event_page_bytes),
                ),
            )
            .await?)
    }

    /// Retain an active run's outgoing buffers until their actual sender drops them.
    pub async fn reserve_run_bytes(
        &self,
        run_id: &str,
        bytes: usize,
    ) -> Result<Option<claw_api::ByteReservation>, RuntimeFacadeError> {
        let control = self.controls.read().await.get(run_id).cloned();
        control
            .and_then(|control| control.task_budget.clone())
            .map(|budget| {
                budget.reserve_bytes(bytes).map_err(|error| {
                    RuntimeFacadeError::Claw(ClawError::Execution(error.to_string()))
                })
            })
            .transpose()
    }

    /// Revoke new ordinary work for active runs when the shared service group degrades.
    /// Completed results and the independent control/query path remain available.
    pub async fn suspend_optional_work(&self, reason: &str) -> Result<(), RuntimeFacadeError> {
        let controls: Vec<_> = {
            let controls = self.controls.write().await;
            self.optional_work_paused.store(true, Ordering::Release);
            self.optional_work_generation.fetch_add(1, Ordering::AcqRel);
            let ordinary: Vec<_> = controls
                .values()
                .filter(|control| control.admission_mode == RunAdmission::Ordinary)
                .cloned()
                .collect();
            for control in &ordinary {
                if let Some(budget) = &control.task_budget {
                    budget.cancel();
                }
                if let Some(signal) = &control.provider_cancel {
                    let _ = signal.send(true);
                }
            }
            ordinary
        };
        let mut first_error = None;
        for control in controls {
            if let Some(budget) = &control.task_budget {
                let checkpoint = match budget.checkpoint() {
                    Ok(checkpoint) => checkpoint,
                    Err(error) => {
                        first_error.get_or_insert_with(|| ClawError::Execution(error.to_string()));
                        continue;
                    }
                };
                if let Err(error) = self
                    .services
                    .session_manager()
                    .update_request_budget(
                        RUNTIME_NAMESPACE,
                        &control.request.thread_id,
                        &control.request.request_id,
                        &checkpoint,
                    )
                    .await
                {
                    first_error.get_or_insert(error);
                }
                tracing::warn!(run_id = %control.run_id, %reason, "普通工作已停止接收新步骤；在途操作继续占额");
            }
        }
        first_error.map_or(Ok(()), |error| Err(error.into()))
    }

    /// Allow new ordinary tasks after the host has verified stable resources.
    /// Previously cancelled tasks keep their original cancelled budgets.
    pub async fn resume_optional_work(&self) -> Result<(), RuntimeFacadeError> {
        if self.services.reconciliation_required() {
            return Err(ClawError::Execution("存储恢复尚待核对，只读存储诊断仍可用".into()).into());
        }
        let _controls = self.controls.write().await;
        self.optional_work_paused.store(false, Ordering::Release);
        Ok(())
    }

    fn check_optional_admission(
        &self,
        admission_mode: RunAdmission,
    ) -> Result<(), RuntimeFacadeError> {
        if self.services.reconciliation_required() {
            return Err(ClawError::Execution(
                "存储恢复尚待核对，暂停新对话；请读取存储诊断".into(),
            )
            .into());
        }
        if admission_mode == RunAdmission::Ordinary
            && self.optional_work_paused.load(Ordering::Acquire)
        {
            return Err(
                ClawError::Execution("资源条件未恢复，暂停新任务；只读诊断仍可用".into()).into(),
            );
        }
        Ok(())
    }

    async fn persist_cancelled_budget(
        &self,
        control: &RunControl,
        permit: Option<Arc<ActivePermit>>,
    ) -> Result<(), RuntimeFacadeError> {
        if let Some(budget) = &control.task_budget
            && budget.is_cancelled()
        {
            let checkpoint = budget
                .checkpoint()
                .map_err(|error| ClawError::Execution(error.to_string()))?;
            let session = self.services.session_manager();
            // Under managed WAL the legacy in-place budget write is rejected,
            // so the cancelled checkpoint must go through the control-accounted
            // managed writer (the same admission the cancel compensation uses).
            let control_permit = match permit {
                Some(permit) => Some(permit),
                None if session.managed_wal_enabled() => {
                    Some(Arc::new(self.diagnostic_slots.try_enter()?.start().await?))
                }
                None => None,
            };
            if let Some(permit) = control_permit {
                let owner = crate::GraphOwner {
                    namespace: RUNTIME_NAMESPACE.to_string(),
                    thread_id: control.request.thread_id.clone(),
                    request_id: control.request.request_id.clone(),
                    trace_id: control.trace_id.clone(),
                };
                session
                    .update_request_budget_for_control(&owner, &checkpoint, permit)
                    .await?;
            } else {
                session
                    .update_request_budget(
                        RUNTIME_NAMESPACE,
                        &control.request.thread_id,
                        &control.request.request_id,
                        &checkpoint,
                    )
                    .await?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    async fn wait_registration_hook(&self) {
        let hook = self.registration_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook.reached.notify_one();
            hook.release.notified().await;
        }
    }

    async fn register_control(
        &self,
        control: Arc<RunControl>,
        admission_generation: u64,
        permit: Arc<ActivePermit>,
    ) -> Result<(), RuntimeFacadeError> {
        #[cfg(test)]
        self.wait_registration_hook().await;
        {
            let mut controls = self.controls.write().await;
            if control.admission_mode == RunAdmission::Ordinary
                && (self.optional_work_paused.load(Ordering::Acquire)
                    || self.optional_work_generation.load(Ordering::Acquire)
                        != admission_generation)
            {
                if let Some(budget) = &control.task_budget {
                    budget.cancel();
                }
                if let Some(signal) = &control.provider_cancel {
                    let _ = signal.send(true);
                }
            }
            controls.insert(control.run_id.clone(), Arc::clone(&control));
        }
        self.persist_cancelled_budget(&control, Some(permit)).await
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
            let queued = control.send_event(PendingEvent {
                state,
                kind: RuntimeEventKind::EccUpdated {
                    cycle: Box::new(cycle.clone()),
                },
                ecc: Some(cycle.clone()),
                action_id: None,
            });
            if !queued && control.session.managed_wal_enabled() {
                return Err(ClawError::Execution(format!(
                    "ECC review was recorded, but its event could not be queued: {}",
                    control.failure_reason()
                ))
                .into());
            }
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
            let queued = control.send_event(PendingEvent {
                state,
                kind: RuntimeEventKind::EccUpdated {
                    cycle: Box::new(cycle.clone()),
                },
                ecc: Some(cycle.clone()),
                action_id: None,
            });
            if !queued && control.session.managed_wal_enabled() {
                return Err(ClawError::Execution(format!(
                    "ECC adjudication was recorded, but its event could not be queued: {}",
                    control.failure_reason()
                ))
                .into());
            }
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
            phase: *self.phase.borrow(),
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
        let graceful_deadline = TokioInstant::now() + graceful_timeout;
        if *self.phase.borrow() == LifecyclePhase::Closed {
            return Ok(());
        }
        // Wake queued readers before taking the admission writer.
        self.phase.send_replace(LifecyclePhase::Quiescing);
        let _run_admission = timeout_at(graceful_deadline, self.run_admission_gate.write())
            .await
            .map_err(|_| {
                ClawError::Execution("request admission is still draining during shutdown".into())
            })?;
        // All cooperative cancellation and worker draining shares one wall-clock
        // budget. A large number of controls must not multiply the shutdown delay.
        let _ = self.maintenance_stop.send(true);
        let maintenance_worker = self
            .maintenance_worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(worker) = maintenance_worker {
            // A timed-out join detaches the real task, which keeps its storage locks.
            match timeout_at(graceful_deadline, worker).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    return Err(ClawError::Execution(format!(
                        "maintenance worker failed: {error}"
                    ))
                    .into());
                }
                Err(_) => {
                    return Err(ClawError::Execution(
                        "maintenance is still stopping; its work remains reserved".into(),
                    )
                    .into());
                }
            }
        }
        let active = self.try_list_run_snapshots().await?;
        #[cfg(test)]
        {
            let hook = self.shutdown_snapshot_hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook.reached.notify_one();
                hook.release.notified().await;
            }
        }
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
                            self.phase.send_replace(LifecyclePhase::Quiescing);
                            return Err(RuntimeFacadeError::Claw(match error {
                                crate::session::ManagedEventError::NotCommitted(error)
                                | crate::session::ManagedEventError::Incomplete(error) => error,
                            }));
                        }
                    }
                    self.remove_control(&control).await;
                }
            } else {
                match tokio::time::timeout_at(
                    graceful_deadline,
                    self.cancel_run(&run.run_id, "runtime shutdown drain", true),
                )
                .await
                {
                    Ok(Ok(CancelDisposition::Accepted)) => {}
                    Ok(Ok(CancelDisposition::AlreadyTerminal)) => {
                        #[cfg(test)]
                        {
                            let hook = self.shutdown_snapshot_hook.lock().unwrap().clone();
                            if let Some(hook) = hook {
                                hook.terminal_waiting.notify_one();
                                if hook.pause_terminal {
                                    hook.release.notified().await;
                                }
                            }
                        }
                        let control = self.controls.read().await.get(&run.run_id).cloned();
                        if let Some(control) = &control
                            && !self
                                .wait_agent_worker_until(control, graceful_deadline)
                                .await
                        {
                            return Err(ClawError::Execution(format!(
                                "terminal agent work is still pending for run '{}'",
                                run.run_id
                            ))
                            .into());
                        }
                        loop {
                            if TokioInstant::now() >= graceful_deadline
                                || !self.flush_pending_events_until(graceful_deadline).await
                                || TokioInstant::now() >= graceful_deadline
                            {
                                return Err(ClawError::Execution(format!(
                                    "terminal event is still pending for run '{}'",
                                    run.run_id
                                ))
                                .into());
                            }
                            let stopped = if let Some(control) = &control {
                                let _gate = control
                                    .event_gate
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if self.pending_events.load(Ordering::Acquire) == 0 {
                                    control.worker_stop.store(true, Ordering::Release);
                                    true
                                } else {
                                    false
                                }
                            } else {
                                true
                            };
                            if stopped {
                                break;
                            }
                        }
                        if let Some(control) = &control {
                            control.worker_stop_notify.notify_one();
                            control.worker_stop_notify.notify_waiters();
                            timeout_at(
                                graceful_deadline,
                                self.wait_event_worker_completion(control),
                            )
                            .await
                            .map_err(|_| {
                                ClawError::Execution(format!(
                                    "terminal event worker is still stopping for run '{}'",
                                    run.run_id
                                ))
                            })?;
                            if let Some(action) = control.known_recovery() {
                                return Err(control.recovery_error(&action).into());
                            }
                            if control.event_compensation_failed.load(Ordering::Acquire)
                                || control.agent_compensation_failed.load(Ordering::Acquire)
                            {
                                return Err(ClawError::Execution(format!(
                                    "terminal event compensation failed for run '{}'",
                                    run.run_id
                                ))
                                .into());
                            }
                            if control
                                .task_budget
                                .as_ref()
                                .is_some_and(|budget| budget.active_work() != 0)
                            {
                                return Err(ClawError::Execution(format!(
                                    "terminal work is still running for run '{}'",
                                    run.run_id
                                ))
                                .into());
                            }
                        }
                        let record = timeout_at(
                            graceful_deadline,
                            self.services
                                .session_manager()
                                .get_request_by_run(RUNTIME_NAMESPACE, &run.run_id),
                        )
                        .await
                        .map_err(|_| {
                            ClawError::Execution(format!(
                                "terminal state lookup timed out for run '{}'",
                                run.run_id
                            ))
                        })??
                        .ok_or_else(|| {
                            ClawError::Execution(format!(
                                "terminal state is missing for run '{}'",
                                run.run_id
                            ))
                        })?;
                        if record.lifecycle_state == RunLifecycleState::RecoveryRequired {
                            let action = record.recovery_action.ok_or_else(|| {
                                ClawError::Execution(
                                    "run requires recovery but its action identity is unavailable"
                                        .to_string(),
                                )
                            })?;
                            return Err(ClawError::RecoveryRequired {
                                trace_id: record.trace_id,
                                run_id: action.run_id,
                                action_id: action.action_id,
                                tool_name: action.tool_name,
                            }
                            .into());
                        }
                        if !is_terminal(record.lifecycle_state) {
                            return Err(ClawError::Execution(format!(
                                "terminal event was not durably committed for run '{}'",
                                run.run_id
                            ))
                            .into());
                        }
                        if let Some(control) = &control
                            && let Some(action) = control.known_recovery()
                        {
                            return Err(control.recovery_error(&action).into());
                        }
                    }
                    Ok(Err(error)) => {
                        self.phase.send_replace(LifecyclePhase::Quiescing);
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
            self.phase.send_replace(LifecyclePhase::Draining);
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
                self.phase.send_replace(LifecyclePhase::Quiescing);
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
                self.phase.send_replace(LifecyclePhase::Quiescing);
                return Err(error);
            }
        }
        let remaining_grace = graceful_deadline
            .checked_duration_since(TokioInstant::now())
            .unwrap_or(Duration::ZERO);
        if !self.controller.drain(remaining_grace).await {
            self.phase.send_replace(LifecyclePhase::Quiescing);
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime shutdown lease drain timed out with {} active leases",
                self.controller.active_lease_count()
            ))));
        }
        if !self.flush_pending_events_until(graceful_deadline).await {
            self.phase.send_replace(LifecyclePhase::Quiescing);
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                "runtime event flush timed out before shutdown".to_string(),
            )));
        }
        // Cancellation keeps the provider future in its detached worker until
        // it really exits, and that worker releases the run's admission slot
        // only after its dependency-completion write lands. Let that in-flight
        // work converge inside the same shutdown deadline; the accounting
        // check below stays the fail-closed backstop.
        let _drained_slots = timeout_at(graceful_deadline, async {
            while self.run_slots.snapshot().active != 0 || self.stop_slots.snapshot().active != 0 {
                tokio::join!(
                    self.run_slots.wait_until_idle(),
                    self.stop_slots.wait_until_idle()
                );
            }
        })
        .await;
        if self.controller.active_lease_count() != 0
            || self.run_slots.snapshot().available_active != self.run_capacity
            || self.diagnostic_slots.snapshot().active != 0
            || self.stop_slots.snapshot().active != 0
            || self.pending_events.load(Ordering::Acquire) != 0
        {
            self.phase.send_replace(LifecyclePhase::Quiescing);
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime shutdown left active leases={}, permits={}/{}, events={}, controls={}",
                self.controller.active_lease_count(),
                self.run_slots.snapshot().available_active,
                self.run_capacity,
                self.pending_events.load(Ordering::Acquire),
                self.controls.read().await.len()
            ))));
        }
        self.phase.send_replace(LifecyclePhase::Flushing);
        let snapshot_fingerprint = self.controller.current().fingerprint.clone();
        if let Err(error) = self
            .services
            .shutdown_with_snapshot(&snapshot_fingerprint)
            .await
        {
            self.phase.send_replace(LifecyclePhase::Quiescing);
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(
                error.to_string(),
            )));
        }
        self.phase.send_replace(LifecyclePhase::Closed);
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
            let _lifecycle_gate = if control.session.managed_wal_enabled() {
                let guard = if TokioInstant::now() >= graceful_deadline {
                    // The deadline expired, but the post-abort holders of this
                    // gate (the event supervisor finishing its compensation, a
                    // timed-out cancellation task's fallback write, or an
                    // in-flight persistence task seconds from completion) all
                    // release it within their own short, bounded writes. Wait
                    // on the real lock with a 1s bound: long enough for those
                    // holders, short enough that a genuinely stuck holder (a
                    // committed write paused awaiting its WAL receipt) still
                    // fails fast before this call's own deadline contract is
                    // extended.
                    timeout_at(
                        TokioInstant::now() + Duration::from_secs(1),
                        control.lifecycle_gate.lock(),
                    )
                    .await
                    .ok()
                } else {
                    timeout_at(graceful_deadline, control.lifecycle_gate.lock())
                        .await
                        .ok()
                };
                guard.ok_or_else(|| {
                    control
                        .event_compensation_failed
                        .store(true, Ordering::Release);
                    RuntimeFacadeError::Claw(ClawError::Execution(format!(
                        "runtime event persistence is still active for run {}",
                        control.run_id
                    )))
                })?
            } else {
                control.lifecycle_gate.lock().await
            };
            if control.session.managed_wal_enabled()
                && control.event_compensation_failed.load(Ordering::Acquire)
            {
                return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                    "runtime event persistence remains incomplete for run {}",
                    control.run_id
                ))));
            }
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
            // Takeover compensation: while this pass waited for the gate, the
            // event supervisor or a timed-out cancellation task may have made
            // the conservative state durable already. Re-read the durable row
            // and only write when the projection is missing; a duplicate write
            // would race the same cursor and a stale one could reopen a
            // settled terminal state.
            let durable = self
                .services
                .session_manager()
                .get_request(
                    RUNTIME_NAMESPACE,
                    &control.request.thread_id,
                    &control.request.request_id,
                )
                .await?;
            let already_durable = durable.as_ref().is_some_and(|record| {
                record.lifecycle_state == state
                    && (state != RunLifecycleState::CompletedPendingAck
                        || record.ack_required == ack_required)
            });
            if !already_durable {
                let sequence = durable
                    .as_ref()
                    .map(|record| record.last_sequence.saturating_add(1))
                    .unwrap_or(snapshot.sequence);
                if let Err(error) = self
                    .compensate_lifecycle(
                        control.as_ref(),
                        crate::RequestLifecycleUpdate {
                            namespace: RUNTIME_NAMESPACE,
                            thread_id: &control.request.thread_id,
                            request_id: &control.request.request_id,
                            lifecycle_state: state,
                            sequence,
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
                    return Err(RuntimeFacadeError::Claw(match error {
                        crate::session::ManagedEventError::NotCommitted(error)
                        | crate::session::ManagedEventError::Incomplete(error) => error,
                    }));
                }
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

        // No worker is aborted before the durable compensation succeeds. The
        // takeover owns the run's teardown, so re-arm the two cooperative
        // cancellation signals first: the cooperative phase could have lost
        // them to its deadline before they reached this agent. Both are
        // idempotent, carry no durable write, and let an agent parked on its
        // provider call wake and finish through its own cancellation path
        // instead of burning the bounded wait below.
        if let Some(budget) = &control.task_budget {
            budget.cancel();
        }
        if let Some(signal) = &control.provider_cancel {
            signal.send_replace(true);
        }
        // Aborting the agent detaches whatever bounded managed write it is
        // still awaiting, and that detached write keeps holding the run's
        // budget work - and with it the admission permit - until it lands.
        // With the signals re-armed, give the agent a bounded window to
        // finish on its own first; only an agent that is still stuck past
        // this window (for example parked in a tool that ignores
        // cancellation) is aborted, and shutdown's accounting check below
        // stays the fail-closed backstop for the work such an abort detaches.
        if !self
            .wait_agent_worker_until(control, TokioInstant::now() + Duration::from_secs(1))
            .await
        {
            self.abort_agent_worker(control);
        }
        // The takeover path owns the run's durable terminal state now. A
        // provider worker still parked on a call whose caller was cancelled
        // pins the run's admission slot forever (its work reservation holds
        // the slot permit), so abort it here. An in-flight real call loses
        // its result at this Uncertain boundary: its dependency row stays
        // prepared for operator recovery and is never retried automatically.
        if let Ok(provider_abort) = control.provider_abort.lock()
            && let Some(worker) = provider_abort
                .as_ref()
                .and_then(|teardown| teardown.worker.as_ref())
        {
            worker.0.abort();
        }
        self.wait_event_worker_completion(control).await;
        self.wait_agent_worker_completion(control).await;
        // The agent task registers a provider worker synchronously after its
        // spawn, so that registration can still land after the first abort
        // pass read the slot, and its cancellation unwind registers the
        // dependency's uncertain-marker write the same way. The agent worker
        // is dead now, which means the last possible registrations have
        // landed: take the final teardown, abort the worker again, and await
        // both the worker's death and the marker write so every work
        // reservation that pins the run's admission slot is released before
        // shutdown's accounting check.
        let teardown = control
            .provider_abort
            .lock()
            .ok()
            .and_then(|mut current| current.take());
        if let Some(teardown) = teardown {
            if let Some((abort, death)) = teardown.worker {
                abort.abort();
                // The worker never sends; the receiver resolves through
                // closure when the worker future is dropped, whether it
                // completed, was aborted, or panicked.
                let _ = death.await;
            }
            if let Some(marker) = teardown.marker {
                let _ = marker.await;
            }
        }
        // The event worker can be aborted while it is awaiting its managed
        // persistence task, which then finishes its bounded write detached
        // while holding this control (and with it the run's lease). Await the
        // task's death signal so the control cannot outlive the takeover.
        let persist_death = control
            .inflight_persist_done
            .lock()
            .ok()
            .and_then(|mut current| current.take());
        if let Some(persist_death) = persist_death {
            // The task never sends; the receiver resolves through closure when
            // the task future is dropped, whether it was aborted or committed.
            let _ = persist_death.await;
        }

        // If the event worker had to be aborted and its own durable
        // compensation failed, keep the control available for a later retry
        // and surface an explicit shutdown error even though this attempt's
        // conservative update succeeded.
        if event_timed_out && control.event_compensation_failed.load(Ordering::Acquire) {
            self.phase.send_replace(LifecyclePhase::Quiescing);
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime event compensation failed for run {}",
                control.run_id
            ))));
        }

        if control
            .task_budget
            .as_ref()
            .is_some_and(|budget| budget.active_work() != 0)
        {
            return Err(RuntimeFacadeError::Claw(ClawError::Execution(format!(
                "runtime work is still active for run {}",
                control.run_id
            ))));
        }
        self.remove_control(control).await;
        Ok(())
    }

    #[cfg(test)]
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
        // An in-flight managed persistence task is only cancellable before it
        // enters SQL: once it holds the lifecycle gate it clears this slot
        // (see `persist_runtime_event`), so this abort can never land
        // between the storage reservation and the WAL receipt.
        if let Ok(inflight) = control.inflight_persist.lock()
            && let Some(handle) = inflight.as_ref()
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
        update: crate::RequestLifecycleUpdate<'_>,
    ) -> Result<(), crate::session::ManagedEventError> {
        self.compensate_lifecycle_with_permit(control, update, None)
            .await
    }

    /// Same as [`Self::compensate_lifecycle`], but reuses a caller-held
    /// control permit instead of forging one. The cancellation worker holds
    /// the single diagnostic slot for its whole task, so its synchronous
    /// fallback compensations must reuse that permit to avoid contending with
    /// themselves on the one-slot admission budget.
    async fn compensate_lifecycle_with_permit(
        &self,
        control: &RunControl,
        mut update: crate::RequestLifecycleUpdate<'_>,
        held_permit: Option<Arc<ActivePermit>>,
    ) -> Result<(), crate::session::ManagedEventError> {
        let session = self.services.session_manager();
        // Under managed WAL the lifecycle projection must be written through
        // the request-accounted managed writer with a control permit (the same
        // admission the managed acknowledgment uses); the legacy in-place
        // update is rejected by design once the shared pool runs managed.
        let control_permit = if session.managed_wal_enabled() {
            match held_permit {
                Some(permit) => Some(permit),
                None => {
                    // A permit that cannot be forged means the compensation
                    // never reached SQL: classify it as a clean not-committed
                    // outcome.
                    let waiting = self
                        .diagnostic_slots
                        .try_enter()
                        .map_err(crate::session::ManagedEventError::NotCommitted)?;
                    let permit = waiting
                        .start()
                        .await
                        .map_err(crate::session::ManagedEventError::NotCommitted)?;
                    Some(Arc::new(permit))
                }
            }
        } else {
            None
        };
        let mut last_error = None;
        for _ in 0..LIFECYCLE_CAS_RETRIES {
            let expected = update.sequence;
            let result = if let Some(permit) = &control_permit {
                session
                    .update_request_lifecycle_with_control(update, &control.trace_id, permit)
                    .await
            } else {
                session
                    .update_request_lifecycle_for_trace(update, &control.trace_id)
                    .await
                    .map_err(crate::session::ManagedEventError::NotCommitted)
            };
            match result {
                Ok(_) => return Ok(()),
                Err(crate::session::ManagedEventError::Incomplete(error)) => {
                    // The write outcome is uncertain; a retry could race the
                    // pending settlement. Keep the classification so the
                    // caller can latch accordingly.
                    return Err(crate::session::ManagedEventError::Incomplete(error));
                }
                Err(error) => {
                    // Only a stale cursor is retryable. Reuse the durable
                    // sequence when it has already advanced; anything else is a
                    // genuine failure that must stay visible.
                    let observed = self
                        .services
                        .session_manager()
                        .get_request(update.namespace, update.thread_id, update.request_id)
                        .await
                        .map_err(crate::session::ManagedEventError::Incomplete)?;
                    match observed {
                        Some(record)
                            if record.trace_id == control.trace_id
                                && record.last_sequence > expected =>
                        {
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
            crate::session::ManagedEventError::NotCommitted(ClawError::Execution(format!(
                "lifecycle compensation retry budget exhausted for run {}",
                control.run_id
            )))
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
        if !self.wait_agent_worker_until(control, deadline).await {
            return false;
        }
        match &control.task_budget {
            Some(budget) => timeout_at(deadline, budget.wait_for_work_settlement())
                .await
                .is_ok_and(|result| result.is_ok()),
            None => true,
        }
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
        let profile = self.agent_tool_profile(agent_id).await?;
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
                    _ = control.failure_notify.notified() => {
                        control.take_failure_marker().map(|(pending, work)| {
                            EventWorkItem::QueueFailure(control.failure_reason(), pending, work)
                        })
                    }
                    // Notification branches stay enabled so idle workers receive later stops and failures.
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
                let (event, pending_guard, event_work, completed) = match work {
                    EventWorkItem::Event(event) => {
                        let QueuedEvent {
                            event,
                            _pending,
                            work,
                            completed,
                        } = *event;
                        (event, Some(_pending), work, completed)
                    }
                    EventWorkItem::QueueFailure(ref reason, _pending, work) => (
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
                        work,
                        None,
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
                let persisted = if control.session.managed_wal_enabled() {
                    if control.worker_stop.load(Ordering::Acquire) {
                        drop(pending_guard);
                        facade.stop_event_worker(&control, rx);
                        break;
                    }
                    // Queued projections already hold original admission;
                    // legacy work-less events retain the existing fallback.
                    let persist_permit: Option<EventPermit> = match event_work.as_ref() {
                        None => match facade.diagnostic_slots.try_enter() {
                            Ok(waiting) => match waiting.start().await {
                                Ok(active) => Some(EventPermit::Control(Arc::new(active))),
                                Err(error) => {
                                    tracing::warn!(
                                        run_id = %control.run_id,
                                        %error,
                                        "work-less event degraded to recovery work"
                                    );
                                    control.event_work(true).ok().flatten()
                                }
                            },
                            Err(error) => {
                                tracing::warn!(
                                    run_id = %control.run_id,
                                    %error,
                                    "work-less event degraded to recovery work"
                                );
                                control.event_work(true).ok().flatten()
                            }
                        },
                        Some(work) => Some(work.clone()),
                    };
                    let owned_facade = Arc::clone(&facade);
                    let owned_control = Arc::clone(&control);
                    let owned_prepared = prepared.clone();
                    let owned_pending = pending_guard.as_ref().map(Arc::clone);
                    // The persistence task itself takes the lifecycle gate once
                    // it is past its last cancellation window, so the gate is
                    // never held across the fault-injection hook and an abort
                    // of the in-flight task can only release queue guards and
                    // budget work instead of orphaning the gate.
                    let (registered_tx, registered_rx) = tokio::sync::oneshot::channel::<()>();
                    let (persist_death_sender, persist_death_receiver) =
                        tokio::sync::oneshot::channel::<()>();
                    let task = tokio::spawn(async move {
                        // Wait until this task is registered in the in-flight
                        // slot so a concurrent abort can always find it inside
                        // the pre-SQL window. A closed channel means the
                        // spawning worker was aborted first; finish the
                        // persistence anyway instead of leaking the guard.
                        let _registered = registered_rx.await;
                        let _persist_death = persist_death_sender;
                        let _pending = owned_pending;
                        let result = std::panic::AssertUnwindSafe(
                            owned_facade.persist_runtime_event_with_retry(
                                &owned_control,
                                &owned_prepared,
                                persist_permit.as_ref(),
                            ),
                        )
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| {
                            Err(crate::session::ManagedEventError::Incomplete(
                                ClawError::Execution("runtime event worker panicked".to_string()),
                            ))
                        });
                        if let Err(crate::session::ManagedEventError::Incomplete(error)) = &result {
                            owned_control
                                .event_compensation_failed
                                .store(true, Ordering::Release);
                            quiesce_if_running(&owned_facade.phase);
                            tracing::error!(%error, "runtime event persistence is incomplete");
                        }
                        result
                    });
                    if let Ok(mut inflight) = control.inflight_persist.lock() {
                        *inflight = Some(task.abort_handle());
                    }
                    if let Ok(mut done) = control.inflight_persist_done.lock() {
                        *done = Some(persist_death_receiver);
                    }
                    let _ = registered_tx.send(());
                    match task.await {
                        Ok(result) => result,
                        Err(error) => Err(crate::session::ManagedEventError::Incomplete(
                            ClawError::Execution(format!("runtime event worker failed: {error}")),
                        )),
                    }
                } else {
                    facade
                        .persist_runtime_event_with_retry(&control, &prepared, None)
                        .await
                };
                if let Err(failure) = persisted {
                    let (error, incomplete) = match failure {
                        crate::session::ManagedEventError::NotCommitted(error) => (error, false),
                        crate::session::ManagedEventError::Incomplete(error) => (error, true),
                    };
                    drop(pending_guard);
                    if !incomplete && control.session.managed_wal_enabled() {
                        // A clean cursor/terminal refusal on an already
                        // terminal durable row means the run settled before
                        // this late non-terminal projection: keep the durable
                        // outcome instead of regressing it into recovery.
                        let settled = matches!(
                            control
                                .session
                                .get_request(
                                    RUNTIME_NAMESPACE,
                                    &control.request.thread_id,
                                    &control.request.request_id,
                                )
                                .await,
                            Ok(Some(record)) if record.lifecycle_state.is_terminal()
                        );
                        if settled {
                            tracing::info!(
                                run_id = %run_id,
                                sequence = prepared.runtime_event.sequence,
                                %error,
                                "late event over a settled run ignored"
                            );
                            continue;
                        }
                    }
                    // Stop the event worker before writing the compensating
                    // projection.  Otherwise a queued event with a larger
                    // sequence could race the recovery update and reopen an
                    // already failed request.
                    facade.stop_event_worker(&control, rx);
                    facade
                        .enter_event_recovery(
                            &control,
                            &error,
                            prepared.runtime_event.sequence,
                            incomplete,
                        )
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
                    if let Err(error) = facade
                        .maintain_retention_owned(
                            retention.terminal_retention_days,
                            retention.max_terminal_requests,
                        )
                        .await
                    {
                        // The terminal transition is already durable, so keep
                        // it intact and stop admission on a retention failure.
                        tracing::error!(
                            run_id = %run_id,
                            %error,
                            "terminal runtime retention failed"
                        );
                        quiesce_if_running(&facade.phase);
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
                if let Some(completed) = completed {
                    #[cfg(test)]
                    if control
                        .test_drop_event_completion
                        .swap(false, Ordering::AcqRel)
                    {
                        // The SQL write committed above; only the durability
                        // signal is lost. The cancel watchdog must re-query the
                        // ledger instead of trusting the oneshot alone.
                        drop(completed);
                    } else {
                        let _ = completed.send(());
                    }
                    #[cfg(not(test))]
                    let _ = completed.send(());
                }
                if is_failure_marker
                    || is_ack_marker
                    || matches!(
                        runtime_event.state,
                        RunLifecycleState::Cancelled | RunLifecycleState::Failed
                    )
                {
                    // 失败终态的失权联动（2026-11-17 计划 §4.3）：终态已落库，控制
                    // 块由 supervisor 在工作沉降后摘除；agent 可能仍停靠在 provider 内或正要发起下
                    // 一次调用。复用取消路径 `cancel_control_inner` 开头的同一对失权
                    // 动作，让旧执行者失去提交权限：`budget.cancel()` 使 Ordinary
                    // 相位的下一次 provider 调用（`prepare_provider` 的
                    // `is_cancelled` 检查）、工具/skill_run/robot 派发
                    // （`try_begin_tool_work` 与 `remaining(Ordinary)`）和事件工作
                    // （`event_work`）全部被拒；`provider_cancel` 信号让
                    // `await_provider` 立即放弃在途 provider 调用。事件提交由紧随
                    // 其后的 `stop_event_worker` 拒绝（`send_event_inner` 检查
                    // `worker_stop`/`event_failed`）。Cancelled 终态不重复执行：取消
                    // 路径自身已先做过同一对动作；Completed 的 ack marker 不是失败
                    // 终态，失权会破坏其后续 ack 语义。
                    if is_failure_marker || runtime_event.state == RunLifecycleState::Failed {
                        if let Some(budget) = &control.task_budget {
                            budget.cancel();
                        }
                        if let Some(signal) = &control.provider_cancel {
                            let _ = signal.send(true);
                        }
                    }
                    facade.stop_event_worker(&control, rx);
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
                let lifecycle_gate = if control.session.managed_wal_enabled() {
                    timeout_at(
                        TokioInstant::now() + WORKER_STOP_TIMEOUT,
                        control.lifecycle_gate.lock(),
                    )
                    .await
                    .ok()
                } else {
                    Some(control.lifecycle_gate.lock().await)
                };
                if lifecycle_gate.is_none() {
                    control
                        .event_compensation_failed
                        .store(true, Ordering::Release);
                    quiesce_if_running(&supervisor_facade.phase);
                    tracing::error!(run_id = %control.run_id, "runtime event persistence is still active");
                } else if control.session.managed_wal_enabled()
                    && control.event_compensation_failed.load(Ordering::Acquire)
                {
                    tracing::error!(run_id = %control.run_id, "retaining incomplete runtime event without compensation");
                } else if control.lifecycle_handed_off.load(Ordering::Acquire) {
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
                        Err(crate::session::ManagedEventError::NotCommitted(error)) => {
                            // The compensating write never committed: keep the
                            // runtime quiescing and retain the control so a
                            // later shutdown retry can compensate once storage
                            // recovers. Latching here would misreport a clean
                            // failure as an unsettled write.
                            tracing::error!(
                                run_id = %control.run_id,
                                %error,
                                "event worker compensation did not commit"
                            );
                            supervisor_facade
                                .phase
                                .send_replace(LifecyclePhase::Quiescing);
                        }
                        Err(crate::session::ManagedEventError::Incomplete(error)) => {
                            control
                                .event_compensation_failed
                                .store(true, Ordering::Release);
                            tracing::error!(
                                run_id = %control.run_id,
                                %join_error,
                                %error,
                                "event worker compensation outcome is uncertain"
                            );
                            supervisor_facade
                                .phase
                                .send_replace(LifecyclePhase::Quiescing);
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
            let state = control.snapshot.lock().await.state;
            if matches!(
                state,
                RunLifecycleState::CompletedPendingAck
                    | RunLifecycleState::Completed
                    | RunLifecycleState::Cancelled
                    | RunLifecycleState::Failed
            ) {
                supervisor_facade
                    .wait_agent_worker_completion(&control)
                    .await;
                if let Some(budget) = &control.task_budget
                    && let Err(error) = budget.wait_for_work_settlement().await
                {
                    tracing::error!(run_id = %control.run_id, %error, "request work settlement failed");
                    supervisor_facade
                        .phase
                        .send_replace(LifecyclePhase::Quiescing);
                    return;
                }
                if !control.event_compensation_failed.load(Ordering::Acquire)
                    && !control.agent_compensation_failed.load(Ordering::Acquire)
                    && control
                        .task_budget
                        .as_ref()
                        .is_none_or(|budget| budget.active_work() == 0)
                {
                    supervisor_facade.remove_control(&control).await;
                }
            }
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
        // quality-native-gates.py --gate governance-contract fails closed if a new
        // writer appears outside the known publisher set.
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
                    run_id: event
                        .action_id
                        .clone()
                        .unwrap_or_else(|| control.run_id.clone()),
                    action_id: action_id.clone(),
                    tool_name: tool_name.clone(),
                    reason: "uncertain side effect requires operator recovery".to_string(),
                });
            }
            RuntimeEventKind::ToolCompleted {
                is_error: false, ..
            } => {
                // A successful tool completion resolves a confirmation-gated
                // action: its pending summary is the one written by
                // `ConfirmationRequired` and carries an empty `action_id`.
                // Recovery-pending actions (uncertain outcomes) must stay: a
                // late agent outcome retains the recovery state for operator
                // review even when the underlying tool later reports success.
                if snapshot
                    .pending_action
                    .as_ref()
                    .is_some_and(|action| action.action_id.is_empty())
                {
                    pending_action = PendingActionWrite::Clear;
                }
            }
            RuntimeEventKind::Failed { error: event_error } => error = Some(event_error.clone()),
            RuntimeEventKind::Cancelled { .. } => pending_action = PendingActionWrite::Clear,
            RuntimeEventKind::EccUpdated { cycle } => {
                snapshot_ecc = Some((**cycle).clone());
                // The environment confirming an action's effect resolves any
                // pending confirmation/recovery action: it is no longer
                // awaiting an outcome, so later events must not keep writing
                // it into `runtime_requests.recovery_action` (a non-NULL
                // value would make the session-messages update treat the
                // request as inactive).
                if cycle.verdict.as_deref() == Some("env_success") {
                    pending_action = PendingActionWrite::Clear;
                }
            }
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

    async fn persist_runtime_event_with_retry(
        &self,
        control: &RunControl,
        prepared: &PreparedRuntimeEvent,
        work: Option<&EventPermit>,
    ) -> Result<(), crate::session::ManagedEventError> {
        for attempt in 0..EVENT_PERSIST_RETRIES {
            match self.persist_runtime_event(control, prepared, work).await {
                Err(crate::session::ManagedEventError::NotCommitted(error))
                    if claw_memory::sqlite::is_managed_wal_settlement_pending(&error) =>
                {
                    return Err(crate::session::ManagedEventError::Incomplete(error));
                }
                Err(crate::session::ManagedEventError::NotCommitted(error))
                    if attempt + 1 < EVENT_PERSIST_RETRIES =>
                {
                    sleep(Duration::from_millis(25 * (1_u64 << attempt))).await;
                    tracing::warn!(
                        run_id = ?prepared.runtime_event.run_id,
                        sequence = prepared.runtime_event.sequence,
                        attempt = attempt + 1,
                        %error,
                        "retrying runtime event persistence"
                    );
                }
                result => return result,
            }
        }
        Err(crate::session::ManagedEventError::NotCommitted(
            ClawError::Execution("runtime event persistence retry budget exhausted".to_string()),
        ))
    }

    async fn persist_runtime_event(
        &self,
        control: &RunControl,
        prepared: &PreparedRuntimeEvent,
        work: Option<&EventPermit>,
    ) -> Result<(), crate::session::ManagedEventError> {
        let managed = control.session.managed_wal_enabled();
        #[cfg(test)]
        if managed {
            control
                .session
                .test_lifecycle_write_faults()
                .before_sql()
                .await
                .map_err(crate::session::ManagedEventError::NotCommitted)?;
        }
        // The agent publishes its conversation under the same gate. Resolve
        // the live fields only after the last cancellable wait, and keep the
        // guard through WAL settlement and publication on every attempt.
        let _gate = control.lifecycle_gate.lock().await;
        if managed && let Ok(mut inflight) = control.inflight_persist.lock() {
            *inflight = None;
        }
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
        let persistence = crate::RuntimeEventPersistence {
            event: &prepared.runtime_event,
            messages: &messages,
            recovery_action: pending_action.as_ref(),
            ack_required: prepared.ack_required,
            ecc: prepared.ecc.as_ref(),
        };
        if managed {
            let work = work.ok_or_else(|| {
                crate::session::ManagedEventError::NotCommitted(ClawError::Execution(
                    "managed runtime event has no original work reservation".to_string(),
                ))
            })?;
            match work {
                EventPermit::Request(work) => {
                    control
                        .session
                        .persist_runtime_event_with_work(RUNTIME_NAMESPACE, persistence, work)
                        .await
                }
                EventPermit::Control(permit) => {
                    control
                        .session
                        .persist_runtime_event_with_control(RUNTIME_NAMESPACE, persistence, permit)
                        .await
                }
            }
        } else {
            control
                .session
                .persist_runtime_event(RUNTIME_NAMESPACE, persistence)
                .await
                .map_err(crate::session::ManagedEventError::NotCommitted)
        }?;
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
        Ok(())
    }

    async fn enter_event_recovery(
        &self,
        control: &Arc<RunControl>,
        error: &ClawError,
        sequence: u64,
        incomplete: bool,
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
        let settlement_pending = incomplete
            || claw_memory::sqlite::is_managed_wal_settlement_pending(error)
            || (control.session.managed_wal_enabled()
                && control.event_compensation_failed.load(Ordering::Acquire));
        if !settlement_pending {
            snapshot.sequence = sequence;
        }
        snapshot.state = RunLifecycleState::RecoveryRequired;
        snapshot.updated_at = Some(chrono::Utc::now().to_rfc3339());
        snapshot.recovery_required = true;
        snapshot.pending_action = Some(recovery_action.clone());
        snapshot.error = Some(RuntimeErrorInfo::from_error(error));
        let messages = snapshot.messages.clone();
        drop(snapshot);

        if settlement_pending {
            // SQLite may already have committed this event. Do not run a
            // compensating SQL write while its receipt remains unsettled.
            control
                .event_compensation_failed
                .store(true, Ordering::Release);
            quiesce_if_running(&self.phase);
            self.abort_agent_worker(control);
            return;
        }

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
            let recovery_error = match recovery_error {
                crate::session::ManagedEventError::NotCommitted(error)
                | crate::session::ManagedEventError::Incomplete(error) => error,
            };
            tracing::error!(
                run_id = %control.run_id,
                sequence,
                %recovery_error,
                "runtime event recovery projection could not be persisted"
            );
            self.phase.send_replace(LifecyclePhase::Quiescing);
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
        if control.execution_active.load(Ordering::Acquire)
            || control
                .task_budget
                .as_ref()
                .is_some_and(|budget| budget.active_work() != 0)
        {
            return;
        }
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
        permit: Arc<ActivePermit>,
        confirmation_run_id: Option<String>,
        #[cfg(all(feature = "robot", unix))] stop_handoff: Option<
            Arc<dyn claw_api::extension::ExtensionStopHandle>,
        >,
    ) -> bool {
        if control.execution_active.swap(true, Ordering::AcqRel) {
            return false;
        }
        let facade = Arc::clone(self);
        let worker_control = Arc::clone(&control);
        #[cfg(all(feature = "robot", unix))]
        let stop_cancellation = control
            .provider_cancel
            .as_ref()
            .map(watch::Sender::subscribe);
        let worker_future = async move {
            let control = worker_control;
            {
                let mut agent = control.agent.lock().await;
                agent.provider_worker_abort = Some(Arc::clone(&control.provider_abort));
            }
            let mut active_run = ActiveRunGuard {
                control: Arc::clone(&control),
                _permit: permit,
                normal_exit: false,
            };
            let trace_id = control.trace_id.clone();
            let message = control.request.user_message.clone();
            let managed = control.session.managed_wal_enabled();
            if managed {
                let ready = if let Some(budget) = control.task_budget.as_ref() {
                    let now = TokioInstant::now();
                    let remaining = budget.remaining(BudgetPhase::Ordinary);
                    if remaining.is_zero() {
                        false
                    } else {
                        let (completed, received) = oneshot::channel();
                        let queued = control.send_event_with_completion(
                            PendingEvent {
                                state: RunLifecycleState::Running,
                                kind: RuntimeEventKind::Accepted,
                                ecc: None,
                                action_id: None,
                            },
                            Some(completed),
                        );
                        if queued {
                            let cancellation = control
                                .provider_cancel
                                .as_ref()
                                .map(watch::Sender::subscribe);
                            let cancelled = async move {
                                if let Some(mut cancellation) = cancellation {
                                    loop {
                                        if *cancellation.borrow_and_update() {
                                            return;
                                        }
                                        if cancellation.changed().await.is_err() {
                                            std::future::pending::<()>().await;
                                        }
                                    }
                                } else {
                                    std::future::pending::<()>().await;
                                }
                            };
                            let completed = tokio::select! {
                                result = received => result.is_ok(),
                                () = tokio::time::sleep_until(now + remaining) => false,
                                () = cancelled => false,
                            };
                            completed
                                && !budget.is_cancelled()
                                && !budget.remaining(BudgetPhase::Ordinary).is_zero()
                        } else {
                            false
                        }
                    }
                } else {
                    false
                };
                if !ready {
                    if control
                        .task_budget
                        .as_ref()
                        .is_some_and(TaskBudget::is_cancelled)
                    {
                        let gate = timeout_at(
                            TokioInstant::now() + WORKER_STOP_TIMEOUT,
                            Arc::clone(&control.lifecycle_gate).lock_owned(),
                        )
                        .await;
                        if let Ok(_lifecycle_gate) = gate {
                            if control.terminal_claimed.load(Ordering::Acquire) {
                                drop(control.take_cancellation_permit());
                                active_run.complete();
                                return;
                            }
                            if control.cancelled.load(Ordering::Acquire) {
                                let reason = control
                                    .cancel_reason
                                    .lock()
                                    .await
                                    .clone()
                                    .unwrap_or_else(|| "cancelled by user".to_string());
                                let permit = control.take_cancellation_permit();
                                if control.send_cancellation_event(
                                    PendingEvent {
                                        state: RunLifecycleState::Cancelled,
                                        kind: RuntimeEventKind::Cancelled { reason },
                                        ecc: None,
                                        action_id: None,
                                    },
                                    permit.as_ref(),
                                ) {
                                    control.terminal_claimed.store(true, Ordering::Release);
                                    control.lifecycle_handed_off.store(true, Ordering::Release);
                                    active_run.complete();
                                    return;
                                }
                            }
                        }
                    }
                    control
                        .agent_compensation_failed
                        .store(true, Ordering::Release);
                    quiesce_if_running(&facade.phase);
                    tracing::error!(run_id = %control.run_id, "agent start event did not complete");
                    active_run.complete();
                    return;
                }
            }
            let owner = crate::GraphOwner {
                namespace: RUNTIME_NAMESPACE.to_string(),
                thread_id: control.request.thread_id.clone(),
                request_id: control.request.request_id.clone(),
                trace_id: control.trace_id.clone(),
            };
            let (result, messages, confirmation_projection) = {
                let mut confirmation_projection = None;
                let mut agent = control.agent.lock().await;
                let result = async {
                    if let Some(run_id) = confirmation_run_id.as_deref() {
                        agent.resolve_tool_confirmation(run_id, true).await?;
                    } else {
                        // Compression can commit while admission waits. Only the
                        // history captured by the durable claim belongs to this run.
                        let history = control.session.claimed_history(&owner).await?;
                        if agent.tool_call.is_some() || agent.skill_invocations.is_some() {
                            // An explicit command needs only its own frozen input.
                            agent.replace_messages(history.unwrap_or_default());
                        } else {
                            let messages = history.ok_or_else(|| ClawError::Execution(
                                "session history changed before chat started; reload the thread".into(),
                            ))?;
                            agent.context.replace_messages(messages);
                        }
                    }
                    agent
                        .process_with_trace_and_events_with_ecc_and_input(
                            &trace_id,
                            &message,
                            &control.request.input_parts,
                            |event| {
                                let pending = match event {
                                    StepEvent::Started { .. } if managed => None,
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
                                    if confirmation_run_id.is_some()
                                        && matches!(
                                            &pending.kind,
                                            RuntimeEventKind::ToolCompleted { .. }
                                        )
                                    {
                                        // Skill leaves complete through their parent call.
                                        // The ordered queue's last completion receipt also
                                        // covers every earlier tool result in this continuation.
                                        let (completed, received) = oneshot::channel();
                                        let _ = control.send_event_with_completion(
                                            pending,
                                            Some(completed),
                                        );
                                        confirmation_projection = Some(received);
                                    } else {
                                        let _ = control.send_event(pending);
                                    }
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
                        .await
                }
                .await;
                let messages = agent.messages();
                (result, messages, confirmation_projection)
            };
            if confirmation_run_id.is_some() && result.is_ok() && confirmation_projection.is_none()
            {
                control
                    .agent_compensation_failed
                    .store(true, Ordering::Release);
                quiesce_if_running(&facade.phase);
                tracing::error!(
                    run_id = %control.run_id,
                    "confirmed tool completed without a durable projection receipt"
                );
                active_run.complete();
                return;
            }
            if let Some(received) = confirmation_projection
                && !wait_for_confirmation_projection(received).await
            {
                control
                    .agent_compensation_failed
                    .store(true, Ordering::Release);
                quiesce_if_running(&facade.phase);
                tracing::error!(
                    run_id = %control.run_id,
                    "confirmed tool result projection did not settle"
                );
                active_run.complete();
                return;
            }
            if let Err(ClawError::RecoveryRequired {
                run_id,
                action_id,
                tool_name,
                ..
            }) = &result
            {
                control.remember_recovery(ActionSummary {
                    run_id: run_id.clone(),
                    action_id: action_id.clone(),
                    tool_name: tool_name.clone(),
                    reason: "uncertain side effect requires operator recovery".to_string(),
                });
            }
            let lifecycle_gate = match timeout_at(
                TokioInstant::now() + WORKER_STOP_TIMEOUT,
                Arc::clone(&control.lifecycle_gate).lock_owned(),
            )
            .await
            {
                Ok(gate) => gate,
                Err(_) => {
                    // The event worker still owns the lifecycle gate. Preserve
                    // the conservative failure semantics instead of blocking
                    // the run's final task indefinitely; shutdown's forced
                    // compensation owns the durable projection.
                    control
                        .agent_compensation_failed
                        .store(true, Ordering::Release);
                    quiesce_if_running(&facade.phase);
                    tracing::error!(
                        run_id = %control.run_id,
                        "agent completion could not acquire the lifecycle gate"
                    );
                    active_run.complete();
                    return;
                }
            };
            let known_recovery = control.known_recovery();
            if control.cancelled.load(Ordering::Acquire) || known_recovery.is_some() {
                if control.cancelled.load(Ordering::Acquire)
                    && control.terminal_claimed.load(Ordering::Acquire)
                {
                    drop(control.take_cancellation_permit());
                    active_run.complete();
                    return;
                }
                let pending = if let Some(action) = known_recovery {
                    if matches!(&result, Err(ClawError::RecoveryRequired { .. })) {
                        control.clear_all_inflight_actions();
                    }
                    PendingEvent {
                        state: RunLifecycleState::RecoveryRequired,
                        kind: RuntimeEventKind::RecoveryRequired {
                            action_id: action.action_id,
                            tool_name: action.tool_name,
                        },
                        ecc: None,
                        action_id: Some(action.run_id),
                    }
                } else {
                    let reason = control
                        .cancel_reason
                        .lock()
                        .await
                        .clone()
                        .unwrap_or_else(|| "cancelled by user".to_string());
                    PendingEvent {
                        state: RunLifecycleState::Cancelled,
                        kind: RuntimeEventKind::Cancelled { reason },
                        ecc: None,
                        action_id: None,
                    }
                };
                let terminal = pending.state == RunLifecycleState::Cancelled;
                let permit = if control.session.managed_wal_enabled() {
                    control.take_cancellation_permit()
                } else {
                    None
                };
                if control.send_cancellation_event(pending, permit.as_ref()) {
                    if terminal {
                        control.terminal_claimed.store(true, Ordering::Release);
                    }
                    control.lifecycle_handed_off.store(true, Ordering::Release);
                }
                active_run.complete();
                return;
            }
            match result {
                Ok(response) => {
                    if control.session.managed_wal_enabled() {
                        let work = control
                            .task_budget
                            .as_ref()
                            .ok_or_else(|| {
                                ClawError::Execution(
                                    "original task budget is unavailable".to_string(),
                                )
                            })
                            .and_then(|budget| {
                                if !budget.has_work_lifetime() {
                                    return Err(ClawError::Execution(
                                        "original admission permit is unavailable".to_string(),
                                    ));
                                }
                                budget
                                    .try_begin_work(BudgetPhase::Recovery)
                                    .map_err(|error| ClawError::Execution(error.to_string()))
                            });
                        let work = match work {
                            Ok(work) => work,
                            Err(error) => {
                                control
                                    .agent_compensation_failed
                                    .store(true, Ordering::Release);
                                quiesce_if_running(&facade.phase);
                                tracing::error!(%error, "agent completion work is unavailable");
                                active_run.complete();
                                return;
                            }
                        };
                        let owned_facade = Arc::clone(&facade);
                        let owned_control = Arc::clone(&control);
                        let pending = PendingEventGuard::new(
                            Arc::clone(&control.pending_events),
                            Arc::clone(&control.flush_notify),
                            1,
                        );
                        let completion = tokio::spawn(async move {
                            let _lifecycle_gate = lifecycle_gate;
                            let _pending = pending;
                            let result = std::panic::AssertUnwindSafe(
                                owned_control
                                    .session
                                    .save_messages_for_request(&owner, &messages, &work),
                            )
                            .catch_unwind()
                            .await
                            .unwrap_or_else(|_| {
                                Err(crate::session::ManagedEventError::Incomplete(
                                    ClawError::Execution(
                                        "agent completion worker panicked".to_string(),
                                    ),
                                ))
                            });
                            let handed_off = match result {
                                Ok(()) => {
                                    owned_control.snapshot.lock().await.messages = messages;
                                    let completed = owned_control.send_event(PendingEvent {
                                        state: RunLifecycleState::CompletedPendingAck,
                                        kind: RuntimeEventKind::Completed {
                                            message: Message {
                                                role: claw_api::Role::Assistant,
                                                content: response.into(),
                                                name: None,
                                                tool_call_id: None,
                                                tool_calls: None,
                                            },
                                        },
                                        ecc: None,
                                        action_id: None,
                                    });
                                    completed
                                        && owned_control.send_event(PendingEvent {
                                            state: RunLifecycleState::CompletedPendingAck,
                                            kind: RuntimeEventKind::AckRequired,
                                            ecc: None,
                                            action_id: None,
                                        })
                                }
                                Err(crate::session::ManagedEventError::NotCommitted(error)) => {
                                    owned_control.send_event(PendingEvent {
                                        state: RunLifecycleState::Failed,
                                        kind: RuntimeEventKind::Failed {
                                            error: RuntimeErrorInfo::from_error(&error),
                                        },
                                        ecc: None,
                                        action_id: None,
                                    })
                                }
                                Err(crate::session::ManagedEventError::Incomplete(error)) => {
                                    tracing::error!(%error, "agent completion persistence is incomplete");
                                    false
                                }
                            };
                            if handed_off {
                                owned_control
                                    .terminal_claimed
                                    .store(true, Ordering::Release);
                                owned_control
                                    .lifecycle_handed_off
                                    .store(true, Ordering::Release);
                            } else {
                                owned_control
                                    .agent_compensation_failed
                                    .store(true, Ordering::Release);
                                quiesce_if_running(&owned_facade.phase);
                            }
                        });
                        if let Err(error) = completion.await {
                            control
                                .agent_compensation_failed
                                .store(true, Ordering::Release);
                            quiesce_if_running(&facade.phase);
                            tracing::error!(%error, "agent completion worker failed");
                        }
                        active_run.complete();
                        return;
                    }
                    if let Err(error) = control
                        .session
                        .save_unmanaged_request_messages(&owner, &messages)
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
                                content: response.into(),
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
                    let pending =
                        PendingEvent::interruption(&error).unwrap_or_else(|| PendingEvent {
                            state: RunLifecycleState::Failed,
                            kind: RuntimeEventKind::Failed {
                                error: RuntimeErrorInfo::from_error(&error),
                            },
                            ecc: None,
                            action_id: None,
                        });
                    let state = pending.state;
                    if matches!(
                        state,
                        RunLifecycleState::WaitingConfirmation
                            | RunLifecycleState::RecoveryRequired
                    ) {
                        control.clear_all_inflight_actions();
                    }
                    // Retain original admission for the queued terminal write,
                    // without extending the task's active_work lifetime.
                    if control.send_event(pending) {
                        if state == RunLifecycleState::Failed {
                            control.terminal_claimed.store(true, Ordering::Release);
                        }
                        control.lifecycle_handed_off.store(true, Ordering::Release);
                    }
                }
            }
            active_run.complete();
        };
        #[cfg(all(feature = "robot", unix))]
        let worker = tokio::spawn(async move {
            if let Some(handoff) = stop_handoff {
                drive_with_stop(handoff, worker_future, stop_cancellation).await;
            } else {
                worker_future.await;
            }
        });
        #[cfg(not(all(feature = "robot", unix)))]
        let worker = tokio::spawn(worker_future);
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
            let needs_handoff = !supervisor_control
                .lifecycle_handed_off
                .load(Ordering::Acquire);
            let lifecycle_guard =
                if needs_handoff && supervisor_control.session.managed_wal_enabled() {
                    timeout_at(
                        TokioInstant::now() + WORKER_STOP_TIMEOUT,
                        supervisor_control.lifecycle_gate.lock(),
                    )
                    .await
                    .ok()
                } else {
                    None
                };
            let cannot_compensate = needs_handoff
                && supervisor_control.session.managed_wal_enabled()
                && (lifecycle_guard.is_none()
                    || supervisor_control
                        .event_compensation_failed
                        .load(Ordering::Acquire)
                    || supervisor_control
                        .agent_compensation_failed
                        .load(Ordering::Acquire));
            if cannot_compensate {
                supervisor_control
                    .agent_compensation_failed
                    .store(true, Ordering::Release);
                quiesce_if_running(&supervisor_facade.phase);
                tracing::error!(run_id = %supervisor_control.run_id, "retaining agent state while runtime event persistence is incomplete");
            } else if needs_handoff
                && !supervisor_control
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
                let recovery_run_id = recovery_action.as_ref().map(|action| action.run_id.clone());
                if let Some(action) = &recovery_action {
                    supervisor_control.remember_recovery(action.clone());
                }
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
                    let error = match error {
                        crate::session::ManagedEventError::NotCommitted(error)
                        | crate::session::ManagedEventError::Incomplete(error) => error,
                    };
                    tracing::error!(
                        run_id = %supervisor_control.run_id,
                        %error,
                        "agent worker lifecycle compensation could not be persisted"
                    );
                    supervisor_facade
                        .phase
                        .send_replace(LifecyclePhase::Quiescing);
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
                        action_id: recovery_run_id,
                    });
                }
            }
            drop(supervisor_control.take_cancellation_permit());
            supervisor_control
                .agent_done_flag
                .store(true, Ordering::Release);
            supervisor_control.agent_done.notify_waiters();
        });
        true
    }
}

fn validate_durable_replay_identity(record: &crate::RequestRecord) -> Result<(), ClawError> {
    if record.trace_id.trim().is_empty() || record.run_id.trim().is_empty() {
        return Err(ClawError::Execution(
            "original durable request identity is unavailable".to_string(),
        ));
    }
    Ok(())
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
        error: record.error,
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

    struct CompletionProvider {
        response: Response,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for CompletionProvider {
        fn name(&self) -> &'static str {
            "facade-completion"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _: &ChatRequest) -> Result<Response, ClawError> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Ok(self.response.clone())
        }

        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> Result<
            Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
            ClawError,
        > {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Ok(Box::new(futures::stream::iter([Ok(StreamChunk {
                delta: claw_api::Delta {
                    content: self.response.content.clone(),
                    tool_calls: None,
                },
                finish_reason: self.response.finish_reason.clone(),
            })])))
        }

        async fn warmup(&self) -> Result<(), ClawError> {
            Ok(())
        }

        async fn models(&self) -> Result<Vec<String>, ClawError> {
            Ok(vec![])
        }
    }

    struct CompletionObservation(Arc<AtomicUsize>);

    #[async_trait]
    impl claw_api::Tool for CompletionObservation {
        fn name(&self) -> &str {
            "completion_observe"
        }

        fn description(&self) -> &str {
            "observe a counted fixture value"
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }

        fn semantics(&self) -> claw_api::ToolSemantics {
            claw_api::ToolSemantics {
                read_only: true,
                idempotent: true,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            }
        }

        fn recovery_capabilities_for(
            &self,
            _: &serde_json::Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
                completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
                ..claw_api::ToolRecoveryCapabilities::default()
            }
        }

        async fn execute(&self, _: serde_json::Value) -> Result<String, ClawError> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok("observed".into())
        }
    }

    async fn completion_facade(
        config: &Config,
        provider: Arc<dyn Provider>,
        tool: Arc<CompletionObservation>,
    ) -> (Arc<RuntimeFacade>, Arc<RuntimeServices>) {
        let services = Arc::new(
            RuntimeServices::start_with_tools(config, crate::RuntimeProfile::PcAgent, vec![tool])
                .await
                .expect("completion runtime should start"),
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
        services
            .session_manager()
            .ensure_session("completion-thread", "Completion contract")
            .await
            .unwrap();
        (facade, services)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn truncated_response_failure_survives_restart_without_replay() {
        for (stream, with_tool, reason) in [
            (false, false, "length"),
            (true, false, "max_tokens"),
            (false, true, "length"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let mut config = Config::default();
            config.workspace.root = root.to_path_buf();
            config.workspace.logs_dir = root.join("logs");
            config.workspace.memory_dir = root.join("runtime");
            config.workspace.temp_dir = root.join("tmp");
            config.memory.path = root.join("memory.sqlite3");
            config.agent.stream = stream;
            config.agent.max_tokens = 512;
            let calls = Arc::new(AtomicUsize::new(0));
            let tool_calls = Arc::new(AtomicUsize::new(0));
            let tool = Arc::new(CompletionObservation(tool_calls.clone()));
            let provider: Arc<dyn Provider> = Arc::new(CompletionProvider {
                response: Response {
                    content: Some("unfinished plan".into()),
                    tool_calls: with_tool.then(|| {
                        vec![claw_api::ToolCall {
                            id: "truncated-call".into(),
                            function: claw_api::FunctionCall {
                                name: "completion_observe".into(),
                                arguments: "{}".into(),
                            },
                        }]
                    }),
                    finish_reason: Some(reason.into()),
                    usage: None,
                },
                calls: calls.clone(),
            });
            let (facade, services) =
                completion_facade(&config, provider.clone(), tool.clone()).await;
            let request = CommandRequest {
                thread_id: "completion-thread".into(),
                request_id: "completion-request".into(),
                user_message: "plan carefully".into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: vec![],
                skill_invocations: None,
            };
            let budget = TaskBudget::new(config.runtime.resources.clone(), Instant::now()).unwrap();
            let accepted = facade
                .start_with_budget(request.clone(), budget.clone())
                .await
                .unwrap();
            let record = timeout(Duration::from_secs(15), async {
                loop {
                    if let Some(record) = services
                        .session_manager()
                        .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
                        .await
                        .unwrap()
                        && matches!(
                            record.lifecycle_state,
                            RunLifecycleState::Failed
                                | RunLifecycleState::CompletedPendingAck
                                | RunLifecycleState::Completed
                        )
                    {
                        break record;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            let Ok(record) = record else {
                let cleanup = facade.shutdown().await;
                panic!(
                    "completion did not settle; stream={stream}, with_tool={with_tool}, cleanup={cleanup:?}"
                );
            };
            let events = services
                .session_manager()
                .runtime_events_since(
                    RUNTIME_NAMESPACE,
                    &request.thread_id,
                    &request.request_id,
                    0,
                )
                .await
                .unwrap();
            let replay = facade.start(request.clone()).await.unwrap();
            let ack = facade.acknowledge(&accepted.run_id).await;
            facade.shutdown().await.unwrap();
            drop(facade);
            drop(services);

            let (restarted, services) = completion_facade(&config, provider, tool).await;
            let restarted_replay = restarted.start(request.clone()).await.unwrap();
            let saved = services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
                .await
                .unwrap()
                .unwrap();
            let saved_events = services
                .session_manager()
                .runtime_events_since(
                    RUNTIME_NAMESPACE,
                    &request.thread_id,
                    &request.request_id,
                    0,
                )
                .await
                .unwrap();
            let leases = restarted.controller.active_lease_count();
            restarted.shutdown().await.unwrap();
            drop(restarted);
            drop(services);
            directory.close().unwrap();

            assert_eq!(
                record.lifecycle_state,
                RunLifecycleState::Failed,
                "{record:?}"
            );
            assert!(!record.ack_required);
            assert!(ack.is_err(), "a failed response cannot be ACKed: {ack:?}");
            assert_eq!(replay.run_id, accepted.run_id);
            assert!(replay.replay);
            assert_eq!(restarted_replay.run_id, accepted.run_id);
            assert!(restarted_replay.replay);
            assert_eq!(saved.lifecycle_state, RunLifecycleState::Failed);
            assert_eq!(saved.last_sequence, record.last_sequence);
            assert_eq!(saved.messages, record.messages);
            assert_eq!(saved_events, events);
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.state.is_terminal())
                    .count(),
                1
            );
            assert!(events.iter().any(|event| matches!(&event.kind,
                RuntimeEventKind::Failed { error } if error.code == "provider"
                    && error.message.contains("truncated") && error.message.contains(reason)
                    && error.message.contains("512"))));
            assert!(events.iter().all(|event| !matches!(
                event.kind,
                RuntimeEventKind::Completed { .. }
                    | RuntimeEventKind::AckRequired
                    | RuntimeEventKind::ToolStarted { .. }
            )));
            assert!(
                saved
                    .messages
                    .iter()
                    .all(|message| message.role != claw_api::Role::Assistant)
            );
            assert_eq!(calls.load(Ordering::Acquire), 1);
            assert_eq!(tool_calls.load(Ordering::Acquire), 0);
            assert_eq!(budget.snapshot().usage.provider_calls, 1);
            assert_eq!(budget.snapshot().usage.tool_calls, 0);
            assert_eq!(budget.active_work(), 0);
            assert_eq!(budget.snapshot().retained_work, 0);
            assert_eq!(leases, 0);
        }
    }

    struct RetentionTestState {
        reserve_entered: Arc<Notify>,
        settle_entered: Arc<Notify>,
        reserve_release: StdMutex<Option<std::sync::mpsc::Receiver<()>>>,
        settle_release: StdMutex<Option<std::sync::mpsc::Receiver<()>>>,
        reserve_calls: AtomicUsize,
        fail_reserve: bool,
    }

    struct RetentionTestLimiter(Arc<RetentionTestState>);
    struct RetentionTestReservation(Arc<RetentionTestState>);

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for RetentionTestLimiter {
        async fn reserve(
            &self,
            _demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            self.0.reserve_calls.fetch_add(1, Ordering::AcqRel);
            let release = self.0.reserve_release.lock().unwrap().take().unwrap();
            let entered = Arc::clone(&self.0.reserve_entered);
            tokio::task::spawn_blocking(move || {
                entered.notify_one();
                release.recv().unwrap();
            })
            .await
            .unwrap();
            if self.0.fail_reserve {
                return Err(ClawError::ResourceLimit(
                    "test retention failure".to_string(),
                ));
            }
            Ok(Box::new(RetentionTestReservation(Arc::clone(&self.0))))
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageReservation for RetentionTestReservation {
        async fn commit(&mut self) -> Result<(), ClawError> {
            let release = self.0.settle_release.lock().unwrap().take().unwrap();
            let entered = Arc::clone(&self.0.settle_entered);
            tokio::task::spawn_blocking(move || {
                entered.notify_one();
                release.recv().unwrap();
            })
            .await
            .unwrap();
            Ok(())
        }

        async fn release(&mut self) -> Result<(), ClawError> {
            claw_api::storage_budget::StorageReservation::commit(self).await
        }
    }

    async fn retention_test_session(
        fail_reserve: bool,
    ) -> (
        tempfile::TempDir,
        Arc<crate::SessionManager>,
        Arc<crate::SqliteCheckpointStore>,
        Arc<RetentionTestState>,
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("graph.sqlite3");
        std::fs::File::create(&database).unwrap();
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let checkpoints = crate::CheckpointManager::new(&url).await.unwrap();
        checkpoints.close().await;
        let store = Arc::new(crate::SqliteCheckpointStore::new(&url).await.unwrap());
        let graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        ));
        let backups = Arc::new(crate::StateBackupManager::new(
            directory.path().join("memory.sqlite3"),
            directory.path().join("backups"),
            3,
        ));
        let session = Arc::new(crate::SessionManager::new("sqlite::memory:").await.unwrap());
        session
            .bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
            .await
            .unwrap();
        session
            .bind_retention(graph, store.clone(), backups)
            .unwrap();
        session
            .begin_request_with_agent(
                crate::RequestIdentity {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: "retention-thread",
                    request_id: "retention-request",
                    trace_id: "retention-trace",
                    snapshot_fingerprint: "snapshot",
                },
                "request",
                "default-agent",
                "retention-run",
            )
            .await
            .unwrap();
        session
            .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: "retention-thread",
                request_id: "retention-request",
                lifecycle_state: RunLifecycleState::Completed,
                sequence: 1,
                messages: &[],
                ack_required: false,
                recovery_action: None,
            })
            .await
            .unwrap();
        let (reserve_tx, reserve_rx) = std::sync::mpsc::channel();
        let (settle_tx, settle_rx) = std::sync::mpsc::channel();
        let state = Arc::new(RetentionTestState {
            reserve_entered: Arc::new(Notify::new()),
            settle_entered: Arc::new(Notify::new()),
            reserve_release: StdMutex::new(Some(reserve_rx)),
            settle_release: StdMutex::new(Some(settle_rx)),
            reserve_calls: AtomicUsize::new(0),
            fail_reserve,
        });
        session
            .bind_storage_limiter(Arc::new(RetentionTestLimiter(Arc::clone(&state))))
            .unwrap();
        (directory, session, store, state, reserve_tx, settle_tx)
    }

    async fn wait_retention_pending_empty(pending: &AtomicU64, notify: &Notify) {
        timeout(Duration::from_secs(10), async {
            loop {
                let notified = notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if pending.load(Ordering::Acquire) == 0 {
                    break;
                }
                notified.await;
            }
        })
        .await
        .expect("owned retention did not finish");
    }

    #[tokio::test]
    async fn owned_retention_keeps_lock_and_pending_after_waiter_abort() {
        let (directory, session, store, state, reserve, settle) =
            retention_test_session(false).await;
        let gate = crate::file_lock::MaintenanceGate::for_database(
            &directory.path().join("graph.sqlite3"),
        )
        .unwrap();
        let pending = Arc::new(AtomicU64::new(0));
        let notify = Arc::new(Notify::new());
        let phase = watch::Sender::new(LifecyclePhase::Running);
        let deleted = Arc::new(AtomicU64::new(0));
        let receiver = spawn_owned_retention(
            Arc::clone(&session),
            30,
            0,
            phase.clone(),
            Arc::clone(&deleted),
            PendingEventGuard::new(Arc::clone(&pending), Arc::clone(&notify), 5),
        );
        let waiter = tokio::spawn(receiver);
        timeout(Duration::from_secs(10), state.reserve_entered.notified())
            .await
            .expect("retention did not begin reservation");
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(pending.load(Ordering::Acquire), 1);
        assert!(gate.try_start().await.unwrap().is_none());
        assert_eq!(
            timeout(
                Duration::from_secs(5),
                session.maintain_runtime_retention(RUNTIME_NAMESPACE, 30, 0),
            )
            .await
            .expect("concurrent maintenance waited")
            .unwrap(),
            0
        );
        assert_eq!(state.reserve_calls.load(Ordering::Acquire), 1);
        reserve.send(()).unwrap();
        timeout(Duration::from_secs(10), state.settle_entered.notified())
            .await
            .expect("retention did not settle the reservation");
        assert_eq!(pending.load(Ordering::Acquire), 1);
        assert!(gate.try_start().await.unwrap().is_none());
        settle.send(()).unwrap();
        wait_retention_pending_empty(&pending, &notify).await;
        assert!(gate.try_start().await.unwrap().is_some());
        assert_eq!(*phase.borrow(), LifecyclePhase::Running);
        assert_eq!(deleted.load(Ordering::Acquire), 1);
        session.close().await;
        store.close().await;
    }

    #[tokio::test]
    async fn owned_retention_failure_quiesces_even_when_waiter_is_aborted() {
        for detached in [false, true] {
            let (directory, session, store, state, reserve, _settle) =
                retention_test_session(true).await;
            let gate = crate::file_lock::MaintenanceGate::for_database(
                &directory.path().join("graph.sqlite3"),
            )
            .unwrap();
            let pending = Arc::new(AtomicU64::new(0));
            let notify = Arc::new(Notify::new());
            let phase = watch::Sender::new(LifecyclePhase::Running);
            let receiver = spawn_owned_retention(
                Arc::clone(&session),
                30,
                0,
                phase.clone(),
                Arc::new(AtomicU64::new(0)),
                PendingEventGuard::new(Arc::clone(&pending), Arc::clone(&notify), 5),
            );
            let waiter = tokio::spawn(receiver);
            timeout(Duration::from_secs(10), state.reserve_entered.notified())
                .await
                .expect("retention did not begin reservation");
            if detached {
                waiter.abort();
            }
            assert!(gate.try_start().await.unwrap().is_none());
            reserve.send(()).unwrap();
            if detached {
                assert!(waiter.await.unwrap_err().is_cancelled());
            } else {
                let error = waiter.await.unwrap().unwrap().unwrap_err();
                assert!(
                    matches!(error, ClawError::ResourceLimit(ref message) if message == "test retention failure")
                );
            }
            wait_retention_pending_empty(&pending, &notify).await;
            assert_eq!(*phase.borrow(), LifecyclePhase::Quiescing);
            assert!(gate.try_start().await.unwrap().is_some());
            session.close().await;
            store.close().await;
        }
    }

    #[tokio::test]
    async fn retention_failure_does_not_reopen_a_stopping_runtime() {
        for initial in [
            LifecyclePhase::Draining,
            LifecyclePhase::Flushing,
            LifecyclePhase::Closed,
        ] {
            let session = Arc::new(crate::SessionManager::new("sqlite::memory:").await.unwrap());
            let phase = watch::Sender::new(initial);
            let receiver = spawn_owned_retention(
                Arc::clone(&session),
                30,
                0,
                phase.clone(),
                Arc::new(AtomicU64::new(0)),
                PendingEventGuard::new(Arc::new(AtomicU64::new(0)), Arc::new(Notify::new()), 5),
            );
            assert!(matches!(
                receiver.await.unwrap(),
                Err(ClawError::Execution(_))
            ));
            assert_eq!(*phase.borrow(), initial);
            session.close().await;
        }
    }

    struct NeverProvider {
        chat_entered: Option<Arc<Notify>>,
        chat_release: Option<Arc<Notify>>,
        calls: Option<Arc<AtomicUsize>>,
    }

    #[async_trait]
    impl Provider for NeverProvider {
        fn name(&self) -> &'static str {
            "facade-never"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
            if let Some(calls) = &self.calls {
                calls.fetch_add(1, Ordering::AcqRel);
            }
            if let Some(chat_entered) = &self.chat_entered {
                chat_entered.notify_one();
            }
            if let Some(chat_release) = &self.chat_release {
                chat_release.notified().await;
                Ok(Response {
                    content: Some("released test provider".to_string()),
                    tool_calls: None,
                    finish_reason: None,
                    usage: None,
                })
            } else {
                std::future::pending().await
            }
        }

        async fn stream_chat(
            &self,
            _request: &ChatRequest,
        ) -> Result<
            Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
            ClawError,
        > {
            if let Some(calls) = &self.calls {
                calls.fetch_add(1, Ordering::AcqRel);
            }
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

    #[tokio::test]
    async fn manual_compression_reports_original_context_without_provider_calls() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, _directory) =
            test_facade_with_provider_count(None, None, Some(Arc::clone(&calls))).await;
        let mut profile = facade.agent_tool_profile("default-agent").await.unwrap();
        profile.id = "compression-only".into();
        profile.enabled_tools = Some(std::collections::BTreeSet::new());
        services
            .session_manager()
            .update_agent_tool_profile("default-agent", &profile)
            .await
            .unwrap();
        facade.tool_profiles.write().await.clear();
        let preview = facade
            .preview_skills(
                "default-agent",
                &[claw_api::SkillInvocation {
                    skill: "profile-binding-missing".into(),
                    arguments: serde_json::json!({}),
                }],
            )
            .await;
        assert!(
            matches!(
                &preview,
                Err(RuntimeFacadeError::Claw(ClawError::Tool(message)))
                    if message.contains("unknown skill")
            ),
            "cache-miss preview must read the durable agent: {preview:?}"
        );
        facade.tool_profiles.write().await.clear();
        let lease = facade.controller.lease().await.unwrap();
        let bound = facade
            .bind_agent_for(&lease, "default-agent")
            .await
            .unwrap();
        assert_eq!(bound.tool_profile, profile);
        assert!(bound.visible_tool_names.is_empty());
        assert!(matches!(
            facade.bind_agent_for(&lease, "unregistered-agent").await,
            Err(RuntimeFacadeError::Claw(ClawError::NotFound(_)))
        ));
        drop(bound);
        drop(lease);
        let messages: Vec<_> = (0..105)
            .map(|index| Message {
                role: claw_api::Role::User,
                content: format!("request {index}").into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            })
            .collect();
        facade
            .save_session_messages("fault-thread", &messages)
            .await
            .unwrap();
        let result = facade
            .compress_session_to_fit("fault-thread")
            .await
            .unwrap();
        let saved = facade.get_session("fault-thread").await.unwrap().unwrap();
        facade.shutdown().await.unwrap();
        assert_eq!(
            result.before_tokens,
            crate::TokenEstimator::estimate_messages(&messages)
        );
        assert_eq!(result.entries_removed, 5);
        assert_eq!(result.messages.len(), 100);
        assert_eq!(
            result.after_tokens,
            crate::TokenEstimator::estimate_messages(&result.messages)
        );
        assert_eq!(saved.messages, result.messages);
        assert_eq!(result.messages.last(), messages.last());
        assert_eq!(calls.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn manual_compression_refuses_oversized_protected_context_without_saving() {
        let (facade, _services, _directory) = test_facade().await;
        let lease = facade.controller.lease().await.unwrap();
        let budget = facade
            .bind_agent_for(&lease, "default-agent")
            .await
            .unwrap()
            .context
            .token_budget();
        drop(lease);
        let messages = [Message {
            role: claw_api::Role::User,
            content: "x".repeat(budget + 1).into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        facade
            .save_session_messages("fault-thread", &messages)
            .await
            .unwrap();
        let result = facade.compress_session_to_fit("fault-thread").await;
        let saved = facade.get_session("fault-thread").await.unwrap().unwrap();
        facade.shutdown().await.unwrap();
        assert!(matches!(
            result,
            Err(RuntimeFacadeError::Claw(ClawError::ResourceLimit(_)))
        ));
        assert_eq!(saved.messages, messages);
    }

    #[tokio::test]
    async fn manual_compression_preserves_the_history_of_an_active_request() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (facade, _services, _directory) =
            test_facade_with_chat_notification(Some(Arc::clone(&entered)), Some(release)).await;
        start_never_run(&facade).await;
        timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let before = facade.get_session("fault-thread").await.unwrap().unwrap();
        let result = facade.compress_session_to_fit("fault-thread").await;
        let after = facade.get_session("fault-thread").await.unwrap().unwrap();
        facade.shutdown().await.unwrap();
        assert!(matches!(
            result,
            Err(RuntimeFacadeError::Claw(ClawError::Execution(_)))
        ));
        assert_eq!(before.messages, after.messages);
        assert_eq!(before.updated_at, after.updated_at);
    }

    fn history_message(
        role: claw_api::Role,
        content: impl Into<claw_api::MessageContent>,
    ) -> Message {
        Message {
            role,
            content: content.into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    async fn finish_history_run(
        facade: &Arc<RuntimeFacade>,
        control: Arc<RunControl>,
        release: &Notify,
    ) -> (Vec<Message>, claw_api::budget::ContextBudgetSnapshot) {
        release.notify_one();
        timeout(
            Duration::from_secs(10),
            facade.wait_event_worker_completion(&control),
        )
        .await
        .unwrap();
        let diagnostics = facade.run_diagnostics(&control.run_id, None).await.unwrap();
        let saved = facade.get_session("fault-thread").await.unwrap().unwrap();
        facade.acknowledge(&control.run_id).await.unwrap();
        drop(control);
        facade.shutdown().await.unwrap();
        (saved.messages, diagnostics.agent_context_budget.unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_history_event_waiting_for_sql_keeps_the_completed_conversation() {
        let (facade, services, _directory, control, release, _) =
            test_facade_with_parked_agent().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::ToolCompleted {
                action_id: "earlier".into(),
                tool_name: "probe".into(),
                output: "done".into(),
                is_error: false,
            },
            ecc: None,
            action_id: Some("earlier".into()),
        }));
        timeout(Duration::from_secs(10), faults.wait_until_blocked())
            .await
            .unwrap();
        release.notify_one();
        let finished = timeout(Duration::from_secs(10), async {
            while !control.agent_done_flag.load(Ordering::Acquire) {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        faults.release();
        finished.unwrap();
        wait_for_pending_events(&facade, &control).await;
        let expected = facade
            .get_session(&control.request.thread_id)
            .await
            .unwrap()
            .unwrap();
        let snapshot = facade.get_run_snapshot(&control.run_id).await.unwrap();
        let record = durable_record(&services, &control.run_id);
        facade.acknowledge(&control.run_id).await.unwrap();
        drop(control);
        facade.shutdown().await.unwrap();
        assert!(
            expected
                .messages
                .iter()
                .any(|message| message.role == claw_api::Role::User)
        );
        assert_eq!(record.messages, expected.messages);
        assert_eq!(snapshot.messages, expected.messages);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn confirmed_tool_history_waits_for_its_durable_projection() {
        use claw_api::budget::BudgetPhase;

        let (facade, services, _directory, control, chat_release, _) =
            test_facade_with_parked_agent().await;
        let session = services.session_manager();
        let before_completion = control.snapshot.lock().await.sequence;
        let (earlier_completed, earlier_received) = oneshot::channel();
        drop(earlier_received);
        assert!(control.send_event_with_completion(
            PendingEvent {
                state: RunLifecycleState::Running,
                kind: RuntimeEventKind::ToolCompleted {
                    action_id: "earlier-call".into(),
                    tool_name: "probe".into(),
                    output: "earlier action committed".into(),
                    is_error: false,
                },
                ecc: None,
                action_id: Some("earlier-call".into()),
            },
            Some(earlier_completed),
        ));
        wait_for_pending_events(&facade, &control).await;
        let earlier_events = session
            .runtime_events_since(
                RUNTIME_NAMESPACE,
                &control.request.thread_id,
                &control.request.request_id,
                before_completion,
            )
            .await
            .unwrap();
        assert_eq!(earlier_events.len(), 1);
        assert!(matches!(
            &earlier_events[0].kind,
            RuntimeEventKind::ToolCompleted {
                action_id,
                is_error: false,
                ..
            } if action_id == "earlier-call"
        ));
        let current = session
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .unwrap()
            .unwrap();
        let action = claw_api::ActionSummary {
            run_id: format!("agent:{}:tool:confirmed-call", control.trace_id),
            action_id: String::new(),
            tool_name: "probe".into(),
            reason: "operator confirmed the action".into(),
        };
        let waiting = session
            .test_permitted_lifecycle(crate::session::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: &control.request.thread_id,
                request_id: &control.request.request_id,
                lifecycle_state: RunLifecycleState::WaitingConfirmation,
                sequence: current.last_sequence + 1,
                messages: &current.messages,
                ack_required: false,
                recovery_action: Some(&action),
            })
            .await
            .unwrap();
        {
            let mut snapshot = control.snapshot.lock().await;
            snapshot.state = RunLifecycleState::WaitingConfirmation;
            snapshot.pending_action = Some(action);
            snapshot.sequence = waiting.last_sequence;
            control
                .sequence
                .store(waiting.last_sequence, Ordering::Release);
        }

        let owner = crate::GraphOwner {
            namespace: RUNTIME_NAMESPACE.into(),
            thread_id: control.request.thread_id.clone(),
            request_id: control.request.request_id.clone(),
            trace_id: control.trace_id.clone(),
        };
        let messages = vec![
            history_message(claw_api::Role::User, "confirmed request"),
            history_message(claw_api::Role::Assistant, "confirmed response"),
        ];
        let premature_work = control
            .task_budget
            .as_ref()
            .unwrap()
            .try_begin_work(BudgetPhase::Recovery)
            .unwrap();
        assert!(matches!(
            session
                .save_messages_for_request(&owner, &messages, &premature_work)
                .await,
            Err(crate::session::ManagedEventError::NotCommitted(
                ClawError::Execution(_)
            ))
        ));
        drop(premature_work);

        let faults = session.test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        let (completed, received) = oneshot::channel();
        assert!(control.send_event_with_completion(
            PendingEvent {
                state: RunLifecycleState::Running,
                kind: RuntimeEventKind::ToolCompleted {
                    action_id: "confirmed-call".into(),
                    tool_name: "probe".into(),
                    output: "action committed".into(),
                    is_error: false,
                },
                ecc: None,
                action_id: Some("confirmed-call".into()),
            },
            Some(completed),
        ));
        timeout(Duration::from_secs(10), faults.wait_until_blocked())
            .await
            .unwrap();

        let work = control
            .task_budget
            .as_ref()
            .unwrap()
            .try_begin_work(BudgetPhase::Recovery)
            .unwrap();
        let save_control = Arc::clone(&control);
        let save_session = Arc::clone(session);
        let save_owner = owner.clone();
        let save_messages = messages.clone();
        let mut save = tokio::spawn(async move {
            if !wait_for_confirmation_projection(received).await {
                return Err("confirmation event did not settle".to_string());
            }
            let _lifecycle_gate = Arc::clone(&save_control.lifecycle_gate).lock_owned().await;
            save_session
                .save_messages_for_request(&save_owner, &save_messages, &work)
                .await
                .map_err(|error| match error {
                    crate::session::ManagedEventError::NotCommitted(error)
                    | crate::session::ManagedEventError::Incomplete(error) => error.to_string(),
                })
        });
        assert!(
            timeout(WORKER_STOP_TIMEOUT + Duration::from_millis(100), &mut save)
                .await
                .is_err()
        );
        assert_eq!(
            session
                .get(&control.request.thread_id)
                .await
                .unwrap()
                .unwrap()
                .messages,
            current.messages
        );
        faults.release();
        save.await.unwrap().unwrap();
        assert_eq!(
            session
                .get(&control.request.thread_id)
                .await
                .unwrap()
                .unwrap()
                .messages,
            messages
        );

        release_test_provider(&control, &chat_release, true).await;
        wait_for_pending_events(&facade, &control).await;
        drop(control);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn stale_history_before_worker_start_never_reaches_the_provider() {
        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        let (facade, _services, _directory) = test_facade_with_provider_count(
            None,
            Some(Arc::clone(&release)),
            Some(Arc::clone(&calls)),
        )
        .await;
        let hook = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let starting = Arc::clone(&facade);
        let worker = tokio::spawn(async move { start_never_run(&starting).await });
        timeout(Duration::from_secs(10), hook.reached.notified())
            .await
            .unwrap();
        let edited = [history_message(claw_api::Role::User, "private new history")];
        facade
            .save_session_messages("fault-thread", &edited)
            .await
            .unwrap();
        *facade.registration_hook.lock().unwrap() = None;
        hook.release.notify_one();
        release.notify_one();
        let run = worker.await.unwrap();
        let state = timeout(Duration::from_secs(10), async {
            loop {
                let snapshot = facade.get_run_snapshot(&run.run_id).await.unwrap();
                if snapshot.state.is_terminal() || snapshot.ack_required {
                    return snapshot.state;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let saved = facade.get_session("fault-thread").await.unwrap().unwrap();
        facade.shutdown().await.unwrap();
        assert_eq!(state, RunLifecycleState::Failed);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        assert_eq!(saved.messages, edited);
    }

    #[tokio::test]
    async fn stale_history_completion_preserves_an_independent_edit_and_does_not_replay() {
        let (facade, _services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        assert!(matches!(
            facade
                .clear_session_history(&control.request.thread_id)
                .await,
            Err(ClawError::Execution(_))
        ));
        let edited = [history_message(claw_api::Role::User, "independent edit")];
        facade
            .save_session_messages(&control.request.thread_id, &edited)
            .await
            .unwrap();
        release.notify_one();
        timeout(
            Duration::from_secs(10),
            facade.wait_event_worker_completion(&control),
        )
        .await
        .unwrap();
        let saved = facade
            .get_session(&control.request.thread_id)
            .await
            .unwrap()
            .unwrap();
        let snapshot = facade.get_run_snapshot(&control.run_id).await.unwrap();
        let replay = facade.start(control.request.clone()).await.unwrap();
        assert_eq!(replay.run_id, control.run_id);
        facade
            .clear_session_history(&control.request.thread_id)
            .await
            .unwrap();
        let cleared = facade
            .get_session(&control.request.thread_id)
            .await
            .unwrap()
            .unwrap();
        drop(control);
        facade.shutdown().await.unwrap();
        assert!(cleared.messages.is_empty());
        assert_eq!(saved.messages, edited);
        assert_eq!(snapshot.state, RunLifecycleState::Failed);
        assert!(!snapshot.ack_required);
        assert!(replay.replay);
        assert_eq!(calls.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn queued_request_uses_history_compressed_before_its_claim() {
        use claw_api::Role;

        let release = Arc::new(Notify::new());
        let (facade, _services, _directory) =
            test_facade_with_chat_notification(None, Some(Arc::clone(&release))).await;
        let allowance = facade
            .current_snapshot()
            .default_model_context()
            .input_budget_tokens
            .unwrap();
        // Manual compression protects the latest user. After another user turn,
        // a stale history would select the smaller, previously discarded turn.
        let history = [
            history_message(Role::User, "a".repeat(allowance / 7)),
            history_message(Role::Assistant, "b".repeat(allowance / 7)),
            history_message(Role::User, "c".repeat(allowance * 4 / 5)),
            history_message(Role::Assistant, "latest reply"),
        ];
        facade
            .save_session_messages("fault-thread", &history)
            .await
            .unwrap();

        let slots: Vec<_> = (0..facade.run_capacity().0)
            .map(|_| facade.enter_run().unwrap())
            .collect();
        let starting = Arc::clone(&facade);
        let worker = tokio::spawn(async move { started_control(&starting).await });
        timeout(Duration::from_secs(10), async {
            while facade.controller.active_lease_count() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the waiting request must have read the session and bound its lease");
        assert_eq!(facade.resource_snapshot().waiting, 1);
        let compressed = facade
            .compress_session_to_fit("fault-thread")
            .await
            .unwrap();
        assert_eq!(compressed.entries_removed, 2);
        assert!(compressed.messages == history[2..]);
        drop(slots);

        let control = timeout(Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap();
        let (saved, budget) = finish_history_run(&facade, control, &release).await;
        assert!(
            saved.starts_with(&compressed.messages),
            "completion replaced the manually compressed history with stale messages"
        );
        assert_eq!(saved.len(), compressed.messages.len() + 2);
        assert_eq!(budget.conversation_messages, compressed.messages.len() + 1);
    }

    #[tokio::test]
    async fn fresh_chat_keeps_small_messages_when_history_exceeds_the_window() {
        use claw_api::Role;

        let release = Arc::new(Notify::new());
        let (facade, _services, _directory) =
            test_facade_with_chat_notification(None, Some(Arc::clone(&release))).await;
        let window = facade
            .current_snapshot()
            .default_model_context()
            .context_window;
        let history = [
            history_message(Role::User, "small earlier turn"),
            history_message(Role::Assistant, "x".repeat(window)),
            history_message(Role::User, "latest question"),
            history_message(Role::Assistant, "latest reply"),
        ];
        facade
            .save_session_messages("fault-thread", &history)
            .await
            .unwrap();
        let (_, preview) = facade
            .session_context_preview("fault-thread")
            .await
            .unwrap();
        assert_eq!(preview.selected_messages, 3);
        let control = started_control(&facade).await;
        let (saved, budget) = finish_history_run(&facade, control, &release).await;
        assert_eq!(saved.first(), Some(&history[0]));
        assert_eq!(&saved[1..3], &history[2..]);
        assert_eq!(budget.conversation_messages, history.len() + 1);
        assert_eq!(budget.selected_messages, preview.selected_messages + 1);
        assert!(budget.request_upper_bound <= window);
    }

    #[tokio::test]
    async fn admission_projection_keeps_the_three_real_gates_separate() {
        let (facade, _services, _temp) = test_facade().await;
        let before = facade.admission_snapshot();
        assert_eq!(before.ordinary, facade.resource_snapshot());
        assert_eq!(before.diagnostic.available_active, 1);
        assert_eq!(before.diagnostic.available_waiting, 0);
        let ordinary = facade.run_slots.try_enter().unwrap().start().await.unwrap();
        let diagnostic = facade
            .diagnostic_slots
            .try_enter()
            .unwrap()
            .start()
            .await
            .unwrap();
        let during = facade.admission_snapshot();
        assert_eq!(during.ordinary.active, 1);
        assert_eq!(during.diagnostic.active, 1);
        assert_eq!(during.diagnostic.available_active, 0);
        assert_eq!(during.stop, before.stop);
        assert!(facade.diagnostic_slots.try_enter().is_err());
        let stop = facade
            .stop_slots
            .try_enter()
            .unwrap()
            .start()
            .await
            .unwrap();
        assert_eq!(facade.admission_snapshot().stop.active, 1);
        let projection = crate::RuntimeProjectionService::new(facade.clone())
            .diagnostics()
            .await;
        assert_eq!(projection.admission, Some(facade.admission_snapshot()));
        assert_eq!(
            projection.model_context,
            Some(facade.current_snapshot().default_model_context())
        );
        drop(stop);
        drop(diagnostic);
        drop(ordinary);
        assert_eq!(facade.admission_snapshot(), before);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn immediate_graph_diagnostics_report_live_control_availability() {
        let (facade, _services, _directory) = test_facade().await;
        let control = started_control(&facade).await;
        let run_id = control.run_id.clone();
        {
            let _controls = facade.controls.write().await;
            assert!(facade.try_run_graph_writes(&run_id).unwrap().is_none());
        }
        assert!(
            facade
                .try_run_graph_writes("unknown-run")
                .unwrap()
                .is_none()
        );
        let page = facade.try_run_graph_writes(&run_id).unwrap().unwrap();
        assert!(page.writes.is_empty());
        assert!(!page.truncated);
        drop(control);
        facade.shutdown().await.unwrap();
        assert!(facade.try_run_graph_writes(&run_id).unwrap().is_none());
    }

    async fn test_facade() -> (Arc<RuntimeFacade>, Arc<RuntimeServices>, tempfile::TempDir) {
        test_facade_with_chat_notification(None, None).await
    }

    async fn test_facade_with_chat_notification(
        chat_entered: Option<Arc<Notify>>,
        chat_release: Option<Arc<Notify>>,
    ) -> (Arc<RuntimeFacade>, Arc<RuntimeServices>, tempfile::TempDir) {
        test_facade_with_provider_count(chat_entered, chat_release, None).await
    }

    async fn test_facade_with_provider_count(
        chat_entered: Option<Arc<Notify>>,
        chat_release: Option<Arc<Notify>>,
        calls: Option<Arc<AtomicUsize>>,
    ) -> (Arc<RuntimeFacade>, Arc<RuntimeServices>, tempfile::TempDir) {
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
        let provider: Arc<dyn Provider> = Arc::new(NeverProvider {
            chat_entered,
            chat_release,
            calls,
        });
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
        facade.initialize().await.expect("facade should initialize");
        services
            .session_manager()
            .ensure_session("fault-thread", "Fault injection")
            .await
            .expect("test session should exist");
        (facade, services, directory)
    }

    #[tokio::test]
    async fn workspace_projection_reads_back_roots_and_marks_sub_capabilities_unavailable() {
        let (facade, _services, _directory) = test_facade().await;
        let config = facade.services().config();

        let projection = facade.workspace_projection();
        assert_eq!(projection.state, ProjectionState::Ready);
        let projection = projection
            .data
            .expect("ready projection should carry workspace data");

        assert_eq!(
            projection.active_root,
            config.workspace.root.to_string_lossy().into_owned()
        );
        assert_eq!(
            projection.managed_roots,
            config
                .workspace
                .managed_roots
                .iter()
                .map(|root| root.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        );

        for capability in [&projection.tree, &projection.git_status, &projection.diff] {
            assert_eq!(capability.state, ProjectionState::Unavailable);
            assert!(
                capability
                    .reason
                    .as_ref()
                    .is_some_and(|reason| !reason.is_empty())
            );
        }

        facade.shutdown().await.unwrap();
    }

    struct EventTestLimiter {
        inner: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        pause_receipt: AtomicBool,
        receipt_entered: Arc<Notify>,
        receipt_release: Arc<Notify>,
    }

    struct EventTestReservation {
        inner: Box<dyn claw_api::storage_budget::StorageReservation>,
        receipt_entered: Arc<Notify>,
        receipt_release: Arc<Notify>,
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageReservation for EventTestReservation {
        async fn commit(&mut self) -> Result<(), ClawError> {
            self.inner.commit().await
        }

        async fn release(&mut self) -> Result<(), ClawError> {
            self.inner.release().await
        }

        async fn wal_allocation(
            &mut self,
        ) -> Result<claw_api::storage_budget::WalAllocation, ClawError> {
            self.inner.wal_allocation().await
        }

        async fn commit_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.receipt_entered.notify_one();
            self.receipt_release.notified().await;
            self.inner.commit_with_wal_receipt(receipt).await
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.inner.release_with_wal_receipt(receipt).await
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for EventTestLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            self.inner.reserve(demands).await
        }

        async fn reserve_request_tail_and_write(
            &self,
            trace_id: &str,
            tail: claw_api::storage_budget::RequestWalTail,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            self.inner
                .reserve_request_tail_and_write(trace_id, tail, demands)
                .await
        }

        async fn reserve_request_write(
            &self,
            trace_id: &str,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            let guard = self.inner.reserve_request_write(trace_id, demands).await?;
            if self.pause_receipt.swap(false, Ordering::AcqRel) {
                Ok(Box::new(EventTestReservation {
                    inner: guard,
                    receipt_entered: Arc::clone(&self.receipt_entered),
                    receipt_release: Arc::clone(&self.receipt_release),
                }))
            } else {
                Ok(guard)
            }
        }

        async fn replenish_request_tail_and_write(
            &self,
            trace_id: &str,
            tail: claw_api::storage_budget::RequestWalTail,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Option<Box<dyn claw_api::storage_budget::StorageReservation>>, ClawError>
        {
            let guard = self
                .inner
                .replenish_request_tail_and_write(trace_id, tail, demands)
                .await?;
            let Some(guard) = guard else {
                return Ok(None);
            };
            if self.pause_receipt.swap(false, Ordering::AcqRel) {
                Ok(Some(Box::new(EventTestReservation {
                    inner: guard,
                    receipt_entered: Arc::clone(&self.receipt_entered),
                    receipt_release: Arc::clone(&self.receipt_release),
                })))
            } else {
                Ok(Some(guard))
            }
        }

        async fn request_tail_status(
            &self,
            trace_id: &str,
        ) -> Result<Option<claw_api::storage_budget::RequestWalTailStatus>, ClawError> {
            self.inner.request_tail_status(trace_id).await
        }

        async fn release_request_tail(&self, trace_id: &str) -> Result<(), ClawError> {
            self.inner.release_request_tail(trace_id).await
        }
    }

    async fn test_managed_event_facade() -> (
        Arc<RuntimeFacade>,
        Arc<RuntimeServices>,
        tempfile::TempDir,
        Arc<Notify>,
        Arc<Notify>,
        Arc<EventTestLimiter>,
    ) {
        test_managed_event_facade_with_calls(None).await
    }

    async fn test_managed_event_facade_with_calls(
        calls: Option<Arc<AtomicUsize>>,
    ) -> (
        Arc<RuntimeFacade>,
        Arc<RuntimeServices>,
        tempfile::TempDir,
        Arc<Notify>,
        Arc<Notify>,
        Arc<EventTestLimiter>,
    ) {
        use claw_api::storage_budget::WalDatabase;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config.agent.stream = false;
        let mut services = RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        services
            .session_manager()
            .ensure_session("fault-thread", "Fault injection")
            .await
            .unwrap();
        let limits = config.runtime.resources.storage;
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &config.memory.path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool =
            sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(vfs.options(
                    sqlx::sqlite::SqliteConnectOptions::new().filename(&config.memory.path),
                ))
                .await
                .unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        let limiter = Arc::new(EventTestLimiter {
            inner: services.storage_limiter(),
            pause_receipt: AtomicBool::new(false),
            receipt_entered: Arc::new(Notify::new()),
            receipt_release: Arc::new(Notify::new()),
        });
        let binding_limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> = limiter.clone();
        let manager = Arc::new(
            crate::SessionManager::from_shared_pool(pool, &limits, binding_limiter, Some(vfs))
                .await
                .unwrap(),
        );
        manager.bind_storage_limits(limits, 30).await.unwrap();
        services.replace_session_manager_for_test(manager).unwrap();
        let services = Arc::new(services);
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let provider: Arc<dyn Provider> = Arc::new(NeverProvider {
            chat_entered: Some(Arc::clone(&entered)),
            chat_release: Some(Arc::clone(&release)),
            calls,
        });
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
        (facade, services, directory, entered, release, limiter)
    }

    async fn seed_managed_ack_request(
        facade: &RuntimeFacade,
        services: &RuntimeServices,
        request_id: &str,
        trace_id: &str,
    ) -> String {
        use crate::checkpoint::{AGENT_CHECKPOINT_VERSION, AgentCheckpoint, AgentCheckpointPhase};

        let run_id = format!("agent:{trace_id}");
        let limits = facade.current_snapshot().config.runtime.resources.clone();
        let budget = TaskBudget::new(limits, Instant::now()).unwrap();
        let slots = AdmissionBudget::new(1, 0).unwrap();
        let permit = Arc::new(slots.try_enter().unwrap().start().await.unwrap());
        let lifetime: Arc<dyn Send + Sync> = permit.clone();
        budget.attach_work_lifetime(lifetime).unwrap();
        let checkpoint = budget.checkpoint().unwrap();
        let claim_work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        let session = services.session_manager();
        let fingerprint = facade.current_snapshot().fingerprint.clone();
        let profile = AgentToolProfile::all();
        session
            .begin_request_with_task_budget(
                crate::RequestIdentity {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: "fault-thread",
                    request_id,
                    trace_id,
                    snapshot_fingerprint: &fingerprint,
                },
                "acknowledgment input",
                "default-agent",
                &run_id,
                &profile,
                &[],
                None,
                None,
                None,
                &checkpoint,
                budget.clone(),
                claim_work,
            )
            .await
            .unwrap();
        let event_work = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        let event = RuntimeEvent {
            thread_id: "fault-thread".to_string(),
            request_id: request_id.to_string(),
            trace_id: trace_id.to_string(),
            run_id: Some(run_id.clone()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: fingerprint,
            state: RunLifecycleState::CompletedPendingAck,
            kind: RuntimeEventKind::AckRequired,
        };
        session
            .persist_runtime_event_with_work(
                RUNTIME_NAMESPACE,
                crate::RuntimeEventPersistence {
                    event: &event,
                    messages: &[],
                    recovery_action: None,
                    ack_required: true,
                    ecc: None,
                },
                &event_work,
            )
            .await
            .unwrap();
        services
            .checkpoint_manager()
            .save_for_request(
                &AgentCheckpoint {
                    tool_call: None,
                    skill_invocations: None,
                    version: AGENT_CHECKPOINT_VERSION,
                    trace_id: trace_id.to_string(),
                    user_message: "acknowledgment input".to_string(),
                    input_parts: Vec::new(),
                    messages: Vec::new(),
                    iteration: 1,
                    tool_calls_received: 0,
                    phase: AgentCheckpointPhase::Completed,
                    pending_tool_calls: Vec::new(),
                    final_response: Some("done".to_string()),
                    saved_at: chrono::Utc::now().to_rfc3339(),
                    estimated_tokens: 0,
                },
                &budget,
                None,
            )
            .await
            .unwrap();
        drop(event_work);
        drop(permit);
        run_id
    }

    async fn seed_managed_cancel_request(
        facade: &RuntimeFacade,
        services: &RuntimeServices,
        request_id: &str,
        trace_id: &str,
    ) -> String {
        let run_id = format!("agent:{trace_id}");
        let limits = facade.current_snapshot().config.runtime.resources.clone();
        let budget = TaskBudget::new(limits, Instant::now()).unwrap();
        let slots = AdmissionBudget::new(1, 0).unwrap();
        let permit = Arc::new(slots.try_enter().unwrap().start().await.unwrap());
        let lifetime: Arc<dyn Send + Sync> = permit.clone();
        budget.attach_work_lifetime(lifetime).unwrap();
        let checkpoint = budget.checkpoint().unwrap();
        let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        let fingerprint = facade.current_snapshot().fingerprint.clone();
        services
            .session_manager()
            .begin_request_with_task_budget(
                crate::RequestIdentity {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: "fault-thread",
                    request_id,
                    trace_id,
                    snapshot_fingerprint: &fingerprint,
                },
                "cancel input",
                "default-agent",
                &run_id,
                &AgentToolProfile::all(),
                &[],
                None,
                None,
                None,
                &checkpoint,
                budget,
                work,
            )
            .await
            .unwrap();
        drop(permit);
        run_id
    }

    #[tokio::test]
    async fn missing_original_budget_persists_context_recovery_without_provider_io() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, _directory, _, _, _) =
            test_managed_event_facade_with_calls(Some(Arc::clone(&calls))).await;
        let run_id = seed_managed_cancel_request(
            &facade,
            &services,
            "legacy-context",
            "legacy-context-trace",
        )
        .await;
        let mut record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
            .await
            .unwrap()
            .unwrap();
        // Exercise the decoded legacy row before the one-time format migration.
        record.budget = None;
        let result = facade.attach_durable_control(record, 0).await;
        assert!(
            matches!(result, Err(RuntimeFacadeError::Claw(ClawError::ContextRecoveryRequired { run_id: original, .. })) if original == run_id)
        );
        let snapshot = facade.get_run_snapshot(&run_id).await.unwrap();
        assert_eq!(snapshot.state, RunLifecycleState::RecoveryRequired);
        assert!(snapshot.recovery_required);
        assert_eq!(snapshot.pending_action, None);
        assert_eq!(snapshot.error.unwrap().code, "context_recovery_required");
        assert_eq!(calls.load(Ordering::Acquire), 0);
        assert!(facade.controls.read().await.is_empty());
        assert!(facade.acknowledge(&run_id).await.is_err());
        assert_eq!(
            facade.get_run_snapshot(&run_id).await.unwrap().state,
            RunLifecycleState::RecoveryRequired
        );
        services.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_cancel_abandoned_waiter_keeps_control_through_receipt() {
        use claw_api::storage_budget::StorageLimiter;
        use sqlx::Connection;

        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, directory, _entered, _release, limiter) =
            test_managed_event_facade_with_calls(Some(Arc::clone(&calls))).await;
        let run_id =
            seed_managed_cancel_request(&facade, &services, "cancel-owned", "cancel-owned-trace")
                .await;
        limiter.pause_receipt.store(true, Ordering::Release);
        let waiting = {
            let facade = Arc::clone(&facade);
            let run_id = run_id.clone();
            tokio::spawn(async move { facade.cancel(&run_id, "operator cancelled").await })
        };
        timeout(Duration::from_secs(10), limiter.receipt_entered.notified())
            .await
            .expect("the cancelled budget must commit before its receipt is paused");
        let control = facade.controls.read().await.get(&run_id).cloned().unwrap();
        let mut observer = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("memory.sqlite3")),
        )
        .await
        .unwrap();
        let budget_json: String = sqlx::query_scalar(
            "SELECT budget_json FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(RUNTIME_NAMESPACE)
        .bind("fault-thread")
        .bind("cancel-owned")
        .fetch_one(&mut observer)
        .await
        .unwrap();
        let budget: claw_api::budget::BudgetCheckpoint =
            serde_json::from_str(&budget_json).unwrap();
        assert!(budget.cancelled);
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(facade.diagnostic_slots.snapshot().active, 1);
        assert!(facade.pending_events.load(Ordering::Acquire) > 0);
        assert!(control.lifecycle_gate.try_lock().is_err());
        let tail = limiter
            .request_tail_status("cancel-owned-trace")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tail.in_flight.len(), 1);
        assert!(matches!(
            limiter.release_request_tail("cancel-owned-trace").await,
            Err(ClawError::Busy { .. })
        ));
        assert_eq!(calls.load(Ordering::Acquire), 0);

        limiter.receipt_release.notify_one();
        timeout(Duration::from_secs(10), async {
            while facade.pending_events.load(Ordering::Acquire) != 0
                || facade.diagnostic_slots.snapshot().active != 0
                || !control.worker_done_flag.load(Ordering::Acquire)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancellation and event receipts must release the control permit");
        let record = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, "fault-thread", "cancel-owned")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.lifecycle_state, RunLifecycleState::Cancelled);
        assert!(record.budget.unwrap().cancelled);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        let events = services
            .session_manager()
            .runtime_events_since(RUNTIME_NAMESPACE, "fault-thread", "cancel-owned", 0)
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.state == RunLifecycleState::Cancelled)
                .count(),
            1
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_ack_abandoned_waiter_keeps_control_and_locks_through_receipt() {
        use claw_api::storage_budget::StorageLimiter;

        let (facade, services, _directory, _entered, _release, limiter) =
            test_managed_event_facade().await;
        let run_id =
            seed_managed_ack_request(&facade, &services, "ack-owned", "ack-owned-trace").await;
        limiter.pause_receipt.store(true, Ordering::Release);
        let waiting = {
            let facade = Arc::clone(&facade);
            let run_id = run_id.clone();
            tokio::spawn(async move { facade.acknowledge(&run_id).await })
        };
        timeout(Duration::from_secs(10), limiter.receipt_entered.notified())
            .await
            .expect("the durable ACK must commit before its receipt is paused");
        assert_eq!(facade.diagnostic_slots.snapshot().active, 1);
        assert!(facade.pending_events.load(Ordering::Acquire) > 0);
        assert!(
            services
                .checkpoint_manager()
                .load("ack-owned-trace")
                .await
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            services.session_manager().try_ack_maintenance().await,
            Err(ClawError::Busy { .. })
        ));
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(facade.diagnostic_slots.snapshot().active, 1);
        limiter.receipt_release.notify_one();
        timeout(Duration::from_secs(10), async {
            loop {
                if facade.diagnostic_slots.snapshot().active == 0
                    && facade.pending_events.load(Ordering::Acquire) == 0
                    && limiter
                        .request_tail_status("ack-owned-trace")
                        .await
                        .unwrap()
                        .is_none()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the original ACK must finish and release its tail");
        assert!(
            services
                .checkpoint_manager()
                .load("ack-owned-trace")
                .await
                .unwrap()
                .is_none()
        );
        let record = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, "fault-thread", "ack-owned")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.lifecycle_state, RunLifecycleState::Completed);
        assert!(!record.ack_required);
        facade
            .acknowledge(&run_id)
            .await
            .expect("the completed ACK must be idempotent");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_ack_pending_without_original_tail_is_unavailable() {
        use claw_api::storage_budget::StorageLimiter;

        let (facade, services, _directory, _entered, _release, limiter) =
            test_managed_event_facade().await;
        let run_id =
            seed_managed_ack_request(&facade, &services, "ack-legacy", "ack-legacy-trace").await;
        limiter
            .release_request_tail("ack-legacy-trace")
            .await
            .unwrap();
        assert!(facade.acknowledge(&run_id).await.is_err());
        assert!(
            services
                .checkpoint_manager()
                .load("ack-legacy-trace")
                .await
                .unwrap()
                .is_some()
        );
        let record = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, "fault-thread", "ack-legacy")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.lifecycle_state,
            RunLifecycleState::CompletedPendingAck
        );
        assert!(record.ack_required);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_agent_waits_for_its_start_event_receipt() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, _directory, entered, release, limiter) =
            test_managed_event_facade_with_calls(Some(Arc::clone(&calls))).await;
        limiter.pause_receipt.store(true, Ordering::Release);
        let accepted = start_never_run(&facade).await;
        timeout(Duration::from_secs(10), limiter.receipt_entered.notified())
            .await
            .expect("the accepted event must commit before its receipt is paused");
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        timeout(Duration::from_secs(10), async {
            while control.event_tx.capacity() == EVENT_QUEUE_CAPACITY {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the same request's running event must be queued");
        assert_eq!(calls.load(Ordering::Acquire), 0);
        assert!(control.task_budget.as_ref().unwrap().active_work() > 0);

        limiter.receipt_release.notify_one();
        timeout(Duration::from_secs(10), entered.notified())
            .await
            .expect("the provider must start after both event receipts finish");
        assert_eq!(calls.load(Ordering::Acquire), 1);
        release.notify_one();
        timeout(Duration::from_secs(10), async {
            while !control.agent_done_flag.load(Ordering::Acquire)
                || facade.pending_events.load(Ordering::Acquire) != 0
                || facade.run_slots.snapshot().active != 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the agent and its events must finish");
        let events = services
            .session_manager()
            .runtime_events_since(
                RUNTIME_NAMESPACE,
                &accepted.thread_id,
                &accepted.request_id,
                0,
            )
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.state == RunLifecycleState::Running
                    && matches!(&event.kind, RuntimeEventKind::Accepted))
                .count(),
            1
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_messages_survive_agent_waiter_abort_until_receipt() {
        use claw_api::storage_budget::StorageLimiter;
        use sqlx::Connection;

        let (facade, services, directory, entered, release, limiter) =
            test_managed_event_facade().await;
        let accepted = start_never_run(&facade).await;
        if timeout(Duration::from_secs(10), entered.notified())
            .await
            .is_err()
        {
            let diagnostic = timeout(
                Duration::from_secs(3),
                services.session_manager().get_request(
                    RUNTIME_NAMESPACE,
                    &accepted.thread_id,
                    &accepted.request_id,
                ),
            )
            .await;
            let phase = *facade.phase.borrow();
            panic!("provider was not entered; phase={phase:?}, durable={diagnostic:?}");
        }
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        wait_for_pending_events(&facade, &control).await;
        let hook = services
            .session_manager()
            .test_pause_managed_messages_after_commit();
        release.notify_one();
        timeout(Duration::from_secs(10), hook.committed.notified())
            .await
            .expect("message transaction must commit before its receipt");

        let mut observer = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("memory.sqlite3")),
        )
        .await
        .unwrap();
        let saved: String = sqlx::query_scalar("SELECT messages FROM sessions WHERE id = ?")
            .bind(&accepted.thread_id)
            .fetch_one(&mut observer)
            .await
            .unwrap();
        let saved: Vec<Message> = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            saved
                .iter()
                .filter(|message| message.content == "released test provider".into())
                .count(),
            1
        );
        let handle = control
            .agent_abort
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        handle.abort();
        timeout(Duration::from_secs(10), async {
            while !handle.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the original agent task must actually stop");
        let budget = control.task_budget.as_ref().unwrap();
        assert!(budget.active_work() > 0);
        assert_eq!(facade.run_slots.snapshot().active, 1);
        assert!(control.lifecycle_gate.try_lock().is_err());
        assert!(facade.pending_events.load(Ordering::Acquire) > 0);
        let tail = limiter
            .request_tail_status(&accepted.trace_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tail.in_flight.len(), 1);
        assert!(matches!(
            limiter.release_request_tail(&accepted.trace_id).await,
            Err(ClawError::Busy { .. })
        ));

        hook.release.notify_one();
        timeout(Duration::from_secs(10), async {
            while !control.agent_done_flag.load(Ordering::Acquire)
                || budget.active_work() != 0
                || facade.pending_events.load(Ordering::Acquire) != 0
                || facade.run_slots.snapshot().active != 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("message receipt and terminal events must finish before releasing work");
        assert_eq!(facade.run_slots.snapshot().active, 0);
        assert_eq!(hook.commits.load(Ordering::Acquire), 1);
        let events = services
            .session_manager()
            .runtime_events_since(
                RUNTIME_NAMESPACE,
                &accepted.thread_id,
                &accepted.request_id,
                0,
            )
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.kind, RuntimeEventKind::Completed { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.kind, RuntimeEventKind::AckRequired))
                .count(),
            1
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(&event.kind, RuntimeEventKind::Failed { .. }))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_event_closed_send_retains_committed_work_until_receipt() {
        closed_send_retains_committed_work(false).await;
        closed_send_retains_committed_work(true).await;
    }

    async fn closed_send_retains_committed_work(projection: bool) {
        use sqlx::Connection;

        let (facade, services, directory, _entered, release, limiter) =
            test_managed_event_facade().await;
        limiter.pause_receipt.store(true, Ordering::Release);
        let accepted = start_never_run(&facade).await;
        timeout(Duration::from_secs(10), limiter.receipt_entered.notified())
            .await
            .expect("the event must commit before its receipt is paused");
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        let budget = control.task_budget.as_ref().unwrap().clone();
        let mut observer = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("memory.sqlite3")),
        )
        .await
        .unwrap();
        let (sequence,): (i64,) =
            sqlx::query_as("SELECT last_sequence FROM runtime_requests WHERE trace_id = ?")
                .bind(&accepted.trace_id)
                .fetch_one(&mut observer)
                .await
                .unwrap();
        assert_eq!(sequence, 1);
        assert!(control.lifecycle_gate.try_lock().is_err());
        assert!(facade.pending_events.load(Ordering::Acquire) > 0);
        assert_eq!(facade.run_slots.snapshot().active, 1);
        assert!(matches!(
            services
                .storage_limiter()
                .release_request_tail(&accepted.trace_id)
                .await,
            Err(ClawError::Busy { .. })
        ));

        let marker = Arc::new(EventWorkerMarkerHook {
            after_initial_drain: Notify::new(),
            release_after_initial_drain: Notify::new(),
        });
        *control.marker_test_hook.lock().unwrap() = Some(Arc::clone(&marker));
        facade.abort_event_worker(&control);
        timeout(
            Duration::from_secs(10),
            marker.after_initial_drain.notified(),
        )
        .await
        .expect("the closed receiver supervisor must reach the barrier");
        assert!(control.event_tx.is_closed());
        assert!(!control.send_event(PendingEvent {
            state: if projection {
                RunLifecycleState::Failed
            } else {
                RunLifecycleState::Running
            },
            kind: if projection {
                RuntimeEventKind::Failed {
                    error: RuntimeErrorInfo::from_error(&ClawError::Execution(
                        "closed queue".into(),
                    )),
                }
            } else {
                RuntimeEventKind::Accepted
            },
            ecc: None,
            action_id: None,
        }));
        let failed_marker = control
            .take_failure_marker()
            .expect("closed send records failure");
        assert!(failed_marker.1.is_some());
        if projection {
            let original = control
                .projection_admission
                .lock()
                .unwrap()
                .upgrade()
                .unwrap();
            assert!(
                matches!(&failed_marker.1, Some(EventPermit::Control(permit)) if Arc::ptr_eq(permit, &original))
            );
        }
        drop(failed_marker);
        let shutdown = timeout(
            Duration::from_secs(2),
            facade.shutdown_control_after_grace(&control, TokioInstant::now()),
        )
        .await
        .expect("the existing deadline must not be extended");
        assert!(shutdown.is_err());
        assert!(control.lifecycle_gate.try_lock().is_err());
        assert_eq!(facade.run_slots.snapshot().active, 1);

        budget.cancel();
        if let Some(cancel) = &control.provider_cancel {
            cancel.send_replace(true);
        }
        facade.abort_agent_worker(&control);
        marker.release_after_initial_drain.notify_one();
        limiter.receipt_release.notify_one();
        release.notify_one();
        timeout(Duration::from_secs(10), async {
            while !control.worker_done_flag.load(Ordering::Acquire)
                || !control.agent_done_flag.load(Ordering::Acquire)
                || budget.active_work() != 0
                || facade.pending_events.load(Ordering::Acquire) != 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("real event work and its receipt must finish before releasing the permit");
        assert_eq!(facade.run_slots.snapshot().active, 0);
        let (events,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(RUNTIME_NAMESPACE)
        .bind(&accepted.thread_id)
        .bind(&accepted.request_id)
        .fetch_one(&mut observer)
        .await
        .unwrap();
        assert_eq!(events, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_event_full_queue_drops_the_unwritten_work() {
        full_queue_drops_unwritten_work(false).await;
        full_queue_drops_unwritten_work(true).await;
    }

    async fn full_queue_drops_unwritten_work(projection: bool) {
        let (facade, _services, _directory, _entered, release, limiter) =
            test_managed_event_facade().await;
        limiter.pause_receipt.store(true, Ordering::Release);
        let accepted = start_never_run(&facade).await;
        timeout(Duration::from_secs(10), limiter.receipt_entered.notified())
            .await
            .expect("the event must hold the worker while its receipt is paused");
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        let budget = control.task_budget.as_ref().unwrap().clone();
        let mut filled = 0;
        loop {
            let queued = QueuedEvent {
                event: PendingEvent {
                    state: RunLifecycleState::Running,
                    kind: RuntimeEventKind::Accepted,
                    ecc: None,
                    action_id: None,
                },
                _pending: Arc::new(PendingEventGuard::new(
                    Arc::clone(&control.pending_events),
                    Arc::clone(&control.flush_notify),
                    1,
                )),
                work: None,
                completed: None,
            };
            match control.event_tx.try_send(queued) {
                Ok(()) => filled += 1,
                Err(mpsc::error::TrySendError::Full(queued)) => {
                    drop(queued);
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    panic!("event receiver closed before it was full")
                }
            }
        }
        assert!(filled > 0);
        assert_eq!(control.event_tx.capacity(), 0);
        assert!(!control.send_event(PendingEvent {
            state: if projection {
                RunLifecycleState::Failed
            } else {
                RunLifecycleState::Running
            },
            kind: if projection {
                RuntimeEventKind::Failed {
                    error: RuntimeErrorInfo::from_error(&ClawError::Execution("full queue".into())),
                }
            } else {
                RuntimeEventKind::Accepted
            },
            ecc: None,
            action_id: None,
        }));
        let failed_marker = control
            .take_failure_marker()
            .expect("full queue records failure");
        assert!(failed_marker.1.is_some());
        if projection {
            let original = control
                .projection_admission
                .lock()
                .unwrap()
                .upgrade()
                .unwrap();
            assert!(
                matches!(&failed_marker.1, Some(EventPermit::Control(permit)) if Arc::ptr_eq(permit, &original))
            );
        }
        drop(failed_marker);
        budget.cancel();
        if let Some(cancel) = &control.provider_cancel {
            cancel.send_replace(true);
        }
        let event_abort = control
            .event_abort
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        facade.abort_event_worker(&control);
        facade.abort_agent_worker(&control);
        timeout(Duration::from_secs(10), async {
            while !event_abort.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the event receiver must be dropped before its receipt is released");
        limiter.receipt_release.notify_one();
        release.notify_one();
        timeout(Duration::from_secs(10), async {
            while !control.worker_done_flag.load(Ordering::Acquire)
                || !control.agent_done_flag.load(Ordering::Acquire)
                || budget.active_work() != 0
                || facade.pending_events.load(Ordering::Acquire) != 0
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the full queue and detached write must release every work reservation");
        assert_eq!(facade.run_slots.snapshot().active, 0);
    }

    #[tokio::test]
    async fn admission_wakes_on_cancellation_and_quiesce_before_permit_handoff() {
        use std::future::Future;
        use std::task::{Context, Wake, Waker};

        struct Signal(AtomicBool);
        impl Wake for Signal {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }

        let (facade, _services, _directory) = test_facade().await;
        let lanes = AdmissionBudget::new(1, 1).unwrap();
        let limits = facade.current_snapshot().config.runtime.resources.clone();
        for cancel in [true, false] {
            let held = lanes.try_enter().unwrap().start().await.unwrap();
            let budget = TaskBudget::new(limits.clone(), Instant::now()).unwrap();
            let mut queued =
                Box::pin(facade.start_admitted_work(lanes.try_enter().unwrap(), &budget));
            let signal = Arc::new(Signal(AtomicBool::new(false)));
            let waker = Waker::from(Arc::clone(&signal));
            assert!(
                queued
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
            if cancel {
                budget.cancel();
            } else {
                quiesce_if_running(&facade.phase);
            }
            assert!(signal.0.load(Ordering::Acquire));
            // Race a newly assigned permit against the signal before the next poll.
            drop(held);
            let error = queued.now_or_never().unwrap().unwrap_err();
            if cancel {
                assert!(matches!(
                    error,
                    RuntimeFacadeError::Claw(ClawError::Execution(_))
                ));
            } else {
                assert!(matches!(
                    error,
                    RuntimeFacadeError::NotAccepting(LifecyclePhase::Quiescing)
                ));
            }
            assert_eq!(lanes.snapshot().active, 0);
            assert_eq!(lanes.snapshot().waiting, 0);
        }
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn queued_admission_expires_before_recovery_time_without_releasing_real_work() {
        let (facade, _services, _directory) = test_facade().await;
        let lanes = AdmissionBudget::new(1, 1).unwrap();
        let held = lanes.try_enter().unwrap().start().await.unwrap();
        let mut limits = facade.current_snapshot().config.runtime.resources.clone();
        limits.run.max_duration_ms = limits.recovery_reserved_ms + 50;
        let budget = TaskBudget::new(limits, Instant::now()).unwrap();
        let queued = facade.start_admitted_work(lanes.try_enter().unwrap(), &budget);
        let error = timeout(Duration::from_secs(2), queued)
            .await
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error,
            RuntimeFacadeError::Claw(ClawError::Execution(_))
        ));
        assert!(budget.remaining(BudgetPhase::Ordinary).is_zero());
        assert!(!budget.remaining(BudgetPhase::Recovery).is_zero());
        assert_eq!(lanes.snapshot().active, 1);
        assert_eq!(lanes.snapshot().waiting, 0);
        drop(held);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_admission_does_not_wait_for_the_startup_writer() {
        let (facade, _services, _directory) = test_facade().await;
        let request = CommandRequest {
            thread_id: "fault-thread".into(),
            request_id: "cancel-before-reservation".into(),
            user_message: "blocked before reservation".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            skill_invocations: None,
            input_parts: Vec::new(),
        };
        let limits = facade.current_snapshot().config.runtime.resources.clone();
        let budget = TaskBudget::new(limits, Instant::now()).unwrap();
        let writer = facade.run_admission_gate.write().await;
        let mut start = std::pin::pin!(facade.start_in_mode(
            request,
            budget.clone(),
            None,
            RunAdmission::Ordinary,
        ));
        assert!(futures::poll!(&mut start).is_pending());
        budget.cancel();
        let failure = timeout(WORKER_STOP_TIMEOUT, start)
            .await
            .unwrap()
            .unwrap_err();
        assert!(failure.request_not_admitted);
        assert!(matches!(
            failure.error,
            RuntimeFacadeError::Claw(ClawError::Execution(_))
        ));
        assert_eq!(facade.run_slots.snapshot().active, 0);
        assert_eq!(facade.run_slots.snapshot().waiting, 0);
        drop(writer);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn queued_admission_releases_the_reader_without_claiming_a_request() {
        let (facade, services, _directory) = test_facade().await;
        let held: Vec<_> = (0..facade.run_capacity)
            .map(|_| facade.run_slots.try_enter().unwrap())
            .collect();
        for cancel in [true, false] {
            let request = CommandRequest {
                thread_id: "fault-thread".into(),
                request_id: format!("queued-cancel-{cancel}"),
                user_message: "blocked before claim".into(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                skill_invocations: None,
                input_parts: Vec::new(),
            };
            let limits = facade.current_snapshot().config.runtime.resources.clone();
            let budget = TaskBudget::new(limits, Instant::now()).unwrap();
            let mut start =
                std::pin::pin!(facade.start_with_budget(request.clone(), budget.clone()));
            assert!(futures::poll!(&mut start).is_pending());
            timeout(WORKER_STOP_TIMEOUT, async {
                while facade.phase.receiver_count() == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let mut shutdown = std::pin::pin!(facade.shutdown());
            if cancel {
                budget.cancel();
            } else {
                assert!(futures::poll!(&mut shutdown).is_pending());
            }
            let error = timeout(WORKER_STOP_TIMEOUT, start)
                .await
                .unwrap()
                .unwrap_err();
            if cancel {
                assert!(matches!(
                    error,
                    RuntimeFacadeError::Claw(ClawError::Execution(_))
                ));
            } else {
                assert!(matches!(
                    error,
                    RuntimeFacadeError::NotAccepting(LifecyclePhase::Quiescing)
                ));
            }
            assert_eq!(facade.run_slots.snapshot().active, held.len());
            assert_eq!(facade.run_slots.snapshot().waiting, 0);
            assert!(
                services
                    .session_manager()
                    .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        drop(held);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_rejects_new_requests_before_reserving_a_slot() {
        let (facade, services, _directory) = test_facade().await;
        let hook = Arc::new(ShutdownSnapshotHook {
            reached: Notify::new(),
            release: Notify::new(),
            terminal_waiting: Notify::new(),
            pause_terminal: false,
        });
        *facade.shutdown_snapshot_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let shutting = Arc::clone(&facade);
        let shutdown = tokio::spawn(async move { shutting.shutdown().await });
        timeout(WORKER_STOP_TIMEOUT, hook.reached.notified())
            .await
            .unwrap();
        let request = CommandRequest {
            thread_id: "fault-thread".into(),
            request_id: "during-shutdown".into(),
            user_message: "arrived during shutdown".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            skill_invocations: None,
            input_parts: Vec::new(),
        };
        let result = facade.start_with_admission(request.clone());
        tokio::pin!(result);
        let std::task::Poll::Ready(Err(failure)) = futures::poll!(&mut result) else {
            panic!("admission waited behind the shutdown writer");
        };
        assert!(failure.request_not_admitted);
        assert!(matches!(
            failure.error,
            RuntimeFacadeError::NotAccepting(LifecyclePhase::Quiescing)
        ));
        assert_eq!(facade.run_slots.snapshot().active, 0);
        assert!(
            services
                .session_manager()
                .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
                .await
                .unwrap()
                .is_none()
        );
        hook.release.notify_one();
        shutdown.await.unwrap().unwrap();
        let closed = std::pin::pin!(facade.start_with_admission(request));
        let std::task::Poll::Ready(Err(failure)) = futures::poll!(closed) else {
            panic!("admission spawned a worker after shutdown");
        };
        assert!(failure.request_not_admitted);
        assert!(matches!(
            failure.error,
            RuntimeFacadeError::NotAccepting(LifecyclePhase::Closed)
        ));
        assert_eq!(facade.run_slots.snapshot().active, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registered_initialize_is_drained_before_shutdown_finishes() {
        let (facade, _services, _directory) = test_facade().await;
        let registration = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&registration));
        let initializing = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.initialize().await })
        };
        timeout(Duration::from_secs(5), registration.reached.notified())
            .await
            .expect("initialize must register before touching the database");
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 1);
        *facade.registration_hook.lock().unwrap() = None;

        let snapshot = Arc::new(ShutdownSnapshotHook {
            reached: Notify::new(),
            release: Notify::new(),
            terminal_waiting: Notify::new(),
            pause_terminal: false,
        });
        *facade.shutdown_snapshot_hook.lock().unwrap() = Some(Arc::clone(&snapshot));
        let shutdown = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.shutdown().await })
        };
        timeout(Duration::from_secs(5), snapshot.reached.notified())
            .await
            .expect("shutdown must acquire the admission lock");
        snapshot.release.notify_one();
        timeout(Duration::from_secs(5), async {
            loop {
                if *facade.phase.borrow() == LifecyclePhase::Draining {
                    break;
                }
                assert!(
                    !shutdown.is_finished(),
                    "shutdown passed the registered call"
                );
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("shutdown should begin draining");
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 1);
        assert!(!shutdown.is_finished());

        registration.release.notify_one();
        timeout(Duration::from_secs(10), initializing)
            .await
            .expect("initialize should finish")
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(10), shutdown)
            .await
            .expect("shutdown should finish after initialize")
            .unwrap()
            .unwrap();
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn retention_callers_reject_shutdown_but_acknowledge_in_quiescing() {
        let (facade, services, _directory) = test_facade().await;
        let session = services.session_manager();
        session
            .test_permitted_claim(
                crate::RequestIdentity {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: "fault-thread",
                    request_id: "quiescing-request",
                    trace_id: "quiescing-trace",
                    snapshot_fingerprint: "snapshot",
                },
                "request",
                "default-agent",
                "quiescing-run",
                &AgentToolProfile::all(),
                None,
                facade.current_snapshot().config.runtime.resources.clone(),
            )
            .await
            .unwrap();
        session
            .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: "fault-thread",
                request_id: "quiescing-request",
                lifecycle_state: RunLifecycleState::CompletedPendingAck,
                sequence: 1,
                messages: &[],
                ack_required: true,
                recovery_action: None,
            })
            .await
            .unwrap();

        let registration = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&registration));
        for phase in [
            LifecyclePhase::Draining,
            LifecyclePhase::Flushing,
            LifecyclePhase::Closed,
        ] {
            facade.phase.send_replace(phase);
            let pending = facade.pending_events.load(Ordering::Acquire);
            let deleted = facade.retention_deleted_count();
            assert!(matches!(
                timeout(Duration::from_secs(5), facade.initialize()).await,
                Ok(Err(RuntimeFacadeError::NotAccepting(actual))) if actual == phase
            ));
            assert!(matches!(
                timeout(Duration::from_secs(5), facade.acknowledge("quiescing-run")).await,
                Ok(Err(RuntimeFacadeError::NotAccepting(actual))) if actual == phase
            ));
            assert!(registration.reached.notified().now_or_never().is_none());
            assert_eq!(facade.pending_events.load(Ordering::Acquire), pending);
            assert_eq!(facade.retention_deleted_count(), deleted);
        }

        *facade.registration_hook.lock().unwrap() = None;
        facade.phase.send_replace(LifecyclePhase::Quiescing);
        facade.acknowledge("quiescing-run").await.unwrap();
        let record = session
            .get_request_by_run(RUNTIME_NAMESPACE, "quiescing-run")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.lifecycle_state, RunLifecycleState::Completed);
        assert!(!record.ack_required);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
        facade.shutdown().await.unwrap();
    }

    /// 2026-11-15 pairing round1 pinning test: the 5-second periodic
    /// maintenance thread and a probe-style ack loop fight for the single-slot
    /// maintenance gate (both `MaintenanceGate` instances lock the same
    /// checkpoint database file, so the gate is one slot process-wide). An
    /// active background `maintenance_once` loop holds the gate exactly like
    /// the experiment's unconditional holder, so the ack path hits the gate
    /// repeatedly and its Busy must be absorbed by the bounded retry — never
    /// reach the caller. Every record must settle consistently with its
    /// durable ledger cursor and no side effect may double.
    ///
    /// Layout note: the test runs 10 phases of 100 records+acks over 10 fresh
    /// runtimes. One full claim→ack cycle commits ~100 KiB of session WAL
    /// frames and the shared WAL ceiling is validated against the 32 MiB
    /// default, so 1000 production claim→ack cycles on ONE runtime exhaust
    /// that ceiling mid-run (measured: ResourceLimit at ack ~370-471) and no
    /// external checkpoint can reclaim it reliably because runtime
    /// transactions hold the WAL busy. Ten short-lived runtimes keep each
    /// phase's 100 cycles far inside the ceiling, and every phase still runs a
    /// fresh maintenance-active runtime against which the bounded retry must
    /// win the gate back. The retention cap stays above the phase's ledger on
    /// purpose: with a cap below the row count every acked record becomes a
    /// graph-GC candidate whose sweeps hold the gate longer than the 500 ms
    /// retry window, and that Busy legitimately exhausts the bounded retry
    /// (the fix's contract only absorbs transient occupations).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn managed_ack_bounded_retry_absorbs_maintenance_gate_busy_over_thousand_acks() {
        let started = std::time::Instant::now();
        const PHASES: usize = 10;
        const PER_PHASE: usize = 100;
        let mut busy_to_caller: Vec<String> = Vec::new();
        let mut consistent = 0usize;
        let mut swept = 0usize;
        let mut loader_attempts_total = 0u64;
        let mut loader_busy_total = 0u64;
        let mut loader_failures_total = 0u64;
        let mut periodic_attempts_total = 0u64;
        let mut periodic_busy_total = 0u64;
        let mut periodic_completed_total = 0u64;
        let mut removed_requests_total = 0u64;

        for phase in 0..PHASES {
            let directory = tempfile::tempdir().expect("test runtime directory should be created");
            let root = directory.path().to_path_buf();
            let mut config = Config::default();
            config.workspace.root = root.clone();
            config.workspace.logs_dir = root.join("logs");
            config.workspace.memory_dir = root.join("runtime");
            config.workspace.temp_dir = root.join("tmp");
            config.memory.path = root.join("memory.sqlite3");
            config.agent.stream = false;
            // Retention cap above the phase's ledger: every maintenance tick
            // still takes the shared gate, while the graph-GC candidate pool
            // stays empty (see the layout note above).
            config.runtime.max_terminal_requests = 2048;

            let services = Arc::new(
                RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
                    .await
                    .expect("shared runtime should start"),
            );
            assert!(
                services.session_manager().managed_wal_enabled(),
                "the shared runtime must start with the managed WAL path enabled"
            );
            let provider: Arc<dyn Provider> = Arc::new(NeverProvider {
                chat_entered: None,
                chat_release: None,
                calls: None,
            });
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
            facade.initialize().await.expect("facade should initialize");
            services
                .session_manager()
                .ensure_session("fault-thread", "Fault injection")
                .await
                .expect("test session should exist");

            // Concurrent maintenance load: the facade's own 5-second worker
            // plus a background `maintenance_once` loop — the same
            // unconditional gate holder the pairing round1 experiment
            // observed. The 700 ms cadence keeps each occupation short
            // relative to the retry window, so the bounded retry can win the
            // slot back between sweeps.
            let loader_stop = Arc::new(tokio::sync::Notify::new());
            let loader_busy = Arc::new(AtomicU64::new(0));
            let loader_attempts = Arc::new(AtomicU64::new(0));
            let loader_failures = Arc::new(AtomicU64::new(0));
            let loader = {
                let services = Arc::clone(&services);
                let stop = Arc::clone(&loader_stop);
                let busy = Arc::clone(&loader_busy);
                let attempts = Arc::clone(&loader_attempts);
                let failures = Arc::clone(&loader_failures);
                tokio::spawn(async move {
                    loop {
                        attempts.fetch_add(1, Ordering::AcqRel);
                        match services.maintenance_once().await {
                            Ok(report) => {
                                if report.busy {
                                    busy.fetch_add(1, Ordering::AcqRel);
                                }
                            }
                            Err(_) => {
                                failures.fetch_add(1, Ordering::AcqRel);
                            }
                        }
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_millis(700)) => {}
                            () = stop.notified() => break,
                        }
                    }
                })
            };

            let resources = facade.current_snapshot().config.runtime.resources.clone();
            // Waves inside the phase keep live WAL reservations bounded: each
            // pending-ack claim holds a ~330 KiB WAL tail until its ack
            // releases it, and the shared soft budget is 32 MiB.
            const WAVES_PER_PHASE: usize = 10;
            const PER_WAVE: usize = 10;
            for wave in 0..WAVES_PER_PHASE {
                for index in 0..PER_WAVE {
                    let n = phase * PER_PHASE + wave * PER_WAVE + index;
                    let run_id = format!("p0-ack-run-{n}");
                    let request_id = format!("p0-ack-request-{n}");
                    let trace_id = format!("p0-ack-trace-{n}");
                    services
                        .session_manager()
                        .test_permitted_claim(
                            crate::RequestIdentity {
                                namespace: RUNTIME_NAMESPACE,
                                thread_id: "fault-thread",
                                request_id: &request_id,
                                trace_id: &trace_id,
                                snapshot_fingerprint: "snapshot",
                            },
                            "request",
                            "default-agent",
                            &run_id,
                            &AgentToolProfile::all(),
                            None,
                            resources.clone(),
                        )
                        .await
                        .expect("claim should succeed");
                    let durable = services
                        .session_manager()
                        .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                            namespace: RUNTIME_NAMESPACE,
                            thread_id: "fault-thread",
                            request_id: &request_id,
                            lifecycle_state: RunLifecycleState::CompletedPendingAck,
                            sequence: 1,
                            messages: &[],
                            ack_required: true,
                            recovery_action: None,
                        })
                        .await
                        .expect("pending-ack lifecycle should succeed");
                    assert_eq!(durable.last_sequence, 1);
                    assert_eq!(durable.trace_id, trace_id);
                }
                for index in 0..PER_WAVE {
                    let n = phase * PER_PHASE + wave * PER_WAVE + index;
                    let run_id = format!("p0-ack-run-{n}");
                    let trace_id = format!("p0-ack-trace-{n}");
                    match facade.acknowledge(&run_id).await {
                        Ok(()) => {}
                        Err(RuntimeFacadeError::Claw(ClawError::Busy { scope, .. })) => {
                            busy_to_caller.push(format!("{run_id}: {scope}"));
                            continue;
                        }
                        Err(error) => {
                            panic!("ack {run_id} failed with an unexpected error: {error}");
                        }
                    }
                    // Record-cursor consistency: the ledger row is Completed at
                    // the acknowledged cursor, or retention already removed the
                    // row without leaking its tail — never a half-acknowledged
                    // state.
                    let record = services
                        .session_manager()
                        .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
                        .await
                        .expect("record lookup should succeed");
                    let tail = services
                        .session_manager()
                        .has_request_tail(&trace_id)
                        .await
                        .expect("tail lookup should succeed");
                    match record {
                        Some(record) => {
                            assert_eq!(
                                record.lifecycle_state,
                                RunLifecycleState::Completed,
                                "run {run_id} must be Completed after a successful ack"
                            );
                            assert!(
                                !record.ack_required,
                                "run {run_id} must not require ack after a successful ack"
                            );
                            assert!(record.recovery_action.is_none());
                            assert_eq!(
                                record.last_sequence, 1,
                                "run {run_id} must keep its acknowledged cursor"
                            );
                            assert!(!tail, "run {run_id} must release its WAL tail exactly once");
                            consistent += 1;
                        }
                        None => {
                            assert!(
                                !tail,
                                "run {run_id} was swept but its WAL tail is still allocated"
                            );
                            swept += 1;
                        }
                    }
                }
            }

            loader_stop.notify_one();
            loader.await.expect("maintenance loader should stop");
            let status = facade.maintenance_status();
            loader_attempts_total += loader_attempts.load(Ordering::Acquire);
            loader_busy_total += loader_busy.load(Ordering::Acquire);
            loader_failures_total += loader_failures.load(Ordering::Acquire);
            periodic_attempts_total += status.attempts;
            periodic_busy_total += status.busy;
            periodic_completed_total += status.completed;
            removed_requests_total += status.removed_requests;
            facade.shutdown().await.unwrap();
        }

        assert!(
            busy_to_caller.is_empty(),
            "Busy reached the caller {} times: {:?}",
            busy_to_caller.len(),
            busy_to_caller
        );
        assert_eq!(
            consistent + swept,
            PHASES * PER_PHASE,
            "every record must settle consistently or be fully swept"
        );
        assert!(
            loader_busy_total > 0,
            "the maintenance loader must have lost the gate race at least once \
             (attempts={} failures={} periodic_attempts={} periodic_busy={})",
            loader_attempts_total,
            loader_failures_total,
            periodic_attempts_total,
            periodic_busy_total,
        );
        println!(
            "thousand-ack competition: elapsed={elapsed:?} acks={acks} consistent={consistent} \
             swept={swept} loader_attempts={loader_attempts} loader_busy={loader_busy} \
             loader_failures={loader_failures} periodic_attempts={periodic_attempts} \
             periodic_busy={periodic_busy} periodic_completed={periodic_completed} \
             removed_requests={removed_requests}",
            elapsed = started.elapsed(),
            acks = PHASES * PER_PHASE,
            loader_attempts = loader_attempts_total,
            loader_busy = loader_busy_total,
            loader_failures = loader_failures_total,
            periodic_attempts = periodic_attempts_total,
            periodic_busy = periodic_busy_total,
            periodic_completed = periodic_completed_total,
            removed_requests = removed_requests_total,
        );
    }

    /// 失权负例（2026-11-16 核实轮）：卡死 agent 的恢复不得产生任何副作用。
    /// 构造：parked provider 的运行 + BlockBeforeSql 停摆（armed 期间事件与生命周期
    /// 写入一律停摆而不是完成）+ 控制块摘除（事件 worker 停止、控制块离开
    /// facade.controls）+ provider 释放（恢复）。现有 fencing 依据（本轮代码核实，
    /// 不加生产代码）：
    /// - 事件持久化：事件 worker 由 RunControl 持有，EventReceiver::drop 关闭通道，
    ///   摘除后的 send_event 失败 → agent_compensation_failed 置位 + phase 转入
    ///   Quiescing（不静默成功）；生命周期写入另受 last_sequence 游标与终态守卫
    ///   （session.rs:3258 的 `last_sequence < ?` 与终态分支）。
    /// - 新租约：RunControl._lease 是该 run 唯一的 RuntimeLease，随控制块 Arc 归零
    ///   释放（RuntimeLease::drop → active_leases 递减，controller.rs:185-194），
    ///   恢复路径没有任何租约再获取点。
    /// - 到守护 RPC：microduck agent 通道租约由 daemon 侧校验（claw-device-bridge
    ///   microduck_agent.rs:69-76 的 Lease{session,lease,expires_ms} 与 acquire）；
    ///   robot_control 命令携带 lease_epoch，旧纪元被 daemon 侧拒绝
    ///   （claw-device-bridge robot.rs:1352，新纪元在 :1176 递增）。两者位于
    ///   claw-device-bridge 且其桩件要求 unix+robot，不在本 crate 的 Windows
    ///   测试面；本负例以 provider 调用计数钉住 runtime 侧副作用面。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stuck_agent_recovery_after_control_removal_has_zero_side_effects() {
        let (facade, services, _directory, control, chat_release, calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let before = durable_record(&services, &run_id);
        assert!(
            facade.controller.active_lease_count() >= 1,
            "the parked run holds its lease"
        );

        // BlockBeforeSql 停摆：armed 期间任何事件/生命周期写入都会停摆，
        // 不可能在不被观察的情况下完成。
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();

        // 控制块摘除：先停事件 worker（agent 仍停在 provider 内，正是"卡死
        // agent"的形态），再把控制块从 facade 摘除。不用
        // stop_control_worker_and_wait——它会中止 agent worker，而本场景需要
        // agent 在摘除后自行恢复。
        assert!(
            facade
                .stop_event_worker_until(&control, TokioInstant::now() + WORKER_STOP_TIMEOUT)
                .await,
            "the idle event worker must stop cleanly before removal"
        );
        drop(facade.controls.write().await.remove(&run_id));
        assert!(
            facade.controls.read().await.get(&run_id).is_none(),
            "the injected missing-control fault must remove the control"
        );
        let after_removal = durable_record(&services, &run_id);
        assert_eq!(after_removal.last_sequence, before.last_sequence);
        assert_eq!(after_removal.lifecycle_state, before.lifecycle_state);

        // 释放 provider：卡死的 agent 在控制块已摘除的情况下恢复。
        chat_release.notify_one();
        timeout(Duration::from_secs(15), async {
            while !control.agent_done_flag.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the recovered agent worker must settle after the provider returns");

        // 断言一：零事件落库 —— 记录与摘除前完全一致（无生命周期推进、无
        // sequence 前进、无 ack/recovery 状态变化、无会话消息写入）。恢复的
        // agent 连自己的会话消息都没有落库：完成路径的恢复预算与终端交接在
        // 失守后走 fail-closed，没有任何持久化写入发生。
        eprintln!(
            "stuck-agent recovery observation: messages_before={} messages_after={} state={:?} seq={}",
            before.messages.len(),
            durable_record(&services, &run_id).messages.len(),
            durable_record(&services, &run_id).lifecycle_state,
            durable_record(&services, &run_id).last_sequence,
        );
        let after_recovery = durable_record(&services, &run_id);
        assert_eq!(after_recovery.last_sequence, before.last_sequence);
        assert_eq!(after_recovery.lifecycle_state, before.lifecycle_state);
        assert_eq!(after_recovery.ack_required, before.ack_required);
        assert_eq!(after_recovery.recovery_action, before.recovery_action);
        assert_eq!(
            after_recovery.messages, before.messages,
            "the recovered agent must not persist its conversation after the control block is gone"
        );
        // 断言三：零 RPC 副作用 —— provider 恰好一次调用（parked 的那次），
        // 恢复后的 agent 没有重入 provider。
        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "the recovered agent must not re-enter the provider"
        );
        // 失守的终点交接必须 fail-closed：补偿失败旗标置位、runtime 进入 Quiescing。
        assert!(
            control.agent_compensation_failed.load(Ordering::Acquire),
            "the failed terminal hand-off must latch the compensation-failure flag"
        );
        assert_eq!(
            *facade.phase.borrow(),
            LifecyclePhase::Quiescing,
            "a failed terminal hand-off must quiesce instead of faking success"
        );

        // 解除停摆后复核：没有任何被停摆的写入在解除后补交。
        faults.release();
        let after_release = durable_record(&services, &run_id);
        assert_eq!(after_release.last_sequence, before.last_sequence);
        assert_eq!(after_release.lifecycle_state, before.lifecycle_state);
        assert_eq!(after_release.messages, before.messages);
        assert_eq!(calls.load(Ordering::Acquire), 1);

        // 断言二：零新租约 —— 测试放掉控制 Arc 后租约计数归零，且控制块不会
        // 重新出现（恢复路径没有租约再获取点）。
        drop(control);
        assert_eq!(
            facade.controller.active_lease_count(),
            0,
            "the removed control's lease must be released exactly once and never re-acquired"
        );
        assert!(facade.controls.read().await.get(&run_id).is_none());
        facade.shutdown().await.unwrap();
    }

    /// A failed terminal revokes execution while the original provider work still owns its lease.
    /// The supervisor retires the control only after that work settles; late results cannot commit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failure_terminal_removal_revokes_executor_commit_authority() {
        let (facade, services, _directory, control, chat_release, calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let thread_id = control.request.thread_id.clone();
        let request_id = control.request.request_id.clone();
        let budget = control
            .task_budget
            .as_ref()
            .expect("run budget should exist")
            .clone();
        let mut cancellation = control
            .provider_cancel
            .as_ref()
            .expect("provider cancel signal should exist")
            .subscribe();
        assert!(!budget.is_cancelled(), "the parked run holds ordinary work");
        assert!(!*cancellation.borrow_and_update());
        assert!(
            facade.controller.active_lease_count() >= 1,
            "the parked run holds its lease"
        );

        // Fail during an ordinary SQL write while original provider work is still pending.
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .expect("the bounded fault script should be accepted");
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(escalated_cycle(&control)),
            },
            ecc: None,
            action_id: None,
        }));
        timeout(Duration::from_secs(5), faults.wait_until_blocked())
            .await
            .expect("the earlier event must block before its SQL write");
        control.fail_event_stream("test event stream failure", None);
        faults.release();
        let settled = timeout(Duration::from_secs(15), async {
            loop {
                let record = services
                    .session_manager()
                    .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
                    .await
                    .expect("the durable request should stay readable")
                    .expect("the durable request should exist");
                if record.lifecycle_state == RunLifecycleState::Failed {
                    return record;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the failed terminal must be durably committed");

        // Revocation precedes retirement; held work must retain the original control.
        let revoked = timeout(Duration::from_secs(5), async {
            loop {
                if budget.is_cancelled() && *cancellation.borrow_and_update() {
                    return true;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        if revoked.is_err() {
            let events = services
                .session_manager()
                .runtime_events_since(RUNTIME_NAMESPACE, &thread_id, &request_id, 0)
                .await
                .unwrap_or_default();
            for event in &events {
                eprintln!(
                    "DIAG-REVOKE event seq={} state={:?} kind={:?}",
                    event.sequence, event.state, event.kind
                );
            }
            eprintln!(
                "DIAG-REVOKE control_present={} failure_pending={} worker_stop={} event_failed={} agent_done={} budget_cancelled={} in_map={}",
                facade.controls.read().await.contains_key(&run_id),
                control.failure_pending.load(Ordering::Acquire),
                control.worker_stop.load(Ordering::Acquire),
                control.event_failed.load(Ordering::Acquire),
                control.agent_done_flag.load(Ordering::Acquire),
                budget.is_cancelled(),
                control
                    .task_budget
                    .as_ref()
                    .is_some_and(|b| b.is_cancelled()),
            );
        }
        assert!(
            revoked.is_ok(),
            "the failure terminal removal must revoke the task budget and fire the provider cancel signal like the cancel path"
        );
        assert!(
            !control.cancelled.load(Ordering::Acquire),
            "a failed run must not masquerade as a user cancellation"
        );

        assert!(
            facade.controls.read().await.contains_key(&run_id) && budget.active_work() > 0,
            "the failed run must retain its control while original provider work is unsettled"
        );

        // 放行停靠的 provider：被失权的旧执行者不得再提交任何东西。
        chat_release.notify_one();
        timeout(Duration::from_secs(15), async {
            while !control.agent_done_flag.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the revoked agent must settle after its provider is released");
        timeout(Duration::from_secs(15), async {
            while budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the detached provider worker must release its work permit");

        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "the revoked agent must not re-enter the provider"
        );

        // 终态冻结：账本不因旧执行者的恢复而前进，也没有第二个终态。
        let after = durable_record(&services, &run_id);
        assert_eq!(after.lifecycle_state, RunLifecycleState::Failed);
        assert_eq!(
            after.last_sequence, settled.last_sequence,
            "the revoked agent must not advance the durable sequence"
        );
        assert_eq!(
            after.messages, settled.messages,
            "the revoked agent must not persist conversation onto the failed terminal"
        );
        assert!(!after.ack_required);
        assert!(after.recovery_action.is_none());
        let events = services
            .session_manager()
            .runtime_events_since(RUNTIME_NAMESPACE, &thread_id, &request_id, 0)
            .await
            .expect("durable runtime events must stay readable");
        assert_eq!(
            events
                .iter()
                .filter(|event| event.state.is_terminal())
                .count(),
            1,
            "exactly one persisted terminal state is allowed: {events:?}"
        );
        assert!(
            events
                .iter()
                .all(|event| event.state != RunLifecycleState::Cancelled
                    && event.state != RunLifecycleState::Completed
                    && event.state != RunLifecycleState::CompletedPendingAck),
            "a failed run must not carry a competing terminal projection: {events:?}"
        );

        timeout(Duration::from_secs(15), async {
            while facade.controls.read().await.contains_key(&run_id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the supervisor must retire the original control after work settles");
        // 租约恰好释放一次，控制块不会重现。
        drop(control);
        assert_eq!(
            facade.controller.active_lease_count(),
            0,
            "the removed control's lease must be released exactly once"
        );
        assert!(facade.controls.read().await.get(&run_id).is_none());
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn idle_event_stream_failure_revokes_before_original_work_settles() {
        let (facade, services, _directory, control, chat_release, calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let budget = control.task_budget.as_ref().unwrap().clone();
        let mut cancellation = control.provider_cancel.as_ref().unwrap().subscribe();
        assert_eq!(control.pending_events.load(Ordering::Acquire), 0);
        // No unrelated event should be needed to consume this idle stream failure.
        tokio::task::yield_now().await;
        control.fail_event_stream("idle event stream failure", None);
        let failed = timeout(Duration::from_secs(5), async {
            loop {
                let record = services
                    .session_manager()
                    .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
                    .await
                    .unwrap()
                    .unwrap();
                if record.lifecycle_state == RunLifecycleState::Failed
                    && budget.is_cancelled()
                    && *cancellation.borrow_and_update()
                {
                    return record;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        let retained =
            facade.controls.read().await.contains_key(&run_id) && budget.active_work() > 0;
        let user_cancelled = control.cancelled.load(Ordering::Acquire);
        // Release and drain even when the idle-wakeup assertion is red.
        chat_release.notify_one();
        let settled = timeout(Duration::from_secs(15), async {
            while budget.active_work() != 0 || !control.agent_done_flag.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let after = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
            .await;
        drop(control);
        let shutdown = facade.shutdown().await;
        let failed =
            failed.expect("an idle event worker must consume the failure and revoke execution");
        assert!(
            retained,
            "unfinished provider work must retain its original control"
        );
        assert!(
            !user_cancelled,
            "event failure must not become a user cancellation"
        );
        assert!(settled.is_ok(), "released provider work must settle");
        let after = after.unwrap().unwrap();
        assert_eq!(after.lifecycle_state, RunLifecycleState::Failed);
        assert_eq!(after.last_sequence, failed.last_sequence);
        assert_eq!(after.messages, failed.messages);
        assert_eq!(calls.load(Ordering::Acquire), 1);
        shutdown.unwrap();
        assert_eq!(facade.controller.active_lease_count(), 0);
        assert!(!facade.controls.read().await.contains_key(&run_id));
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

    async fn release_test_provider(control: &RunControl, chat_release: &Notify, was_parked: bool) {
        if let Some(cancel) = &control.provider_cancel {
            cancel.send_replace(true);
        }
        timeout(Duration::from_secs(10), async {
            while !control.agent_done_flag.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the agent must stop waiting before its provider is released");
        let budget = control
            .task_budget
            .as_ref()
            .expect("run budget should exist");
        if was_parked {
            assert!(budget.active_work() > 0, "the provider is still running");
        }
        chat_release.notify_one();
        timeout(Duration::from_secs(10), async {
            while budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the real provider worker must finish before its permit is released");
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
            ACCT[5].load(Ordering::Acquire),
            ACCT[6].load(Ordering::Acquire),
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
                skill_invocations: None,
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

    #[tokio::test]
    async fn task_version_advances_only_for_a_created_request() {
        let (facade, services, _directory) = test_facade().await;
        let request = claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "fault-thread".into(),
            request_id: "request-version-rejected".into(),
            user_message: "exercise request versions".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        };
        let before = facade.task_versions.current(&request.thread_id);
        let rejected = facade
            .start_tool(
                request.clone(),
                claw_api::ToolCall {
                    id: "unknown-tool-call".into(),
                    function: claw_api::FunctionCall {
                        name: "unknown-tool".into(),
                        arguments: "{}".into(),
                    },
                },
            )
            .await;
        let after_rejection = facade.task_versions.current(&request.thread_id);
        let rejected_record = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
            .await
            .unwrap();
        let mut accepted_request = request;
        accepted_request.request_id = "request-version-created".into();
        let accepted = facade.start(accepted_request.clone()).await.unwrap();
        let after_creation = facade.task_versions.current(&accepted_request.thread_id);
        let replay = facade.start(accepted_request.clone()).await.unwrap();
        let after_replay = facade.task_versions.current(&accepted_request.thread_id);
        facade.shutdown().await.unwrap();

        assert!(rejected.is_err());
        assert!(rejected_record.is_none());
        assert_eq!(after_rejection, before);
        assert_eq!(after_creation, before + 1);
        assert!(replay.replay);
        assert_eq!(replay.run_id, accepted.run_id);
        assert_eq!(after_replay, after_creation);
    }

    /// 终态运行的存储预留必须归还基线（2026-11-17 复测轮登记的共享根因的
    /// 回归钉子）：完成并确认的运行、停靠中取消的运行，其请求尾记录最终
    /// 都必须从持久台账里消失；只有 CompletedPendingAck（等待确认的完成）
    /// 按设计保留一个小额确认储备（storage_budget.rs `settle_tail_sync`）。
    /// 修复前：任何终态之后到达的恢复相位托管写（如被弃置 provider 调用的
    /// 依赖完成写）会把尾记录的未用边际重新充回约 2 MiB，且无人再收缩，
    /// 每个取消的运行在台账里滞留约 2 MiB 的 wal_soft 需求，直到共享
    /// 32 MiB 预算耗尽后新任务被 ResourceLimit 拒绝。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terminal_runs_release_storage_reservations_to_baseline() {
        async fn durable_state(
            facade: &Arc<RuntimeFacade>,
            run_id: &str,
            want: &[RunLifecycleState],
        ) -> RunLifecycleState {
            timeout(Duration::from_secs(15), async {
                loop {
                    let record = facade
                        .services
                        .session_manager()
                        .get_request_by_run(RUNTIME_NAMESPACE, run_id)
                        .await
                        .expect("durable read")
                        .expect("record exists");
                    if want.contains(&record.lifecycle_state) {
                        return record.lifecycle_state;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("run {run_id} never reached {want:?}"))
        }
        async fn sample(facade: &Arc<RuntimeFacade>, label: &str, index: usize) {
            let status = facade.storage_status().await.unwrap();
            eprintln!(
                "probe[{label}-{index}] reserved={} reservations={} wal_mem={} wal_graph={} db_mem={}",
                status.reserved_bytes,
                status.reservations,
                status.memory_wal_bytes,
                status.graph_wal_bytes,
                status.memory_database_bytes,
            );
        }
        async fn wait_for_reservations(
            facade: &Arc<RuntimeFacade>,
            want: usize,
            what: &str,
        ) -> crate::StorageStatus {
            timeout(Duration::from_secs(15), async {
                loop {
                    let status = facade.storage_status().await.unwrap();
                    if status.reservations == want {
                        return status;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{what}"))
        }

        // A：完成并确认。
        {
            let chat_entered = Arc::new(Notify::new());
            let chat_release = Arc::new(Notify::new());
            let (facade, _services, _dir) = test_facade_with_provider_count(
                Some(Arc::clone(&chat_entered)),
                Some(Arc::clone(&chat_release)),
                None,
            )
            .await;
            for index in 0..10 {
                let accepted = start_never_run(&facade).await;
                timeout(Duration::from_secs(10), chat_entered.notified())
                    .await
                    .expect("provider should enter chat");
                chat_release.notify_one();
                durable_state(
                    &facade,
                    &accepted.run_id,
                    &[RunLifecycleState::CompletedPendingAck],
                )
                .await;
                facade.acknowledge(&accepted.run_id).await.unwrap();
                durable_state(&facade, &accepted.run_id, &[RunLifecycleState::Completed]).await;
                let status = wait_for_reservations(
                    &facade,
                    0,
                    "an acknowledged run must release its request tail",
                )
                .await;
                sample(&facade, "A", index).await;
                assert_eq!(
                    status.reservations, 0,
                    "an acknowledged run must not strand any storage reservation"
                );
            }
            facade.shutdown().await.unwrap();
        }

        // B：停靠中取消。
        {
            let chat_entered = Arc::new(Notify::new());
            let chat_release = Arc::new(Notify::new());
            let (facade, _services, _dir) = test_facade_with_provider_count(
                Some(Arc::clone(&chat_entered)),
                Some(Arc::clone(&chat_release)),
                None,
            )
            .await;
            for index in 0..10 {
                let accepted = start_never_run(&facade).await;
                timeout(Duration::from_secs(10), chat_entered.notified())
                    .await
                    .expect("provider should enter chat");
                facade
                    .cancel(&accepted.run_id, "probe cancel")
                    .await
                    .expect("cancel accepted");
                sample(&facade, "B-cancel-returned", index).await;
                durable_state(&facade, &accepted.run_id, &[RunLifecycleState::Cancelled]).await;
                sample(&facade, "B-terminal-durable", index).await;
                chat_release.notify_one();
                let status = wait_for_reservations(
                    &facade,
                    0,
                    "a cancelled run must retire its request tail after its detached write settles",
                )
                .await;
                sample(&facade, "B-after-release", index).await;
                assert_eq!(
                    status.reservations, 0,
                    "a cancelled run must not strand any storage reservation"
                );
            }
            facade.shutdown().await.unwrap();
        }

        // C：完成不确认。
        {
            let chat_entered = Arc::new(Notify::new());
            let chat_release = Arc::new(Notify::new());
            let (facade, _services, _dir) = test_facade_with_provider_count(
                Some(Arc::clone(&chat_entered)),
                Some(Arc::clone(&chat_release)),
                None,
            )
            .await;
            for index in 0..10 {
                let accepted = start_never_run(&facade).await;
                timeout(Duration::from_secs(10), chat_entered.notified())
                    .await
                    .expect("provider should enter chat");
                chat_release.notify_one();
                durable_state(
                    &facade,
                    &accepted.run_id,
                    &[RunLifecycleState::CompletedPendingAck],
                )
                .await;
                sample(&facade, "C", index).await;
            }
            facade.shutdown().await.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn replay_of_legacy_missing_identity_is_unavailable_without_provider() {
        use sqlx::Connection;

        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, directory) =
            test_facade_with_provider_count(None, None, Some(Arc::clone(&calls))).await;
        let database = directory.path().join("memory.sqlite3");
        let mut connection = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new().filename(database),
        )
        .await
        .unwrap();
        for (request_id, clear) in [
            (
                "legacy-missing-trace",
                "UPDATE runtime_requests SET trace_id = '' WHERE request_id = ?",
            ),
            (
                "legacy-missing-run",
                "UPDATE runtime_requests SET run_id = '' WHERE request_id = ?",
            ),
        ] {
            services
                .session_manager()
                .test_permitted_claim(
                    crate::RequestIdentity {
                        namespace: RUNTIME_NAMESPACE,
                        thread_id: "fault-thread",
                        request_id,
                        trace_id: "legacy-original-trace",
                        snapshot_fingerprint: "legacy-snapshot",
                    },
                    "legacy input",
                    "default-agent",
                    "legacy-original-run",
                    &AgentToolProfile::all(),
                    None,
                    facade.current_snapshot().config.runtime.resources.clone(),
                )
                .await
                .unwrap();
            sqlx::query(clear)
                .bind(request_id)
                .execute(&mut connection)
                .await
                .unwrap();
            // The next seed reuses the same fixture trace for its own managed
            // claim, so release this seed's tail registration first.
            services
                .storage_limiter()
                .release_request_tail("legacy-original-trace")
                .await
                .unwrap();
            let result = facade
                .start(claw_api::CommandRequest {
                    skill_invocations: None,
                    thread_id: "fault-thread".to_string(),
                    request_id: request_id.to_string(),
                    user_message: "legacy input".to_string(),
                    snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                })
                .await;
            assert!(matches!(
                result,
                Err(RuntimeFacadeError::Claw(ClawError::Execution(ref message)))
                    if message.contains("original durable request identity is unavailable")
            ));
            let record = services
                .session_manager()
                .get_request(RUNTIME_NAMESPACE, "fault-thread", request_id)
                .await
                .unwrap()
                .unwrap();
            assert!(record.trace_id.is_empty() || record.run_id.is_empty());
            assert_eq!(*facade.phase.borrow(), LifecyclePhase::Running);
        }
        assert_eq!(calls.load(Ordering::Acquire), 0);
        assert!(facade.controls.read().await.is_empty());
        // The managed claims registered the fixture's WAL tail ownership; the
        // cleared identities can no longer settle it. The per-seed releases
        // above may already have removed the last registration, so ignore a
        // missing tail here and assert emptiness explicitly below.
        let _ = services
            .storage_limiter()
            .release_request_tail("legacy-original-trace")
            .await;
        assert!(
            services
                .storage_limiter()
                .request_tail_owners()
                .await
                .unwrap()
                .is_empty()
        );
        sqlx::query("DELETE FROM runtime_requests WHERE request_id IN ('legacy-missing-trace', 'legacy-missing-run')")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        facade.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn admission_timeout_preserves_the_durable_claim() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, _directory) =
            test_facade_with_provider_count(None, None, Some(Arc::clone(&calls))).await;
        let hook = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let request = CommandRequest {
            skill_invocations: None,
            thread_id: "fault-thread".into(),
            request_id: "admission-timeout".into(),
            user_message: "preserve the claimed request after timeout".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        };
        let mut limits = facade.current_snapshot().config.runtime.resources.clone();
        limits.run.max_duration_ms = limits.recovery_reserved_ms + 5_000;
        let budget = TaskBudget::new(limits, Instant::now()).unwrap();
        let waiting = {
            let facade = Arc::clone(&facade);
            let request = request.clone();
            let budget = budget.clone();
            tokio::spawn(async move {
                facade
                    .start_in_mode(request, budget, None, RunAdmission::Ordinary)
                    .await
            })
        };
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .unwrap();
        let original = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(facade.run_slots.snapshot().active, 1);
        let failure = timeout(Duration::from_secs(6), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(!failure.request_not_admitted, "{failure:?}");
        assert!(failure.to_string().contains("admission deadline expired"));
        assert_eq!(facade.run_slots.snapshot().active, 1);
        facade
            .suspend_optional_work("test timeout cleanup")
            .await
            .unwrap();
        facade.resume_optional_work().await.unwrap();
        *facade.registration_hook.lock().unwrap() = None;
        hook.release.notify_one();
        let replay = timeout(Duration::from_secs(5), facade.start_with_admission(request))
            .await
            .unwrap()
            .unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, original.run_id);
        assert_eq!(replay.trace_id, original.trace_id);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        facade.shutdown().await.unwrap();
        assert_eq!(budget.active_work(), 0);
        assert_eq!(calls.load(Ordering::Acquire), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dropped_start_waiter_keeps_claim_registration_and_original_permit() {
        let chat_entered = Arc::new(Notify::new());
        let chat_release = Arc::new(Notify::new());
        let (facade, services, _directory) = test_facade_with_chat_notification(
            Some(Arc::clone(&chat_entered)),
            Some(Arc::clone(&chat_release)),
        )
        .await;
        let hook = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let request = claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "fault-thread".to_string(),
            request_id: "dropped-start-waiter".to_string(),
            user_message: "preserve the original claim".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        };
        let waiting = {
            let facade = Arc::clone(&facade);
            let request = request.clone();
            tokio::spawn(async move { facade.start(request).await })
        };
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .expect("the durable claim must reach control registration");
        let original = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(original.lifecycle_state, RunLifecycleState::Accepted);
        assert_eq!(facade.run_slots.snapshot().active, 1);
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(facade.run_slots.snapshot().active, 1);
        *facade.registration_hook.lock().unwrap() = None;
        hook.release.notify_one();
        timeout(Duration::from_secs(10), chat_entered.notified())
            .await
            .expect("the original agent must start after its caller leaves");
        let control = facade
            .controls
            .read()
            .await
            .get(&original.run_id)
            .cloned()
            .expect("the claimed run must have an in-memory control");
        let budget = control.task_budget.as_ref().unwrap();
        assert_eq!(budget.snapshot().usage.provider_calls, 1);
        let replay = facade.start(request).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, original.run_id);
        assert_eq!(replay.trace_id, original.trace_id);
        assert_eq!(budget.snapshot().usage.provider_calls, 1);
        assert_eq!(facade.run_slots.snapshot().active, 1);
        release_test_provider(&control, &chat_release, true).await;
        drop(control);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dropped_start_waiter_quiesces_when_claim_settlement_fails() {
        use claw_api::storage_budget::{
            RequestWalTail, StorageDemand, StorageLimiter, StorageReservation, WalAllocation,
            WalAllocationReceipt, WalDatabase,
        };
        use sqlx::Connection;

        struct FailClaimLimiter {
            inner: Arc<dyn StorageLimiter>,
            trace: StdMutex<Option<String>>,
            pause_after_reserve: AtomicBool,
            reserved: Notify,
            reserve_release: Notify,
            entered: Arc<Notify>,
            release: Arc<Notify>,
            attempts: Arc<AtomicUsize>,
        }

        struct FailClaimReservation {
            inner: Box<dyn StorageReservation>,
            entered: Arc<Notify>,
            release: Arc<Notify>,
            attempts: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl StorageReservation for FailClaimReservation {
            async fn commit(&mut self) -> Result<(), ClawError> {
                self.inner.commit().await
            }

            async fn release(&mut self) -> Result<(), ClawError> {
                self.inner.release().await
            }

            async fn wal_allocation(&mut self) -> Result<WalAllocation, ClawError> {
                self.inner.wal_allocation().await
            }

            async fn commit_with_wal_receipt(
                &mut self,
                _receipt: &WalAllocationReceipt,
            ) -> Result<(), ClawError> {
                if self.attempts.fetch_add(1, Ordering::AcqRel) == 0 {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                Err(ClawError::Busy {
                    scope: "storage_accounting".to_string(),
                    limit: 1,
                    active: 1,
                })
            }

            async fn release_with_wal_receipt(
                &mut self,
                receipt: &WalAllocationReceipt,
            ) -> Result<(), ClawError> {
                self.inner.release_with_wal_receipt(receipt).await
            }
        }

        #[async_trait]
        impl StorageLimiter for FailClaimLimiter {
            async fn reserve(
                &self,
                demands: &[StorageDemand],
            ) -> Result<Box<dyn StorageReservation>, ClawError> {
                self.inner.reserve(demands).await
            }

            async fn reserve_request_tail_and_write(
                &self,
                trace_id: &str,
                tail: RequestWalTail,
                demands: &[StorageDemand],
            ) -> Result<Box<dyn StorageReservation>, ClawError> {
                let guard = self
                    .inner
                    .reserve_request_tail_and_write(trace_id, tail, demands)
                    .await?;
                *self.trace.lock().unwrap() = Some(trace_id.to_string());
                if self.pause_after_reserve.swap(false, Ordering::AcqRel) {
                    self.reserved.notify_one();
                    self.reserve_release.notified().await;
                    return Ok(guard);
                }
                Ok(Box::new(FailClaimReservation {
                    inner: guard,
                    entered: Arc::clone(&self.entered),
                    release: Arc::clone(&self.release),
                    attempts: Arc::clone(&self.attempts),
                }))
            }

            async fn request_tail_status(
                &self,
                trace_id: &str,
            ) -> Result<Option<claw_api::storage_budget::RequestWalTailStatus>, ClawError>
            {
                self.inner.request_tail_status(trace_id).await
            }

            async fn release_request_tail(&self, trace_id: &str) -> Result<(), ClawError> {
                self.inner.release_request_tail(trace_id).await
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config.agent.stream = false;
        let mut services = RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        services
            .session_manager()
            .ensure_session("fault-thread", "Fault injection")
            .await
            .unwrap();
        let real_limiter = services.storage_limiter();
        let limiter = Arc::new(FailClaimLimiter {
            inner: Arc::clone(&real_limiter),
            trace: StdMutex::new(None),
            pause_after_reserve: AtomicBool::new(false),
            reserved: Notify::new(),
            reserve_release: Notify::new(),
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            attempts: Arc::new(AtomicUsize::new(0)),
        });
        let limits = config.runtime.resources.storage;
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &config.memory.path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool =
            sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(vfs.options(
                    sqlx::sqlite::SqliteConnectOptions::new().filename(&config.memory.path),
                ))
                .await
                .unwrap();
        let managed_limiter: Arc<dyn StorageLimiter> = limiter.clone();
        let manager = Arc::new(
            crate::SessionManager::from_shared_pool(
                pool,
                &limits,
                managed_limiter,
                Some(vfs.clone()),
            )
            .await
            .unwrap(),
        );
        manager.bind_storage_limits(limits, 30).await.unwrap();
        services
            .replace_session_manager_for_test(Arc::clone(&manager))
            .unwrap();
        let services = Arc::new(services);
        let calls = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn Provider> = Arc::new(NeverProvider {
            chat_entered: None,
            chat_release: None,
            calls: Some(Arc::clone(&calls)),
        });
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(
            RuntimeController::new(
                root.join("config.toml"),
                config.clone(),
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
            )
            .unwrap(),
        );
        let facade = RuntimeFacade::new(controller, Arc::clone(&services));
        let mut observer = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new().filename(&config.memory.path),
        )
        .await
        .unwrap();
        limiter.pause_after_reserve.store(true, Ordering::Release);
        let legacy_request = claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "fault-thread".to_string(),
            request_id: "legacy-race".to_string(),
            user_message: "legacy race input".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        };
        let racing = {
            let facade = Arc::clone(&facade);
            let request = legacy_request.clone();
            tokio::spawn(async move { facade.start(request).await })
        };
        timeout(Duration::from_secs(10), limiter.reserved.notified())
            .await
            .expect("the candidate tail must be reserved before the competing legacy row");
        let losing_trace = limiter.trace.lock().unwrap().clone().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO runtime_requests (namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at) VALUES (?, ?, ?, ?, '[]', ?, ?, 'default-agent', '{}', '', 'accepted', 'accepted', 0, 0, NULL, '[]', ?, ?)")
            .bind(RUNTIME_NAMESPACE)
            .bind(&legacy_request.thread_id)
            .bind(&legacy_request.request_id)
            .bind(&legacy_request.user_message)
            .bind("legacy-original-trace")
            .bind("legacy-snapshot")
            .bind(&now)
            .bind(&now)
            .execute(&mut observer)
            .await
            .unwrap();
        limiter.reserve_release.notify_one();
        let result = timeout(Duration::from_secs(10), racing)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            result,
            Err(RuntimeFacadeError::Claw(ClawError::Execution(ref message)))
                if message.contains("original durable request identity is unavailable")
        ));
        let legacy = services
            .session_manager()
            .get_request(
                RUNTIME_NAMESPACE,
                &legacy_request.thread_id,
                &legacy_request.request_id,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(legacy.trace_id, "legacy-original-trace");
        assert!(legacy.run_id.is_empty());
        assert!(
            real_limiter
                .request_tail_status(&losing_trace)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Running);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        assert!(facade.controls.read().await.is_empty());
        sqlx::query(
            "DELETE FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(RUNTIME_NAMESPACE)
        .bind(&legacy_request.thread_id)
        .bind(&legacy_request.request_id)
        .execute(&mut observer)
        .await
        .unwrap();
        let request = claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "fault-thread".to_string(),
            request_id: "claim-settlement-failure".to_string(),
            user_message: "preserve incomplete claim".to_string(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        };
        let waiting = {
            let facade = Arc::clone(&facade);
            let request = request.clone();
            tokio::spawn(async move { facade.start(request).await })
        };
        timeout(Duration::from_secs(10), limiter.entered.notified())
            .await
            .expect("the real claim must commit before receipt settlement pauses");
        let trace_id = limiter.trace.lock().unwrap().clone().unwrap();
        let (stored_trace, run_id, state): (String, String, String) = sqlx::query_as(
            "SELECT trace_id, run_id, lifecycle_state FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(RUNTIME_NAMESPACE)
        .bind(&request.thread_id)
        .bind(&request.request_id)
        .fetch_one(&mut observer)
        .await
        .unwrap();
        assert_eq!(stored_trace, trace_id);
        assert_eq!(run_id, format!("agent:{trace_id}"));
        assert_eq!(state, "accepted");
        assert_eq!(facade.run_slots.snapshot().active, 1);
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(facade.run_slots.snapshot().active, 1);
        limiter.release.notify_one();
        timeout(Duration::from_secs(10), async {
            loop {
                if *facade.phase.borrow() == LifecyclePhase::Quiescing
                    && facade.run_slots.snapshot().active == 0
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the owned admission must publish the incomplete claim and release its permit");
        let record = services
            .session_manager()
            .get_request(RUNTIME_NAMESPACE, &request.thread_id, &request.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.trace_id, trace_id);
        assert_eq!(record.run_id, run_id);
        assert_eq!(record.lifecycle_state, RunLifecycleState::Accepted);
        assert!(
            real_limiter
                .request_tail_status(&trace_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            real_limiter.release_request_tail(&trace_id).await,
            Err(ClawError::Busy { ref scope, .. }) if scope == "request_tail_in_flight"
        ));
        assert!(services.storage_status().await.unwrap().reservations >= 2);
        assert_eq!(limiter.attempts.load(Ordering::Acquire), 3);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        assert!(facade.controls.read().await.is_empty());
        observer.close().await.unwrap();
        let _ = facade.maintenance_stop.send(true);
        drop(facade);
        services.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resource_pause_before_registration_cancels_the_late_claim() {
        let (facade, services, _directory) = test_facade().await;
        let hook = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let starting = Arc::clone(&facade);
        let worker = tokio::spawn(async move { start_never_run(&starting).await });
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .unwrap();
        facade
            .suspend_optional_work("test group lost")
            .await
            .unwrap();
        facade.resume_optional_work().await.unwrap();
        hook.release.notify_one();
        let accepted = timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        let budget = control.task_budget.as_ref().unwrap();
        assert!(budget.is_cancelled());
        assert_eq!(budget.snapshot().usage.provider_calls, 0);
        assert_eq!(budget.snapshot().usage.tool_calls, 0);
        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .unwrap()
            .unwrap();
        assert!(record.budget.as_ref().expect("durable budget").cancelled);
        facade.resume_optional_work().await.unwrap();
        assert!(
            budget.is_cancelled(),
            "restoring admission must not revive old work"
        );
        *facade.registration_hook.lock().unwrap() = None;
        drop(control);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resource_pause_during_reattach_persists_cancellation_before_resume() {
        let (facade, services, _directory) = test_facade().await;
        let run_id = "reattach-waiting";
        let trace_id = "reattach-trace";
        let fingerprint = facade.current_snapshot().fingerprint.clone();
        let profile = facade
            .agent_tool_profile_unlocked("default-agent")
            .await
            .unwrap();
        let budget = TaskBudget::new(
            facade.current_snapshot().config.runtime.resources.clone(),
            Instant::now(),
        )
        .unwrap();
        // The managed claim consumes the original task work; keep the
        // admission permit (and with it the budget's work lifetime) alive for
        // the whole fixture so later budgeted writes stay legal.
        let admission_slots = AdmissionBudget::new(1, 0).unwrap();
        let admission_permit =
            Arc::new(admission_slots.try_enter().unwrap().start().await.unwrap());
        let lifetime: Arc<dyn Send + Sync> = admission_permit.clone();
        budget.attach_work_lifetime(lifetime).unwrap();
        let claim_work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        services
            .session_manager()
            .begin_request_with_task_budget(
                crate::RequestIdentity {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: "fault-thread",
                    request_id: run_id,
                    trace_id,
                    snapshot_fingerprint: &fingerprint,
                },
                "waiting action",
                "default-agent",
                run_id,
                &profile,
                &[],
                None,
                None,
                None,
                &budget.checkpoint().unwrap(),
                budget.clone(),
                claim_work,
            )
            .await
            .unwrap();
        let action = ActionSummary {
            run_id: format!("agent:{trace_id}:tool:call-1"),
            action_id: "call-1".to_string(),
            tool_name: "file".to_string(),
            reason: "confirmation required".to_string(),
        };
        services
            .session_manager()
            .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: "fault-thread",
                request_id: run_id,
                lifecycle_state: RunLifecycleState::WaitingConfirmation,
                sequence: 1,
                messages: &[],
                ack_required: false,
                recovery_action: Some(&action),
            })
            .await
            .unwrap();
        let hook = Arc::new(ControlRegistrationHook {
            reached: Notify::new(),
            release: Notify::new(),
        });
        *facade.registration_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let resumed = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.resume(run_id, true).await })
        };
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .unwrap();
        facade
            .suspend_optional_work("test group lost")
            .await
            .unwrap();
        facade.resume_optional_work().await.unwrap();
        hook.release.notify_one();
        let error = timeout(Duration::from_secs(5), resumed)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(
            error.to_string().contains("cancelled task budget"),
            "{error}"
        );
        *facade.registration_hook.lock().unwrap() = None;
        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await
            .unwrap()
            .unwrap();
        let saved = record.budget.expect("cancelled durable budget");
        assert!(saved.cancelled);
        let restored =
            TaskBudget::from_checkpoint(saved, Instant::now(), chrono::Utc::now()).unwrap();
        assert!(restored.is_cancelled());
        assert!(restored.try_begin_work(BudgetPhase::Ordinary).is_err());
        let control = facade.controls.read().await.get(run_id).cloned().unwrap();
        assert!(facade.stop_control_worker_and_wait(&control).await);
        facade.remove_control(&control).await;
        drop(control);
        let second = facade.resume(run_id, true).await.unwrap_err();
        assert!(
            second.to_string().contains("cancelled task budget"),
            "{second}"
        );
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn read_only_diagnostic_has_an_independent_nonqueued_slot() {
        let (facade, _services, _directory) = test_facade().await;
        let mut ordinary = Vec::new();
        for _ in 0..facade.run_capacity {
            ordinary.push(facade.enter_run().unwrap().start().await.unwrap());
        }
        facade
            .suspend_optional_work("ordinary capacity unavailable")
            .await
            .unwrap();
        assert!(
            facade
                .check_optional_admission(RunAdmission::Ordinary)
                .is_err()
        );
        let budget = TaskBudget::new(
            facade.current_snapshot().config.runtime.resources.clone(),
            Instant::now(),
        )
        .unwrap();
        let accepted = facade
            .start_read_only_with_budget(
                CommandRequest {
                    skill_invocations: None,
                    thread_id: "fault-thread".into(),
                    request_id: "diagnostic-while-full".into(),
                    user_message: "local diagnostic".into(),
                    snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                },
                budget.clone(),
            )
            .await
            .unwrap();
        assert!(budget.is_read_only());
        assert!(!budget.is_cancelled());
        assert!(facade.diagnostic_slots.try_enter().is_err());
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        assert_eq!(control.admission_mode, RunAdmission::Diagnostic);
        facade
            .suspend_optional_work("still unavailable")
            .await
            .unwrap();
        assert!(
            !budget.is_cancelled(),
            "resource pause must preserve diagnostics"
        );
        facade
            .cancel(&accepted.run_id, "test complete")
            .await
            .unwrap();
        drop(control);
        drop(ordinary);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn repeated_cancel_preserves_durable_terminal_outcomes() {
        let (facade, services, _directory) = test_facade().await;
        let fingerprint = facade.current_snapshot().fingerprint.clone();
        for (run_id, state) in [
            ("cancelled-replay", RunLifecycleState::Cancelled),
            ("completed-replay", RunLifecycleState::Completed),
            ("failed-replay", RunLifecycleState::Failed),
        ] {
            services
                .session_manager()
                .test_permitted_claim(
                    crate::RequestIdentity {
                        namespace: RUNTIME_NAMESPACE,
                        thread_id: "fault-thread",
                        request_id: run_id,
                        trace_id: run_id,
                        snapshot_fingerprint: &fingerprint,
                    },
                    "test terminal delivery",
                    "default-agent",
                    run_id,
                    &AgentToolProfile::all(),
                    None,
                    facade.current_snapshot().config.runtime.resources.clone(),
                )
                .await
                .unwrap();
            services
                .session_manager()
                .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                    namespace: RUNTIME_NAMESPACE,
                    thread_id: "fault-thread",
                    request_id: run_id,
                    lifecycle_state: state,
                    sequence: 1,
                    messages: &[],
                    ack_required: false,
                    recovery_action: None,
                })
                .await
                .unwrap();
            for _ in 0..2 {
                let result = facade
                    .cancel(run_id, "repeat the original cancellation")
                    .await;
                assert_eq!(result.is_ok(), state == RunLifecycleState::Cancelled);
                assert_eq!(facade.get_run_snapshot(run_id).await.unwrap().state, state);
            }
        }
        facade.shutdown().await.unwrap();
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

    async fn test_facade_with_parked_agent() -> (
        Arc<RuntimeFacade>,
        Arc<RuntimeServices>,
        tempfile::TempDir,
        Arc<RunControl>,
        Arc<Notify>,
        Arc<AtomicUsize>,
    ) {
        let chat_entered = Arc::new(Notify::new());
        let chat_release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let (facade, services, directory) = test_facade_with_provider_count(
            Some(Arc::clone(&chat_entered)),
            Some(Arc::clone(&chat_release)),
            Some(Arc::clone(&calls)),
        )
        .await;
        let control = started_control(&facade).await;
        timeout(Duration::from_secs(10), chat_entered.notified())
            .await
            .expect("the provider should enter its pending call");
        assert!(
            facade.flush_pending_events().await,
            "the startup events should persist before the test prepares an event"
        );
        let sequence = {
            let snapshot = control.snapshot.lock().await;
            assert_eq!(snapshot.state, RunLifecycleState::Running);
            assert!(snapshot.sequence >= 2);
            snapshot.sequence
        };
        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .expect("the durable request should be readable")
            .expect("the durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Running);
        assert_eq!(record.last_sequence, sequence);
        (facade, services, directory, control, chat_release, calls)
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn terminal_projection_keeps_original_admission_when_diagnostics_are_busy() {
        let (facade, services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        let diagnostic = facade
            .diagnostic_slots
            .try_enter()
            .unwrap()
            .start()
            .await
            .unwrap();
        let faults = services.session_manager().test_lifecycle_write_faults();
        let budget = control.task_budget.as_ref().unwrap().clone();
        let observed = async {
            faults
                .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
                .map_err(|error| error.to_string())?;
            if !control.send_event(PendingEvent {
                state: RunLifecycleState::Running,
                kind: RuntimeEventKind::ToolCompleted {
                    action_id: "projection-barrier".into(),
                    tool_name: "read-only-test".into(),
                    output: "completed".into(),
                    is_error: false,
                },
                ecc: None,
                action_id: None,
            }) {
                return Err("the projection barrier must be queued".to_string());
            }
            timeout(Duration::from_secs(5), faults.wait_until_blocked())
                .await
                .map_err(|_| "the event must reach the pre-SQL barrier".to_string())?;
            control.provider_cancel.as_ref().unwrap().send_replace(true);
            timeout(Duration::from_secs(5), async {
                while !control.agent_done_flag.load(Ordering::Acquire) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .map_err(|_| "the original agent must finish".to_string())?;
            release.notify_one();
            timeout(Duration::from_secs(5), async {
                while budget.active_work() != 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .map_err(|_| "only the earlier event may retain task work".to_string())?;
            // Only the earlier event holds task work; the terminal projection is queued behind it.
            if !budget.has_work_lifetime() || facade.diagnostic_slots.snapshot().active != 1 {
                return Err("the original admission and diagnostic contention must remain".into());
            }
            faults.release();
            let snapshot = timeout(Duration::from_secs(5), async {
                loop {
                    let snapshot = control.snapshot.lock().await.clone();
                    if snapshot.state.is_terminal() || snapshot.recovery_required {
                        break snapshot;
                    }
                    sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .map_err(|_| "the terminal event must settle".to_string())?;
            let record = services
                .session_manager()
                .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "the durable request must remain readable".to_string())?;
            Ok::<_, String>((snapshot, record))
        }
        .await;
        // Release every parked worker before reporting an assertion or timeout failure.
        faults.clear();
        release.notify_one();
        drop(diagnostic);
        drop(control);
        let cleanup = facade.shutdown().await;
        let (snapshot, record) = observed.expect("the terminal projection must be observed");
        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "projection cannot re-enter the provider"
        );
        assert_eq!(budget.active_work(), 0);
        assert_eq!(
            snapshot.state,
            RunLifecycleState::Failed,
            "the original failure must remain a durable failure under diagnostic contention: {:?}",
            snapshot.error
        );
        assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);
        cleanup.expect("the terminal projection must release every original admission");
        assert_eq!(facade.run_slots.snapshot().active, 0);
        assert_eq!(facade.controller.active_lease_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn acknowledgement_retention_pressure_keeps_result_and_allows_explicit_retry() {
        let (facade, services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        release.notify_one();
        wait_for_flag(&control.agent_done_flag).await;
        wait_for_flag(&control.worker_done_flag).await;
        assert!(facade.flush_pending_events().await);
        let session = services.session_manager();
        let original = session
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            original.lifecycle_state,
            RunLifecycleState::CompletedPendingAck
        );
        assert!(original.ack_required);
        assert!(
            original
                .messages
                .iter()
                .any(|message| message.role == claw_api::Role::Assistant)
        );
        let original_history = facade
            .get_session(&original.thread_id)
            .await
            .unwrap()
            .unwrap()
            .messages;
        assert!(
            original
                .messages
                .iter()
                .all(|message| original_history.contains(message))
        );
        let diagnostic = facade
            .diagnostic_slots
            .try_enter()
            .unwrap()
            .start()
            .await
            .unwrap();
        let refused = facade.acknowledge(&control.run_id).await;
        let protected = session
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .unwrap()
            .unwrap();
        let tail_protected = session.has_request_tail(&control.trace_id).await.unwrap();
        drop(diagnostic);
        let unrelated = facade.register_retention_caller().await.unwrap();
        let retry = facade.acknowledge(&control.run_id).await;
        drop(unrelated);
        let settled = session
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .unwrap()
            .unwrap();
        let tail_retired = !session.has_request_tail(&control.trace_id).await.unwrap();
        let settled_history = facade
            .get_session(&original.thread_id)
            .await
            .unwrap()
            .unwrap()
            .messages;
        drop(control);
        let shutdown = facade.shutdown().await;
        assert!(
            matches!(refused, Err(RuntimeFacadeError::Claw(ClawError::Busy { ref scope, limit: 1, active: 1 }))
            if scope == "runtime_tasks")
        );
        assert_eq!(
            protected.lifecycle_state,
            RunLifecycleState::CompletedPendingAck
        );
        assert!(protected.ack_required && tail_protected);
        assert_eq!(protected.trace_id, original.trace_id);
        assert_eq!(protected.messages, original.messages);
        retry.expect("explicit retry acknowledges the original result while an unrelated caller remains active");
        assert_eq!(settled.lifecycle_state, RunLifecycleState::Completed);
        assert!(!settled.ack_required && tail_retired);
        assert_eq!(settled.trace_id, original.trace_id);
        assert_eq!(settled_history, original_history);
        assert_eq!(calls.load(Ordering::Acquire), 1);
        shutdown.expect("all original work must settle after the explicit ACK retry");
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
        assert_eq!(facade.controller.active_lease_count(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn acknowledgement_waits_for_original_terminal_worker_before_cleanup() {
        let (facade, services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        let hook = Arc::new(EventWorkerMarkerHook {
            after_initial_drain: Notify::new(),
            release_after_initial_drain: Notify::new(),
        });
        control.install_marker_test_hook(Arc::clone(&hook));
        release.notify_one();
        let reached = timeout(WORKER_STOP_TIMEOUT, hook.after_initial_drain.notified()).await;
        if reached.is_err() {
            hook.release_after_initial_drain.notify_one();
            facade.abort_agent_worker(&control);
            let _ = facade.shutdown().await;
            panic!("the real terminal event worker must reach the supervisor barrier");
        }
        wait_for_flag(&control.agent_done_flag).await;
        let worker_still_owned = facade
            .controls
            .read()
            .await
            .get(&control.run_id)
            .is_some_and(|existing| Arc::ptr_eq(existing, &control));
        let worker_unsettled = !control.worker_done_flag.load(Ordering::Acquire);
        let original = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .unwrap()
            .unwrap();
        let refused = facade.acknowledge(&control.run_id).await;
        let protected = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &control.run_id)
            .await
            .unwrap();
        let tail_protected = services
            .session_manager()
            .has_request_tail(&control.trace_id)
            .await
            .unwrap();
        hook.release_after_initial_drain.notify_one();
        wait_for_flag(&control.worker_done_flag).await;
        let retry = facade.acknowledge(&control.run_id).await;
        let tail_retired = !services
            .session_manager()
            .has_request_tail(&control.trace_id)
            .await
            .unwrap();
        let history = facade
            .get_session(&original.thread_id)
            .await
            .unwrap()
            .unwrap()
            .messages;
        drop(control);
        let shutdown = facade.shutdown().await;
        assert!(worker_still_owned && worker_unsettled);
        assert!(
            matches!(refused, Err(RuntimeFacadeError::Claw(ClawError::Execution(ref message)))
            if message == "runtime event flush timed out before acknowledgement")
        );
        let protected = protected.expect("refused ACK must keep the original result");
        assert_eq!(
            protected.lifecycle_state,
            RunLifecycleState::CompletedPendingAck
        );
        assert!(protected.ack_required && tail_protected);
        assert_eq!(protected.messages, original.messages);
        retry.expect("the original ACK becomes available after actual settlement");
        assert!(tail_retired);
        assert!(
            original
                .messages
                .iter()
                .all(|message| history.contains(message))
        );
        assert_eq!(calls.load(Ordering::Acquire), 1);
        shutdown.expect("the original workers and permits must settle");
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
        assert_eq!(facade.controller.active_lease_count(), 0);
    }

    #[tokio::test]
    async fn initialized_and_cancelled_facade_do_not_pin_idle_memory_snapshots() {
        use sqlx::Connection;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (facade, services, _directory) = test_facade_with_chat_notification(
            Some(Arc::clone(&entered)),
            Some(Arc::clone(&release)),
        )
        .await;
        services
            .memory()
            .store(
                "after facade initialization ".repeat(8_000),
                claw_api::MemoryMetadata {
                    source: "idle-checkpoint-test".into(),
                    timestamp: chrono::Utc::now(),
                    tags: Vec::new(),
                    importance: 0.5,
                },
            )
            .await
            .unwrap();
        let mut connection = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(facade.memory_database_path())
                .busy_timeout(Duration::ZERO),
        )
        .await
        .unwrap();
        let checkpoint: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&mut connection)
            .await
            .unwrap();
        let accepted = start_never_run(&facade).await;
        let control = facade
            .controls
            .read()
            .await
            .get(&accepted.run_id)
            .cloned()
            .unwrap();
        timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        facade
            .cancel(&accepted.run_id, "idle snapshot test")
            .await
            .unwrap();
        release_test_provider(&control, &release, true).await;
        assert!(facade.flush_pending_events().await);
        drop(control);
        let cancelled_checkpoint: (i64, i64, i64) =
            sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
                .fetch_one(&mut connection)
                .await
                .unwrap();
        connection.close().await.unwrap();
        let count = services.memory().count().await.unwrap();
        let cleanup = facade.shutdown().await;
        assert_eq!(
            checkpoint,
            (0, 0, 0),
            "an idle initialized facade must release SQLite read snapshots"
        );
        assert_eq!(count, 1);
        assert_eq!(
            cancelled_checkpoint,
            (0, 0, 0),
            "a fully settled cancellation must release SQLite read snapshots"
        );
        cleanup.unwrap();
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
                content: "run the tool".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            Message {
                role: claw_api::Role::Assistant,
                content: String::new().into(),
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
                content: "tool result".to_string().into(),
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
        let chat_release = Arc::new(Notify::new());
        let (facade, services, _directory) =
            test_facade_with_chat_notification(None, Some(Arc::clone(&chat_release))).await;
        let control = started_control(&facade).await;
        // Managed startup publishes TWO events (the admission Accepted and the
        // agent's Running/Accepted from the spawn preamble), and
        // `started_control` only guarantees the first one. The queue is FIFO
        // with no other producer, so waiting for the second startup event
        // makes the offsets below deterministic.
        wait_for_sequence(&control, 2).await;
        let initial_sequence = control.snapshot.lock().await.sequence;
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
        wait_for_sequence(&control, initial_sequence + 1).await;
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
            action_id: Some(format!("agent:{}:tool:call-7", control.trace_id)),
        }));
        wait_for_sequence(&control, initial_sequence + 2).await;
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
        wait_for_sequence(&control, initial_sequence + 3).await;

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

        release_test_provider(&control, &chat_release, false).await;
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
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let cycle = escalated_cycle(&control);
        let initial_sequence = control.snapshot.lock().await.sequence;

        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::RecoveryRequired,
            kind: RuntimeEventKind::RecoveryRequired {
                action_id: "call-9".to_string(),
                tool_name: "effectful-tool".to_string(),
            },
            ecc: None,
            action_id: Some(format!("agent:{}:tool:call-9", control.trace_id)),
        }));
        wait_for_sequence(&control, initial_sequence + 1).await;
        // A late `Running` cycle from the iteration that was already gated.
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle),
            },
            ecc: None,
            action_id: None,
        }));
        wait_for_sequence(&control, initial_sequence + 2).await;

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

        release_test_provider(&control, &chat_release, true).await;
        assert!(
            facade.flush_pending_events().await,
            "the agent's final event must be durable before checking recovery"
        );
        let snapshot = control.snapshot.lock().await;
        assert_eq!(snapshot.state, RunLifecycleState::RecoveryRequired);
        assert_eq!(
            snapshot
                .pending_action
                .as_ref()
                .map(|action| action.action_id.as_str()),
            Some("call-9"),
            "a late agent result must retain the original recovery action"
        );
        drop(snapshot);
        let record = durable_record(&services, &control.run_id);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        let expected_graph_run = format!("agent:{}:tool:call-9", control.trace_id);
        assert_eq!(
            record
                .recovery_action
                .as_ref()
                .map(|action| action.run_id.as_str()),
            Some(expected_graph_run.as_str()),
            "the durable recovery action must retain the original graph run"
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
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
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
        let work = control
            .event_work(false)
            .expect("the run budget should admit an ordinary event")
            .expect("managed mode supplies an event permit");
        facade
            .persist_runtime_event(&control, &prepared, Some(&work))
            .await
            .expect("the cycle should persist");
        drop(work);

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

        release_test_provider(&control, &chat_release, true).await;
        drop(control);
        facade
            .shutdown()
            .await
            .expect("ownership regression run should shut down cleanly");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancel_ok_reply_implies_durable_cancelling_projection() {
        // 设计书 §7.2/§7.4（2026-11-14 诊断轮）：cancel 的 Ok 回复以取消 worker 完成
        // durable 更新为前提（cancel_control 的 task.await 语义），因此 Ok 返回时强制
        // Cancelling 投影必须已经落库——"仅入队"不得回复成功。
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        let cancel = timeout(
            Duration::from_secs(15),
            facade.cancel(&run_id, "durability contract"),
        )
        .await
        .expect("cancel reply must arrive within the reply deadline");
        match &cancel {
            Ok(()) => {
                // Ok 路径：强制投影必须已落库。
                let record = durable_record(&services, &run_id);
                assert_eq!(
                    record.lifecycle_state,
                    RunLifecycleState::Cancelling,
                    "an Ok cancellation reply must imply the Cancelling projection is durable",
                );
            }
            Err(RuntimeFacadeError::Claw(ClawError::Execution(message))) => {
                // 诚实失败路径：等待超时必须报错而不是伪装成功。
                assert!(
                    message.contains("durable projection"),
                    "the timeout error should name the durability failure: {message}",
                );
            }
            other => panic!("unexpected cancel outcome: {other:?}"),
        }
        faults.release();
        release_test_provider(&control, &chat_release, true).await;
        timeout(Duration::from_secs(10), async {
            loop {
                let record = durable_record(&services, &run_id);
                if record.lifecycle_state == RunLifecycleState::Cancelled {
                    return;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the cancellation must settle durably to Cancelled after release");
    }

    /// A cancel racing a run the graph already completed must answer with the
    /// established "already terminal" business vocabulary, must not forge a
    /// synthetic Failed projection (a second terminal state that also stops
    /// the event worker through the terminal-event branch), and must leave
    /// the stream latches untouched. The block widens the real production
    /// window: the graph checkpoint is Completed while the facade has not
    /// finished projecting the outcome (2026-11-15 执行书 §三 rule 2 / §四).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancel_racing_graph_completed_run_answers_terminal_vocabulary_without_poison() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let request_id = durable_record(&services, &run_id).request_id;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        // Release the parked provider WITHOUT provider_cancel: that flag is
        // the teardown signal (the kernel answers it with "Agent error: run
        // cancelled" and the run ends Failed, as 9814 relies on), while this
        // test needs a normal completion racing the cancel machinery.
        chat_release.notify_one();
        timeout(Duration::from_secs(5), faults.wait_until_blocked())
            .await
            .expect("an agent-path terminal write must be blocked before its SQL write");
        // The fault parks before the lifecycle gate, so the event worker keeps
        // serving the cancel's own projections during the window. The rewind
        // of terminal_claimed only decides whether the reply comes from the
        // claim short circuit or from the graph's terminal refusal — both must
        // answer with the same business vocabulary and zero poison.
        control.terminal_claimed.store(false, Ordering::Release);

        let reply = timeout(
            Duration::from_secs(15),
            facade.cancel(&run_id, "cancel a run the graph already completed"),
        )
        .await
        .expect("the cancel reply must stay bounded");
        assert!(
            matches!(
                &reply,
                Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                    if message.contains("already terminal")
            ),
            "a cancel refused by the graph as terminal must answer with the \
             established business vocabulary, got {reply:?}"
        );
        let record_state = durable_record(&services, &run_id).lifecycle_state;
        assert!(
            record_state == RunLifecycleState::Running
                || record_state == RunLifecycleState::Cancelling
                || record_state == RunLifecycleState::Completed,
            "the refusal must only leave honest durable traces, got {record_state:?}"
        );
        let events = services
            .session_manager()
            .runtime_events_since(RUNTIME_NAMESPACE, "fault-thread", &request_id, 0)
            .await
            .unwrap();
        assert!(
            !events
                .iter()
                .any(|event| event.state == RunLifecycleState::Failed),
            "a cancel refusal must not forge a Failed projection: {events:?}"
        );

        // The stream must be untouched by the refusal: no latch, no stop. The
        // completion's terminal event can only reach the ledger through a
        // live event worker, so the post-release settlement below doubles as
        // the consumption proof (managed-mode streams refuse permit-less
        // ordinary events by design, so there is no cheap enqueue probe).
        assert!(
            !control.worker_stop.load(Ordering::Acquire)
                && !control.event_failed.load(Ordering::Acquire)
                && !control.worker_done_flag.load(Ordering::Acquire),
            "a Busy refusal must leave the event stream latches untouched \
             (worker_stop={}, event_failed={}, worker_done={})",
            control.worker_stop.load(Ordering::Acquire),
            control.event_failed.load(Ordering::Acquire),
            control.worker_done_flag.load(Ordering::Acquire),
        );

        faults.release();
        // The completion settles to completed_pending_ack first; the host ack
        // moves it to Completed.
        timeout(Duration::from_secs(10), async {
            loop {
                if durable_record(&services, &run_id).lifecycle_state
                    == RunLifecycleState::CompletedPendingAck
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the blocked completion projection must reach completed_pending_ack after release");
        facade
            .acknowledge(&run_id)
            .await
            .expect("the host ack must accept the pending completion");
        let settle = timeout(Duration::from_secs(10), async {
            loop {
                if durable_record(&services, &run_id).lifecycle_state
                    == RunLifecycleState::Completed
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        if settle.is_err() {
            let record = durable_record(&services, &run_id);
            let request_id = record.request_id.clone();
            let events = services
                .session_manager()
                .runtime_events_since(RUNTIME_NAMESPACE, "fault-thread", &request_id, 0)
                .await
                .unwrap_or_default();
            let failed_dump = events
                .iter()
                .filter_map(|event| match &event.kind {
                    RuntimeEventKind::Failed { error } => {
                        Some(format!("{:?}: {}", event.state, error.message))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" | ");
            panic!(
                "the blocked completion projection must settle to Completed after release \
                 (state={:?}, worker_stop={}, event_failed={}, agent_done={}, pending_events={}, \
                 failed_events=[{failed_dump}], all_states=[{:?}])",
                record.lifecycle_state,
                control.worker_stop.load(Ordering::Acquire),
                control.event_failed.load(Ordering::Acquire),
                control.agent_done_flag.load(Ordering::Acquire),
                control.pending_events.load(Ordering::Acquire),
                events.iter().map(|event| event.state).collect::<Vec<_>>(),
            );
        }
        // Release the test's control Arc before shutdown: the control owns the
        // agent and its controller lease, so shutdown's lease drain can only
        // finish once every Arc holder is gone (the 9814 pattern).
        drop(control);
        facade.shutdown().await.unwrap();
    }

    /// A committed projection whose completion notification was lost must be
    /// discovered by re-querying the ledger, not reported as "discarded
    /// without persisting": the durability watchdog owns the distinction
    /// between "unknown" and "confirmed failed" (2026-11-15 执行书 §三 rule 4).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dropped_completion_notification_requeries_durable_projection() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let request_id = durable_record(&services, &run_id).request_id;
        control
            .test_drop_event_completion
            .store(true, Ordering::Release);

        let reply = timeout(
            Duration::from_secs(15),
            facade.cancel(&run_id, "completion notification lost"),
        )
        .await
        .expect("the cancel reply must stay bounded");
        let events = services
            .session_manager()
            .runtime_events_since(RUNTIME_NAMESPACE, "fault-thread", &request_id, 0)
            .await
            .unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.state == RunLifecycleState::Cancelling),
            "the Cancelling projection committed before the notification was dropped: {events:?}"
        );
        assert!(
            reply.is_ok(),
            "a committed projection must be rediscovered by re-query instead of \
             reporting it as discarded, got {reply:?}"
        );
        assert!(
            control
                .cancellation_persist_waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "the settled waiter must not linger in the waiters registry"
        );
        release_test_provider(&control, &chat_release, true).await;
        assert_eq!(
            durable_record(&services, &run_id).lifecycle_state,
            RunLifecycleState::Cancelled,
            "the re-discovered projection must leave the record fully settled"
        );
        // No facade.shutdown() here, matching the 9718 contract test: the
        // worker's terminal stop removes the control while the agent worker
        // can still hold its controller lease, and shutdown's lease drain
        // then times out on a lease the cancel path never got to release.
        // That settlement race is registered as its own 2026-11-15 finding.
    }

    /// Deterministic negative for the registered lease-settlement race: the
    /// cancel machinery completes first (both mandatory projections durable,
    /// the event worker hits its terminal stop and removes the control) and
    /// only then does the parked provider return. The agent worker must still
    /// settle afterwards and release its controller lease, so the shutdown
    /// lease drain finishes. Red = the drain times out with an unreleased
    /// lease (2026-11-15 execution book §6: only this registered race may be
    /// re-opened on the cancel path).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancel_terminal_stop_then_provider_release_still_shuts_down_cleanly() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();

        // The full cancel machinery runs while the provider is parked: the
        // worker persists Cancelling + Cancelled and stops on the terminal
        // event, removing the control.
        let reply = timeout(
            Duration::from_secs(15),
            facade.cancel(&run_id, "lease settlement race"),
        )
        .await
        .expect("the cancel reply must stay bounded");
        assert!(
            reply.is_ok(),
            "the cancel machinery must complete on the healthy stream, got {reply:?}"
        );
        // The oneshot fires at persist success, the terminal stop latches a
        // few statements later — poll briefly instead of asserting inline.
        timeout(Duration::from_secs(5), async {
            loop {
                if control.worker_stop.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the terminal Cancelled event must have stopped the event worker");

        // Only now does the parked provider return; the run task observes the
        // cancelled checkpoint and the agent worker must settle afterwards.
        release_test_provider(&control, &chat_release, true).await;
        timeout(Duration::from_secs(10), async {
            loop {
                if control.agent_done_flag.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the agent worker must settle after the provider returns (lease holder \
                 diagnosis: agent_done={}, worker_done={}, event_failed={}, worker_stop={}, \
                 pending_events={})",
                control.agent_done_flag.load(Ordering::Acquire),
                control.worker_done_flag.load(Ordering::Acquire),
                control.event_failed.load(Ordering::Acquire),
                control.worker_stop.load(Ordering::Acquire),
                control.pending_events.load(Ordering::Acquire),
            )
        });
        let agent_done_at_settle = control.agent_done_flag.load(Ordering::Acquire);
        let worker_done_at_settle = control.worker_done_flag.load(Ordering::Acquire);
        let record_state = durable_record(&services, &run_id).lifecycle_state;
        // Release the test's control Arc so the only remaining lease holder
        // can be the runtime itself (the 9814 pattern).
        drop(control);
        let shutdown = timeout(Duration::from_secs(30), facade.shutdown()).await;
        match shutdown {
            Ok(Ok(())) => {}
            other => panic!(
                "shutdown must drain every lease after the cancel settles \
                 (agent_done_at_settle={agent_done_at_settle}, \
                 worker_done_at_settle={worker_done_at_settle}, record_state={record_state:?}, \
                 outcome={other:?})",
            ),
        }
    }

    /// Repeating an accepted cancellation must not assert a success the first
    /// attempt has not earned: while the first cancel's mandatory projection
    /// is still blocked, a second cancel may either report the honest
    /// undecided state or wait for it — it must not return Ok while the
    /// durable record is untouched (2026-11-15 执行书 §三 rule 1).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn repeated_cancel_ok_requires_settled_projection() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        let first = {
            let facade = Arc::clone(&facade);
            let run_id = run_id.clone();
            tokio::spawn(async move {
                timeout(
                    Duration::from_secs(20),
                    facade.cancel(&run_id, "first cancellation"),
                )
                .await
            })
        };
        timeout(Duration::from_secs(5), faults.wait_until_blocked())
            .await
            .expect("the first cancel's projection must be blocked before its SQL write");

        let second = timeout(
            Duration::from_secs(15),
            facade.cancel(&run_id, "repeat while the first projection is unsettled"),
        )
        .await
        .expect("the repeated cancel reply must stay bounded");
        let record = durable_record(&services, &run_id);
        assert!(
            second.is_err(),
            "a repeated cancel must not report Ok while the first cancel's \
             projection is not durable (record state {:?}), got {second:?}",
            record.lifecycle_state
        );
        assert!(
            record.lifecycle_state == RunLifecycleState::Running,
            "no projection may claim the record while blocked, got {:?}",
            record.lifecycle_state
        );

        faults.release();
        let first = first
            .await
            .expect("the first cancel task must not panic")
            .expect("the first cancel reply must stay bounded");
        assert!(
            first.is_err(),
            "the blocked first cancel must report the honest undecided state"
        );
        release_test_provider(&control, &chat_release, true).await;
        timeout(Duration::from_secs(10), async {
            loop {
                if durable_record(&services, &run_id).lifecycle_state
                    == RunLifecycleState::Cancelled
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the released projections must settle the record to Cancelled");
        assert!(
            control
                .cancellation_persist_waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "settled waiters must not linger in the waiters registry"
        );
        // No facade.shutdown() here, matching the 9718 contract test: the
        // worker's terminal stop removes the control while the agent worker
        // can still hold its controller lease, and shutdown's lease drain
        // then times out on a lease the cancel path never got to release.
        // That settlement race is registered as its own 2026-11-15 finding.
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_waits_for_claimed_terminal_event_to_be_persisted() {
        let (facade, services, directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let action = ActionSummary {
            run_id: format!("agent:{}:tool:call-3", control.trace_id),
            action_id: "call-3".to_string(),
            tool_name: "effectful-tool".to_string(),
            reason: "uncertain side effect requires operator recovery".to_string(),
        };
        let messages = tool_conversation("effectful-tool", "call-3");
        {
            let mut snapshot = control.snapshot.lock().await;
            snapshot.pending_action = Some(action.clone());
            snapshot.messages = messages.clone();
        }
        let prepared = facade
            .prepare_runtime_event(
                &control,
                PendingEvent {
                    state: RunLifecycleState::Running,
                    kind: RuntimeEventKind::ToolCompleted {
                        action_id: "call-3".to_string(),
                        tool_name: "effectful-tool".to_string(),
                        output: "done".to_string(),
                        is_error: false,
                    },
                    ecc: None,
                    action_id: Some("call-3".to_string()),
                },
            )
            .await;
        let work = control
            .event_work(true)
            .expect("the run budget should admit the recovery event")
            .expect("managed mode supplies an event permit");
        facade
            .persist_runtime_event(&control, &prepared, Some(&work))
            .await
            .expect("the original action and messages should persist");
        drop(work);

        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        release_test_provider(&control, &chat_release, true).await;
        timeout(Duration::from_secs(5), faults.wait_until_blocked())
            .await
            .expect("the terminal event must be blocked before its SQL write");
        assert!(control.terminal_claimed.load(Ordering::Acquire));
        assert_eq!(
            control.snapshot.lock().await.state,
            RunLifecycleState::Running
        );
        assert!(matches!(
            facade.cancel(&run_id, "public cancellation").await,
            Err(RuntimeFacadeError::Claw(ClawError::Config(message)))
                if message.contains("already terminal")
        ));

        let hook = Arc::new(ShutdownSnapshotHook {
            reached: Notify::new(),
            release: Notify::new(),
            terminal_waiting: Notify::new(),
            pause_terminal: false,
        });
        *facade.shutdown_snapshot_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let shutting_facade = Arc::clone(&facade);
        let mut shutdown = tokio::spawn(async move { shutting_facade.shutdown().await });
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .expect("shutdown must observe the still-running snapshot");
        hook.release.notify_one();
        let returned_early = timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut shutdown => Some(result),
                () = hook.terminal_waiting.notified() => None,
            }
        })
        .await
        .expect("shutdown must either enter terminal-event waiting or return");
        if let Some(result) = returned_early {
            faults.release();
            panic!("shutdown returned before the terminal event was durable: {result:?}");
        }
        assert!(!shutdown.is_finished());
        let before = durable_record(&services, &run_id);
        assert_eq!(before.lifecycle_state, RunLifecycleState::Running);
        assert_eq!(before.recovery_action, Some(action.clone()));
        assert_eq!(before.messages, messages);

        let database_path = directory.path().join("memory.sqlite3");
        drop(control);
        faults.release();
        timeout(Duration::from_secs(10), shutdown)
            .await
            .expect("shutdown should finish after the terminal event persists")
            .expect("shutdown task should not panic")
            .expect("the durable terminal event should allow shutdown");
        drop(facade);
        drop(services);
        let reopened = crate::SessionManager::open(&database_path).await.unwrap();
        let after = reopened
            .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.lifecycle_state, RunLifecycleState::Failed);
        assert_eq!(after.recovery_action, Some(action));
        assert_eq!(after.messages, messages);
        reopened.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_checks_deadline_when_terminal_events_are_already_drained() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        release_test_provider(&control, &chat_release, true).await;
        timeout(Duration::from_secs(5), faults.wait_until_blocked())
            .await
            .expect("the terminal event must be blocked before its SQL write");
        assert!(control.terminal_claimed.load(Ordering::Acquire));

        let hook = Arc::new(ShutdownSnapshotHook {
            reached: Notify::new(),
            release: Notify::new(),
            terminal_waiting: Notify::new(),
            pause_terminal: true,
        });
        *facade.shutdown_snapshot_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let grace = Duration::from_secs(2);
        let shutting_facade = Arc::clone(&facade);
        let shutdown =
            tokio::spawn(async move { shutting_facade.shutdown_with_deadline(grace).await });
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .expect("shutdown must observe the still-running snapshot");
        assert_eq!(
            control.snapshot.lock().await.state,
            RunLifecycleState::Running
        );
        assert!(!control.cancelled.load(Ordering::Acquire));
        hook.release.notify_one();
        timeout(Duration::from_secs(5), hook.terminal_waiting.notified())
            .await
            .expect("shutdown must enter the already-terminal branch");
        // Shutdown started before this observation, so its deadline cannot be later.
        let expired_by = TokioInstant::now() + grace;
        faults.release();
        assert!(facade.flush_pending_events().await);
        assert_eq!(
            control.snapshot.lock().await.state,
            RunLifecycleState::Failed
        );
        assert!(!control.cancelled.load(Ordering::Acquire));
        drop(control);
        tokio::time::sleep_until(expired_by).await;
        hook.release.notify_one();
        let result = timeout(Duration::from_secs(5), shutdown)
            .await
            .expect("shutdown must respect its expired deadline")
            .expect("shutdown task should not panic");
        assert!(
            matches!(
                &result,
                Err(RuntimeFacadeError::Claw(ClawError::Execution(message)))
                    if message.contains("terminal event is still pending")
            ),
            "unexpected shutdown result: {result:?}"
        );
        assert_eq!(
            durable_record(&services, &run_id).lifecycle_state,
            RunLifecycleState::Failed
        );
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Quiescing);

        *facade.shutdown_snapshot_hook.lock().unwrap() = None;
        facade.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_does_not_hide_recovery_after_its_snapshot() {
        let (facade, services, directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let run_id = control.run_id.clone();
        let graph_run_id = format!("agent:{}:tool:call-recovery", control.trace_id);
        let hook = Arc::new(ShutdownSnapshotHook {
            reached: Notify::new(),
            release: Notify::new(),
            terminal_waiting: Notify::new(),
            pause_terminal: false,
        });
        *facade.shutdown_snapshot_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let shutting_facade = Arc::clone(&facade);
        let shutdown = tokio::spawn(async move { shutting_facade.shutdown().await });
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .expect("shutdown must observe the still-running snapshot");

        let sequence = control.snapshot.lock().await.sequence;
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::RecoveryRequired,
            kind: RuntimeEventKind::RecoveryRequired {
                action_id: "call-recovery".to_string(),
                tool_name: "effectful-tool".to_string(),
            },
            ecc: None,
            action_id: Some(graph_run_id.clone()),
        }));
        wait_for_sequence(&control, sequence + 1).await;
        hook.release.notify_one();
        let result = timeout(Duration::from_secs(5), shutdown)
            .await
            .expect("shutdown should report the recovery requirement")
            .expect("shutdown task should not panic");
        assert!(matches!(
            result,
            Err(RuntimeFacadeError::Claw(ClawError::RecoveryRequired {
                run_id: recovery_run_id,
                action_id,
                tool_name,
                ..
            })) if recovery_run_id == graph_run_id
                && action_id == "call-recovery"
                && tool_name == "effectful-tool"
        ));
        let record = durable_record(&services, &run_id);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        assert_eq!(record.recovery_action.unwrap().run_id, graph_run_id);

        *facade.shutdown_snapshot_hook.lock().unwrap() = None;
        assert!(
            !facade.stop_control_worker_and_wait(&control).await,
            "the parked provider still owns work, so the control cannot retire"
        );
        release_test_provider(&control, &chat_release, true).await;
        assert!(facade.stop_control_worker_and_wait(&control).await);
        let database_path = directory.path().join("memory.sqlite3");
        drop(control);
        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        let reopened = crate::SessionManager::open(&database_path).await.unwrap();
        let after = reopened
            .get_request_by_run(RUNTIME_NAMESPACE, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.lifecycle_state, RunLifecycleState::RecoveryRequired);
        assert_eq!(after.recovery_action.unwrap().run_id, graph_run_id);
        reopened.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_does_not_hide_terminal_event_compensation_failure() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(escalated_cycle(&control)),
            },
            ecc: None,
            action_id: None,
        }));
        timeout(Duration::from_secs(5), faults.wait_until_blocked())
            .await
            .expect("the earlier event must block before its SQL write");
        release_test_provider(&control, &chat_release, true).await;
        assert!(control.terminal_claimed.load(Ordering::Acquire));

        let hook = Arc::new(ShutdownSnapshotHook {
            reached: Notify::new(),
            release: Notify::new(),
            terminal_waiting: Notify::new(),
            pause_terminal: false,
        });
        *facade.shutdown_snapshot_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let shutting_facade = Arc::clone(&facade);
        let shutdown = tokio::spawn(async move { shutting_facade.shutdown().await });
        timeout(Duration::from_secs(5), hook.reached.notified())
            .await
            .expect("shutdown must observe the still-running snapshot");
        hook.release.notify_one();
        timeout(Duration::from_secs(5), hook.terminal_waiting.notified())
            .await
            .expect("shutdown must wait for the claimed terminal event");
        faults
            .arm(&[
                crate::session::LifecycleWriteFault::FailBeforeSql,
                crate::session::LifecycleWriteFault::FailBeforeSql,
                crate::session::LifecycleWriteFault::FailBeforeSql,
                crate::session::LifecycleWriteFault::FailBeforeSql,
            ])
            .unwrap();
        let result = timeout(Duration::from_secs(10), shutdown)
            .await
            .expect("shutdown must report failed persistence")
            .expect("shutdown task should not panic");
        assert!(matches!(
            result,
            Err(RuntimeFacadeError::Claw(ClawError::Execution(message)))
                if message.contains("terminal event compensation failed")
                    || message.contains("terminal event was not durably committed")
        ));
        timeout(Duration::from_secs(10), async {
            while !control.worker_done_flag.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the failed event worker must finish compensation");
        assert!(control.event_compensation_failed.load(Ordering::Acquire));
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Quiescing);
        assert_eq!(
            durable_record(&services, &control.run_id).lifecycle_state,
            RunLifecycleState::Running
        );

        faults.clear();
        *facade.shutdown_snapshot_hook.lock().unwrap() = None;
        drop(control);
        facade
            .shutdown()
            .await
            .expect("shutdown may complete only after compensation can persist");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn unsettled_event_receipt_quiesces_without_compensation_write() {
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;
        let before = durable_record(&services, &control.run_id);
        let error = ClawError::Execution(
            "WAL reservation settlement remains pending: test accounting contention".to_string(),
        );
        facade
            .enter_event_recovery(&control, &error, before.last_sequence + 1, true)
            .await;
        control.worker_stop_notify.notify_one();
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Quiescing);
        assert!(control.event_compensation_failed.load(Ordering::Acquire));
        let after = durable_record(&services, &control.run_id);
        assert_eq!(after.last_sequence, before.last_sequence);
        assert_eq!(after.lifecycle_state, before.lifecycle_state);
        assert_eq!(control.snapshot.lock().await.sequence, before.last_sequence);
        release_test_provider(&control, &chat_release, true).await;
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
        let (facade, services, _directory, control, chat_release, _calls) =
            test_facade_with_parked_agent().await;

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
        let work = control
            .event_work(true)
            .expect("the run budget should admit the recovery event")
            .expect("managed mode supplies an event permit");
        facade
            .persist_runtime_event(&control, &prepared, Some(&work))
            .await
            .expect("the tool completion should persist");
        drop(work);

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
                            content: "final answer".to_string().into(),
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
        let work = control
            .event_work(true)
            .expect("the run budget should admit the recovery event")
            .expect("managed mode supplies an event permit");
        facade
            .persist_runtime_event(&control, &completed, Some(&work))
            .await
            .expect("the completion should persist");
        drop(work);

        let mut expected = conversation;
        expected.push(Message {
            role: claw_api::Role::Assistant,
            content: "final answer".to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        });
        assert_eq!(control.snapshot.lock().await.messages, expected);
        assert_eq!(
            durable_record(&services, &control.run_id).messages,
            expected
        );

        release_test_provider(&control, &chat_release, true).await;
        drop(control);
        facade
            .shutdown()
            .await
            .expect("ownership regression run should shut down cleanly");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_preserves_control_until_original_budget_work_settles() {
        let (facade, _services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        let budget = control.task_budget.clone().unwrap();
        let checkpoint = budget.checkpoint().unwrap();
        let run_id = control.run_id.clone();
        let original_control = Arc::downgrade(&control);
        let work = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        drop(control);

        let first = facade.shutdown().await;
        let controls_before_release = facade.controls.read().await.len();
        let preserved = facade
            .controls
            .read()
            .await
            .get(&run_id)
            .is_some_and(|control| Weak::ptr_eq(&original_control, &Arc::downgrade(control)));
        let active_work_before_release = budget.active_work();
        let phase_before_release = *facade.phase.borrow();
        let after_shutdown = budget.checkpoint();
        let calls_before_release = calls.load(Ordering::Acquire);

        // Release the real work and finish shutdown before asserting the failure.
        drop(work);
        release.notify_one();
        let retry = facade.shutdown().await;
        eprintln!(
            "shutdown_retained_work_diagnostics {}",
            serde_json::json!({
                "first_error": first.as_ref().err().map(ToString::to_string),
                "controls_before_release": controls_before_release,
                "original_control_preserved": preserved,
                "active_work_before_release": active_work_before_release,
                "active_work_after_release": budget.active_work(),
                "retry_error": retry.as_ref().err().map(ToString::to_string),
                "available_permits_after_retry": facade.run_slots.snapshot().available_active,
                "provider_calls": calls.load(Ordering::Acquire),
            })
        );
        retry.expect("settled original work must permit a safe shutdown retry");
        assert!(
            first.is_err(),
            "live work must prevent a successful shutdown"
        );
        assert!(active_work_before_release > 0);
        assert!(
            preserved,
            "shutdown must retain the original control while its work remains"
        );
        assert_eq!(controls_before_release, 1);
        assert_eq!(phase_before_release, LifecyclePhase::Quiescing);
        let after_shutdown = after_shutdown.unwrap();
        assert_eq!(after_shutdown.received_at_utc, checkpoint.received_at_utc);
        assert_eq!(after_shutdown.deadline_utc, checkpoint.deadline_utc);
        assert_eq!(after_shutdown.limits, checkpoint.limits);
        assert!(after_shutdown.cancelled);
        assert_eq!(calls_before_release, 1);
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert_eq!(budget.active_work(), 0);
        assert_eq!(
            facade.run_slots.snapshot().available_active,
            facade.run_capacity
        );
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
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
            work: None,
            completed: None,
            _pending: Arc::new(PendingEventGuard::new(
                Arc::clone(&pending_events),
                Arc::clone(&flush_notify),
                1,
            )),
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
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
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
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn exhausted_event_persistence_stops_agent_and_converges_recovery_snapshot() {
        let chat_release = Arc::new(Notify::new());
        let (facade, services, _directory) =
            test_facade_with_chat_notification(None, Some(Arc::clone(&chat_release))).await;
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
        release_test_provider(&control, &chat_release, false).await;
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);

        drop(control);
        facade
            .shutdown()
            .await
            .expect("durably recovered event failure should allow clean shutdown");
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_write_pause_keeps_single_persisted_terminal() {
        let (facade, services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        let faults = services.session_manager().test_lifecycle_write_faults();
        faults
            .arm(&[crate::session::LifecycleWriteFault::BlockBeforeSql])
            .unwrap();
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Failed,
            kind: RuntimeEventKind::Failed {
                error: RuntimeErrorInfo::from_error(&ClawError::Provider(
                    "injected terminal failure".into()
                ))
            },
            action_id: None,
            ecc: None,
        }));
        timeout(Duration::from_secs(2), faults.wait_until_blocked())
            .await
            .unwrap();
        let cancellation = {
            let facade = Arc::clone(&facade);
            let run_id = control.run_id.clone();
            tokio::spawn(async move { facade.cancel(&run_id, "racing failed write").await })
        };
        wait_for_flag(&control.cancelled).await;
        faults.release();
        let cancellation = timeout(Duration::from_secs(10), cancellation)
            .await
            .unwrap()
            .unwrap();
        release.notify_one();
        wait_for_flag(&control.agent_done_flag).await;
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_pending_events(&facade, &control).await;
        let record = durable_record(&services, &control.run_id);
        assert!(matches!(
            record.lifecycle_state,
            RunLifecycleState::Failed | RunLifecycleState::Cancelled
        ));
        if record.lifecycle_state == RunLifecycleState::Cancelled {
            assert!(
                cancellation.is_ok(),
                "cancelled winner must be acknowledged: {cancellation:?}"
            );
        } else {
            assert!(
                matches!(cancellation, Err(RuntimeFacadeError::Claw(ClawError::Config(ref reason))) if reason.contains("already terminal")),
                "failed winner must be reported without a false timeout: {cancellation:?}"
            );
        }
        let events = services
            .session_manager()
            .runtime_events_since(RUNTIME_NAMESPACE, &record.thread_id, &record.request_id, 0)
            .await
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event.state,
                    RunLifecycleState::Failed | RunLifecycleState::Cancelled
                ))
                .count(),
            1
        );
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert!(
            record
                .messages
                .iter()
                .all(|message| message.role != claw_api::Role::Assistant)
        );
        drop(control);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn failed_commit_then_old_worker_resume_commits_nothing() {
        let (facade, services, _directory, control, release, calls) =
            test_facade_with_parked_agent().await;
        let memories = services.memory().count().await.unwrap();
        assert!(control.send_event(PendingEvent {
            state: RunLifecycleState::Failed,
            kind: RuntimeEventKind::Failed {
                error: RuntimeErrorInfo::from_error(&ClawError::Provider(
                    "injected terminal failure".into()
                ))
            },
            action_id: None,
            ecc: None,
        }));
        wait_for_flag(&control.worker_done_flag).await;
        wait_for_pending_events(&facade, &control).await;
        let before = durable_record(&services, &control.run_id);
        assert_eq!(before.lifecycle_state, RunLifecycleState::Failed);
        assert!(control.task_budget.as_ref().unwrap().is_cancelled());
        release.notify_one();
        wait_for_flag(&control.agent_done_flag).await;
        assert!(!control.send_event(PendingEvent {
            state: RunLifecycleState::CompletedPendingAck,
            kind: RuntimeEventKind::Completed {
                message: Message {
                    role: claw_api::Role::Assistant,
                    content: "late result".into(),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None
                }
            },
            action_id: None,
            ecc: None,
        }));
        let after = durable_record(&services, &control.run_id);
        assert_eq!(after.lifecycle_state, before.lifecycle_state);
        assert_eq!(after.last_sequence, before.last_sequence);
        assert_eq!(after.messages, before.messages);
        assert_eq!(after.ack_required, before.ack_required);
        assert_eq!(after.recovery_action, before.recovery_action);
        assert_eq!(services.memory().count().await.unwrap(), memories);
        assert_eq!(calls.load(Ordering::Acquire), 1);
        drop(control);
        facade.shutdown().await.unwrap();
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
        control.fail_event_stream("test event stream failure", None);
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
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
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
                crate::session::LifecycleWriteFault::FailBeforeSql,
            ])
            .expect("the bounded supervisor fault script should be accepted");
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
        // Both supervisors can compensate; storage recovers only after they settle.
        wait_for_flag(&control.agent_done_flag).await;
        wait_for_pending_events(&facade, &control).await;
        assert_eq!(facade.diagnostic_slots.snapshot().active, 0);
        faults.clear();

        let record = services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, &accepted.run_id)
            .await
            .expect("durable request should remain queryable")
            .expect("durable request should exist");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Accepted);
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Quiescing);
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
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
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
            .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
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
            .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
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
        let error = match error {
            crate::session::ManagedEventError::NotCommitted(error)
            | crate::session::ManagedEventError::Incomplete(error) => error,
        };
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
        assert_eq!(*facade.phase.borrow(), LifecyclePhase::Closed);
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);
        assert_eq!(facade.pending_events.load(Ordering::Acquire), 0);
    }

    /// Cancellation race, properties 2 and 5, pinned deterministically: a
    /// provider call parked past its caller registers its teardown in the
    /// run's `provider_abort` slot, and the takeover path that reaps that slot
    /// must release the run's admission slot together with the work
    /// reservations it held, and must never compensate the uncertain call by
    /// calling the provider again - the dependency row stays recoverable for
    /// the operator. The sequencing comes from the parked provider itself
    /// (`chat_entered` before the takeover, the awaited teardown after it), so
    /// the test has no timing-dependent sleeps.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn takeover_of_parked_provider_call_releases_slot_and_never_resends() {
        use sqlx::Connection;

        let (facade, _services, directory, control, _chat_release, calls) =
            test_facade_with_parked_agent().await;
        // The fixture returns only after the provider's single call is parked
        // in flight, so exactly one call has happened and the run holds one
        // admission slot.
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert_eq!(facade.run_slots.snapshot().active, 1);

        facade
            .shutdown_control_after_grace(&control, TokioInstant::now() + Duration::from_secs(30))
            .await
            .expect("takeover must durably compensate and tear down the parked run");

        // Property 5: the uncertain call is settled by its durable
        // dependency row, never by a second provider call.
        assert_eq!(calls.load(Ordering::Acquire), 1);
        let mut observer = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("memory.sqlite3")),
        )
        .await
        .unwrap();
        let statuses: Vec<(String,)> = sqlx::query_as(
            "SELECT status FROM runtime_dependency_work WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(RUNTIME_NAMESPACE)
        .bind(&control.request.thread_id)
        .bind(&control.request.request_id)
        .fetch_all(&mut observer)
        .await
        .unwrap();
        observer.close().await.unwrap();
        assert_eq!(
            statuses.len(),
            1,
            "the parked call must leave exactly one dependency row"
        );
        assert!(
            statuses[0].0 == "prepared" || statuses[0].0 == "uncertain",
            "the dependency row must stay recoverable for the operator, got {:?}",
            statuses[0].0
        );

        // Property 2: because the worker registered its teardown, the takeover
        // awaited its death and its uncertain-marker write, so every work
        // reservation is gone: the budget holds no active work and the run
        // slot returns to the pool.
        let budget = control
            .task_budget
            .as_ref()
            .expect("run budget should exist");
        timeout(Duration::from_secs(10), async {
            while budget.snapshot().active_work != 0 || facade.run_slots.snapshot().active != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the takeover must release the active work and the run slot");
        assert_eq!(facade.run_capacity().2, facade.run_capacity().0);
        // The takeover removed the control; dropping this handle also releases
        // the run's runtime lease so the final shutdown drains cleanly.
        drop(control);
        facade.shutdown().await.unwrap();
    }

    /// Facade-level ACK guard: only rows actually awaiting acknowledgment may
    /// pass `acknowledge`, and a refusal must leave the durable ledger
    /// untouched. The legal direction - a `CompletedPendingAck` row
    /// transitioning to `Completed` with `ack_required` cleared - is pinned by
    /// `managed_ack_abandoned_waiter_keeps_control_and_locks_through_receipt`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn managed_ack_rejects_runs_not_awaiting_acknowledgment() {
        let (facade, services, _directory, _entered, _release, _limiter) =
            test_managed_event_facade().await;
        let run_id =
            seed_managed_cancel_request(&facade, &services, "ack-illegal", "ack-illegal-trace")
                .await;
        async fn read(services: &Arc<RuntimeServices>, request_id: &str) -> crate::RequestRecord {
            services
                .session_manager()
                .get_request(RUNTIME_NAMESPACE, "fault-thread", request_id)
                .await
                .expect("the seeded request should stay readable")
                .expect("the seeded request should exist")
        }

        // Accepted: a seeded claim that never awaited an acknowledgment must
        // not acknowledge.
        let before = read(&services, "ack-illegal").await;
        assert_eq!(before.lifecycle_state, RunLifecycleState::Accepted);
        let error = facade
            .acknowledge(&run_id)
            .await
            .expect_err("a claim not awaiting acknowledgment must not acknowledge");
        assert!(
            matches!(
                &error,
                RuntimeFacadeError::Claw(ClawError::Config(message))
                    if message.contains("not awaiting acknowledgment")
            ),
            "unexpected rejection: {error:?}"
        );
        let after = read(&services, "ack-illegal").await;
        assert_eq!(after.lifecycle_state, RunLifecycleState::Accepted);
        assert_eq!(after.last_sequence, before.last_sequence);
        assert_eq!(after.ack_required, before.ack_required);

        // Failed: the takeover path parks a run here without any
        // acknowledgment step, and a stale or mistaken ACK must not flip the
        // terminal row to Completed.
        let failed_sequence = after.last_sequence + 1;
        services
            .session_manager()
            .test_permitted_lifecycle(crate::RequestLifecycleUpdate {
                namespace: RUNTIME_NAMESPACE,
                thread_id: "fault-thread",
                request_id: "ack-illegal",
                lifecycle_state: RunLifecycleState::Failed,
                sequence: failed_sequence,
                messages: &after.messages,
                ack_required: false,
                recovery_action: None,
            })
            .await
            .expect("the seeded failure should persist");
        let error = facade
            .acknowledge(&run_id)
            .await
            .expect_err("a failed request must not acknowledge");
        assert!(
            matches!(
                &error,
                RuntimeFacadeError::Claw(ClawError::Config(message))
                    if message.contains("not awaiting acknowledgment")
            ),
            "unexpected rejection: {error:?}"
        );
        let record = read(&services, "ack-illegal").await;
        assert_eq!(record.lifecycle_state, RunLifecycleState::Failed);
        assert_eq!(record.last_sequence, failed_sequence);
        assert!(!record.ack_required);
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

    #[tokio::test]
    async fn manual_compression_no_savings_keeps_session_timestamp_and_budget() {
        let (facade, services, _directory) = test_facade().await;
        let mut profile = facade.agent_tool_profile("default-agent").await.unwrap();
        profile.enabled_tools = Some(std::collections::BTreeSet::new());
        services
            .session_manager()
            .update_agent_tool_profile("default-agent", &profile)
            .await
            .unwrap();
        facade.tool_profiles.write().await.clear();
        let messages = vec![Message {
            role: claw_api::Role::User,
            content: "inspect".into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }];
        facade
            .save_session_messages("fault-thread", &messages)
            .await
            .unwrap();
        let (before, preview) = facade
            .session_context_preview("fault-thread")
            .await
            .unwrap();
        let compressed = facade
            .compress_session_to_fit("fault-thread")
            .await
            .unwrap();
        let after = facade.get_session("fault-thread").await.unwrap().unwrap();
        assert_eq!(compressed.budget, preview);
        assert_eq!(compressed.messages, messages);
        assert_eq!(compressed.before_tokens, compressed.after_tokens);
        assert_eq!(before.updated_at, after.updated_at);
        facade.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn independent_review_periodic_media_collection_crosses_pressure_band_without_manual_gc()
    {
        use claw_api::storage_budget::{StorageClass, StorageDemand, commit_storage_reservation};

        // Construct the facade only after publishing the fixture: construction
        // starts the periodic worker, so its timer must share the test's origin.
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config.agent.stream = false;
        let media_limit = config.runtime.resources.storage.graph_db_bytes / 4;
        assert_eq!(media_limit, 32 * 1024 * 1024);
        let services = Arc::new(
            RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
                .await
                .unwrap(),
        );
        let provider: Arc<dyn Provider> = Arc::new(NeverProvider {
            chat_entered: None,
            chat_release: None,
            calls: None,
        });
        let factory_provider = provider.clone();
        let controller = Arc::new(
            RuntimeController::new(
                root.join("config.toml"),
                config,
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(factory_provider.clone())),
            )
            .unwrap(),
        );
        let protected = "ffffffffffffffffffffffffffffffff";
        services
            .session_manager()
            .ensure_session("pressure-thread", "Pressure")
            .await
            .unwrap();
        services
            .session_manager()
            .save_messages(
                "pressure-thread",
                &[claw_api::Message {
                    role: claw_api::Role::User,
                    content: format!("Keep {protected}").into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();
        let data = vec![29_u8; 80 * 1024];
        let bytes = data.len() as u64;
        let media_root = services.data_root().join("media");
        assert!(media_root.is_dir());
        let limiter = services.storage_limiter();
        let mut publication = limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: 370 * bytes,
            }])
            .await
            .unwrap();
        for index in 0..369 {
            std::fs::write(media_root.join(format!("{index:032x}.bin")), &data).unwrap();
        }
        let protected_path = media_root.join(format!("{protected}.bin"));
        std::fs::write(&protected_path, &data).unwrap();
        commit_storage_reservation(publication.as_mut())
            .await
            .unwrap();
        let initial = services.storage_status().await.unwrap();
        assert_eq!(initial.media_file_bytes, 370 * bytes);
        assert!(initial.media_file_bytes * 10 >= media_limit * 9);
        assert!(
            services
                .session_manager()
                .references_media(protected)
                .await
                .unwrap()
        );
        let started = std::time::Instant::now();
        let facade = RuntimeFacade::new(controller, services.clone());
        assert_eq!(facade.maintenance_status().attempts, 0);
        facade.initialize().await.unwrap();

        for tick in 1_u64..=2 {
            let observed = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let status = facade.maintenance_status();
                    if status.attempts >= tick {
                        break status;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the original periodic worker must make another real-clock attempt");
            assert_eq!(observed.attempts, tick);
            assert_eq!(observed.failures, 0, "{:?}", observed.last_error);
            let report = observed.last_media.unwrap();
            assert_eq!(report.removed_objects, 0);
            assert_eq!(report.removed_orphan_files, 32);
            assert_eq!(report.removed_file_bytes, 32 * bytes);
            assert!(!report.busy);
            let actual = services.storage_status().await.unwrap();
            assert_eq!(actual.media_file_bytes, (370 - tick * 32) * bytes);
            assert_eq!(std::fs::read(&protected_path).unwrap(), data);
            assert!(
                services
                    .session_manager()
                    .references_media(protected)
                    .await
                    .unwrap()
            );
            if tick == 1 {
                assert!(started.elapsed() >= Duration::from_secs(5));
                assert!(actual.media_file_bytes * 10 < media_limit * 9);
                assert!(actual.media_file_bytes * 4 > media_limit * 3);
            } else {
                assert!(started.elapsed() >= Duration::from_secs(10));
                assert!(actual.media_file_bytes * 4 <= media_limit * 3);
            }
        }

        // Use the same ordinary reservation and actual file-publication path as
        // the quota regression; an operation guard keeps GC out of publication.
        let operation = services
            .checkpoint_store()
            .try_collection_lock()
            .await
            .unwrap()
            .unwrap();
        let mut publication = limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes,
            }])
            .await
            .unwrap();
        let published_path = media_root.join("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.bin");
        std::fs::write(&published_path, &data).unwrap();
        commit_storage_reservation(publication.as_mut())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&published_path).unwrap(), data);
        assert_eq!(
            services.storage_status().await.unwrap().media_file_bytes,
            307 * bytes
        );
        assert_eq!(std::fs::read(&protected_path).unwrap(), data);
        drop(operation);
        facade.shutdown().await.unwrap();
    }
}
