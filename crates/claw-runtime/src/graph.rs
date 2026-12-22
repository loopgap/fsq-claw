//! Durable, bounded execution graph for agent tool actions.
//!
//! The graph deliberately uses a fixed enum rather than dynamically loaded
//! nodes. That keeps the hot path allocation-light and makes every persisted
//! state transition auditable on embedded targets.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use claw_api::budget::{
    BudgetCheckpoint, BudgetPhase, ResourceLimits, TaskBudget, WorkReservation,
};
use claw_api::{
    Action, ClawError, ExecutionRequest, ExecutionResult, ExecutionState, PolicyDecision,
    ToolActionQuery, ToolCompletionEvidence, ToolRecoveryCapabilities, ToolSemantics,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Instant;
use tokio::sync::{Mutex, Semaphore, broadcast};

use crate::ExecutionKernel;

pub const GRAPH_VERSION: u32 = 2;

pub type RunId = String;
pub type ThreadId = String;
type RunLock = Mutex<()>;
type RunLocks = Arc<Mutex<HashMap<RunId, Weak<RunLock>>>>;
type RunCancellations = Arc<Mutex<HashMap<RunId, Weak<RunCancellation>>>>;

pub(crate) struct RunCancellation {
    pub(crate) cancelled: StdMutex<bool>,
    reason: StdMutex<Option<String>>,
    audit_done: AtomicBool,
    running: AtomicBool,
    settled: AtomicBool,
    budget: TaskBudget,
    owner: Option<GraphOwner>,
    write: StdMutex<GraphWriteProgress>,
}

/// Observed writer phase; these measurements never authorize or recover an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphWriteStage {
    OperationLock,
    GraphWriteLock,
    LedgerReservation,
    SqliteConnection,
    SqliteBegin,
    SqliteWrite,
    SqliteCommit,
    SqliteRollback,
    WalSettlement,
}

/// One completed phase, measured on the writer's monotonic clock.
#[derive(Debug, Clone, Serialize)]
pub struct GraphWriteStageDuration {
    pub stage: GraphWriteStage,
    pub elapsed_us: u64,
}

/// Current write or last write summary while the original graph worker is alive.
#[derive(Debug, Clone, Serialize)]
pub struct GraphWriteDiagnostic {
    pub observed_at: DateTime<Utc>,
    pub run_id: String,
    /// Unknown until cancellation loads its original checkpoint.
    pub action_id: Option<String>,
    /// Action-only writes have no checkpoint sequence and report `None`.
    pub sequence: Option<u64>,
    pub stage: GraphWriteStage,
    pub elapsed_us: u64,
    pub stage_elapsed_us: u64,
    /// The observed write scope ended; this is not a successful-commit verdict.
    pub finished: bool,
    pub stages: Vec<GraphWriteStageDuration>,
    pub stages_truncated: bool,
}

/// Bounded live observations captured before the facade reads durable diagnostics.
#[derive(Debug, Clone, Serialize)]
pub struct GraphWriteDiagnosticPage {
    pub observed_at: DateTime<Utc>,
    pub writes: Vec<GraphWriteDiagnostic>,
    pub truncated: bool,
}

const MAX_GRAPH_WRITE_DIAGNOSTICS: usize = 16;
const MAX_GRAPH_WRITE_STAGES: usize = 9;

#[derive(Default)]
struct GraphWriteProgress {
    generation: u64,
    current: Option<ObservedGraphWrite>,
}

struct ObservedGraphWrite {
    run_id: String,
    action_id: Option<String>,
    sequence: Option<u64>,
    started: Instant,
    stage_started: Instant,
    finished: Option<Instant>,
    stage: GraphWriteStage,
    stages: Vec<GraphWriteStageDuration>,
    stages_truncated: bool,
}

fn elapsed_micros(start: Instant, end: Instant) -> u64 {
    u64::try_from(end.saturating_duration_since(start).as_micros()).unwrap_or(u64::MAX)
}

impl ObservedGraphWrite {
    fn finish_stage(&mut self, now: Instant) {
        if self.stages.len() < MAX_GRAPH_WRITE_STAGES {
            self.stages.push(GraphWriteStageDuration {
                stage: self.stage,
                elapsed_us: elapsed_micros(self.stage_started, now),
            });
        } else {
            self.stages_truncated = true;
        }
    }

    fn diagnostic(&self, now: Instant) -> GraphWriteDiagnostic {
        let end = self.finished.unwrap_or(now);
        GraphWriteDiagnostic {
            observed_at: Utc::now(),
            run_id: self.run_id.clone(),
            action_id: self.action_id.clone(),
            sequence: self.sequence,
            stage: self.stage,
            elapsed_us: elapsed_micros(self.started, end),
            stage_elapsed_us: elapsed_micros(self.stage_started, end),
            finished: self.finished.is_some(),
            stages: self.stages.clone(),
            stages_truncated: self.stages_truncated,
        }
    }
}

/// A weak observation cannot retain the task or overwrite a later write.
pub(crate) struct GraphWriteObservation {
    state: Weak<RunCancellation>,
    generation: u64,
}

impl GraphWriteObservation {
    fn update(&self, update: impl FnOnce(&mut ObservedGraphWrite)) {
        if let Some(state) = self.state.upgrade()
            && let Ok(mut progress) = state.write.lock()
            && progress.generation == self.generation
            && let Some(write) = progress.current.as_mut()
            && write.finished.is_none()
        {
            update(write);
        }
    }

    pub(crate) fn stage(&self, stage: GraphWriteStage) {
        self.update(|write| {
            if write.stage != stage {
                let now = Instant::now();
                write.finish_stage(now);
                write.stage = stage;
                write.stage_started = now;
            }
        });
    }

    pub(crate) fn identify(&self, action_id: &str, sequence: u64) {
        self.update(|write| {
            write.action_id = Some(action_id.into());
            write.sequence = Some(sequence);
        });
    }
}

impl Drop for GraphWriteObservation {
    fn drop(&mut self) {
        self.update(|write| {
            let now = Instant::now();
            write.finish_stage(now);
            write.finished = Some(now);
        });
    }
}

impl RunCancellation {
    fn observe_write(
        self: &Arc<Self>,
        run_id: &str,
        action_id: Option<&str>,
        sequence: Option<u64>,
    ) -> Option<GraphWriteObservation> {
        let mut progress = self.write.lock().ok()?;
        progress.current = None;
        progress.generation = progress.generation.checked_add(1)?;
        let started = Instant::now();
        progress.current = Some(ObservedGraphWrite {
            run_id: run_id.into(),
            action_id: action_id.map(str::to_string),
            sequence,
            started,
            stage_started: started,
            finished: None,
            stage: GraphWriteStage::OperationLock,
            stages: Vec::with_capacity(MAX_GRAPH_WRITE_STAGES),
            stages_truncated: false,
        });
        Some(GraphWriteObservation {
            state: Arc::downgrade(self),
            generation: progress.generation,
        })
    }
}

struct GraphRunGuard(Arc<RunCancellation>);

impl Drop for GraphRunGuard {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

/// Keeps a graph command's existing work and run lock alive through durable writes.
pub struct GraphWriteGuard {
    run_id: String,
    work: Option<Arc<WorkReservation>>,
    _execution: Option<std::fs::File>,
    _run_lock: tokio::sync::OwnedMutexGuard<()>,
    _run: GraphRunGuard,
    cancel_slot: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl GraphWriteGuard {
    pub(crate) fn observe_write(
        &self,
        action_id: Option<&str>,
        sequence: Option<u64>,
    ) -> Option<GraphWriteObservation> {
        self._run.0.observe_write(&self.run_id, action_id, sequence)
    }

    pub(crate) fn permits_request_write(&self, run_id: &str) -> bool {
        self.run_id == run_id && self.work.is_some()
    }

    pub(crate) fn permits_cancel(&self, run_id: &str) -> bool {
        self.run_id == run_id && self.cancel_slot.is_some()
    }
}

struct GraphWaitGuard {
    work: Option<Arc<WorkReservation>>,
    budget: TaskBudget,
}

impl Drop for GraphWaitGuard {
    fn drop(&mut self) {
        if let Some(work) = self.work.take() {
            self.budget.cancel();
            work.mark_retained();
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeId {
    PrepareContext,
    ModelCall,
    PlanTools,
    AuthorizeTool,
    AwaitConfirmation,
    ExecuteTool,
    FeedToolResult,
    PersistMemory,
    Complete,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Waiting,
    Completed,
    Failed,
    Cancelled,
}

impl RunStatus {
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Interrupt {
    /// A host-verified durable child controls continuation of its parent skill.
    Child(claw_api::ToolInterruption),
    Confirmation {
        tool_name: String,
        reason: String,
    },
    /// Legacy records have no trusted input schema or waiting position.
    ExternalInput {
        prompt: String,
    },
    /// One live command already owns this run; no new execution was admitted.
    Busy {
        scope: String,
        limit: usize,
        active: usize,
    },
    /// Original control data cannot be proven; approval cannot replace it.
    ContextRecovery {
        reason: String,
    },
    UncertainSideEffect {
        action_id: String,
        tool_name: String,
    },
}

impl Interrupt {
    /// Preserve the original run's interruption in the shared runtime error contract.
    /// Conversion grants no permission to resume or repeat work.
    #[must_use]
    pub fn into_error(self, trace_id: String, run_id: String) -> ClawError {
        match self {
            Self::Child(interruption) => interruption.as_error(),
            Self::Confirmation { tool_name, reason } => ClawError::ConfirmationRequired {
                trace_id,
                run_id,
                tool_name,
                reason,
            },
            Self::UncertainSideEffect {
                action_id,
                tool_name,
            } => ClawError::RecoveryRequired {
                trace_id,
                run_id,
                action_id,
                tool_name,
            },
            Self::Busy {
                scope,
                limit,
                active,
            } => ClawError::Busy {
                scope,
                limit,
                active,
            },
            Self::ContextRecovery { reason } => ClawError::ContextRecoveryRequired {
                trace_id,
                run_id,
                reason,
            },
            Self::ExternalInput { prompt } => ClawError::ContextRecoveryRequired {
                trace_id,
                run_id,
                reason: format!(
                    "legacy input marker has no trusted continuation contract: {prompt}"
                ),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GraphCommand {
    Start {
        run_id: RunId,
        thread_id: ThreadId,
        goal: String,
        action: Action,
    },
    /// Start a run with the host-authenticated runtime snapshot identity.
    ///
    /// Kept as a separate variant so old serialized `Start` commands and
    /// compatibility callers remain byte-compatible. The fingerprint is
    /// persisted into the checkpoint and is never read from action arguments.
    StartWithSnapshot {
        run_id: RunId,
        thread_id: ThreadId,
        goal: String,
        action: Action,
        snapshot_fingerprint: String,
    },
    Resume {
        run_id: RunId,
        approved: bool,
    },
    Cancel {
        run_id: RunId,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphState {
    pub goal: String,
    pub action: Action,
    pub parent_namespace: Vec<String>,
    #[serde(default)]
    pub confirmation_granted: bool,
    /// Runtime snapshot identity captured by a trusted lease. Old
    /// checkpoints deserialize as `None` and retain Legacy compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_fingerprint: Option<String>,
    /// Original parent budget, absent in legacy checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetCheckpoint>,
    /// Present only for a host-frozen executable skill; absent legacy plans cannot be rebuilt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_plan: Option<Arc<crate::FrozenSkillPlan>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphCheckpoint {
    pub graph_version: u32,
    pub run_id: RunId,
    pub thread_id: ThreadId,
    pub status: RunStatus,
    pub current_node: NodeId,
    pub sequence: u64,
    pub state: GraphState,
    pub interrupt: Option<Interrupt>,
    pub updated_at: DateTime<Utc>,
    /// Request identity supplied by the runtime, never by a tool or provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<GraphOwner>,
    /// The action and step records have been collected for an acknowledged request.
    #[serde(default)]
    pub collected: bool,
}

impl GraphCheckpoint {
    fn missing_skill_plan_interrupt(&self) -> Option<Interrupt> {
        (!self.status.is_terminal()
            && self.state.action.name == crate::skill_run::SKILL_RUN_TOOL
            && self.state.skill_plan.is_none())
        .then(|| Interrupt::UncertainSideEffect {
            action_id: self.state.action.id.clone(),
            tool_name: self.state.action.name.clone(),
        })
    }
}

/// Durable request that owns an agent tool graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GraphOwner {
    pub namespace: String,
    pub thread_id: String,
    pub request_id: String,
    pub trace_id: String,
}

/// Dedicated thread identity for a runtime-initiated protective stop.
///
/// Unlike an agent-owned graph run, the safety action is not bound to an
/// authenticated session request; its durable checkpoint is recorded on the
/// independent WAL channel rather than a request tail.
pub const PROTECTIVE_STOP_THREAD_ID: &str = "runtime-guarded-safety";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphStep {
    pub run_id: RunId,
    pub sequence: u64,
    pub node: NodeId,
    pub status: RunStatus,
    pub action_id: String,
    pub idempotency_key: String,
    pub committed: bool,
    pub created_at: DateTime<Utc>,
}

/// Durable lifecycle at the point an action can affect an external system.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolActionPhase {
    Prepared,
    Committed,
    FailedBeforeEffect,
    Uncertain,
    /// The dispatcher ended locally, but its original child awaits an operator.
    AwaitingChild,
}

/// Host-selected resource and executor guarantees frozen before dispatch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolRecoverySnapshot {
    /// Host-registered physical resource, if the action uses one.
    pub physical_resource: Option<String>,
    /// Resource lane frozen before dispatch. Legacy records remain ordinary and fail closed.
    #[serde(default)]
    pub safety_action: bool,
    /// Executor guarantees captured before the action starts.
    pub capabilities: ToolRecoveryCapabilities,
    /// Start of the conservative query-retention window.
    pub prepared_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolActionRecord {
    pub run_id: RunId,
    pub action_id: String,
    pub tool_name: String,
    pub idempotency_key: String,
    pub semantics: ToolSemantics,
    pub phase: ToolActionPhase,
    pub output: Option<claw_api::ToolOutput>,
    pub error: Option<claw_api::ExecutionFailure>,
    pub updated_at: DateTime<Utc>,
    /// Missing in legacy records and never inferred from a new invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<ToolRecoverySnapshot>,
    /// Actual execution measurements, absent from older records. Output stays unique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_metadata: Option<ToolResultMetadata>,
}

/// Durable non-payload fields of an actual tool result; never synthesized on recovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResultMetadata {
    pub state: ExecutionState,
    pub decision: PolicyDecision,
    pub output_summary: String,
    pub raw_output_truncated: bool,
    pub metrics: claw_api::ToolMetrics,
    pub next_steps: Vec<String>,
}

impl From<&ExecutionResult> for ToolResultMetadata {
    fn from(result: &ExecutionResult) -> Self {
        Self {
            state: result.state,
            decision: result.decision.clone(),
            output_summary: result.output_summary.clone(),
            raw_output_truncated: result.raw_output_truncated,
            metrics: result.metrics,
            next_steps: result.next_steps.clone(),
        }
    }
}

/// Business refusal carried in `GraphOutcome::Failed` when a cancel targets a
/// run that already completed. Matched by the facade's cancel dispatcher to
/// fold into the established "already terminal" vocabulary; the text lives in
/// one place so the classifier cannot drift from the producer.
pub(crate) const CANCEL_COMPLETED_RUN_REFUSAL: &str = "cannot be cancelled";
/// Business refusal carried in `GraphOutcome::Failed` when a cancel targets a
/// failed run whose side effects are fully settled (nothing uncertain to undo).
pub(crate) const CANCEL_FAILED_RUN_REFUSAL: &str = "has no uncertain side effect to cancel";

#[derive(Debug, Clone)]
pub enum GraphOutcome {
    Completed(ExecutionResult),
    Recovered(claw_api::ToolOutput),
    Interrupted(Interrupt),
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct GraphEvent {
    pub run_id: RunId,
    pub thread_id: ThreadId,
    pub sequence: u64,
    pub node: NodeId,
    pub status: RunStatus,
    pub at: DateTime<Utc>,
}

pub(crate) fn same_action(left: &Action, right: &Action) -> bool {
    left.id == right.id
        && left.kind == right.kind
        && left.name == right.name
        && left.arguments == right.arguments
}

pub(crate) fn request_for_checkpoint(checkpoint: &GraphCheckpoint) -> ExecutionRequest {
    let request = ExecutionRequest::new(
        checkpoint.thread_id.clone(),
        checkpoint.state.goal.clone(),
        checkpoint.state.action.clone(),
    );
    let Some(fingerprint) = checkpoint.state.snapshot_fingerprint.as_deref() else {
        return request;
    };
    request.with_snapshot_fingerprint(fingerprint.to_string())
}

#[async_trait]
pub trait CheckpointStore: Send + Sync {
    /// Whether records survive process termination and host restart.
    ///
    /// Custom stores must only return `true` after writes are committed to
    /// durable media. The default keeps test and explicitly ephemeral stores
    /// out of crash-recovery bindings.
    fn is_durable(&self) -> bool {
        false
    }

    /// Acquire the store's shared write window. Persistent adapters retain it through actual writer settlement.
    async fn lock_operation(&self) -> claw_api::Result<Option<std::fs::File>> {
        Ok(None)
    }

    /// Hold the execution/backup boundary while a command is active, independently of its write windows.
    async fn lock_execution(&self) -> claw_api::Result<Option<std::fs::File>> {
        self.lock_operation().await
    }

    async fn save(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> claw_api::Result<()>;
    async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>>;
    async fn cancel(
        &self,
        run_id: &str,
        reason: &str,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> claw_api::Result<Option<GraphCheckpoint>>;

    async fn save_action(&self, _action: &ToolActionRecord) -> claw_api::Result<()> {
        Ok(())
    }

    /// Save an action for the request that owns its graph, when supported.
    ///
    /// Managed durable stores must verify the owner against their durable
    /// graph record in the same transaction as the action write.
    async fn save_action_for_owner(
        &self,
        action: &ToolActionRecord,
        _owner: Option<&GraphOwner>,
        _guard: Option<Arc<GraphWriteGuard>>,
    ) -> claw_api::Result<()> {
        self.save_action(action).await
    }

    /// Persist the original budget checkpoint and its matching Prepared action before dispatch.
    /// SQLite commits both together; existing adapters retain their ordered writes.
    async fn save_prepared_action(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        action: &ToolActionRecord,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> claw_api::Result<()> {
        if let Some((checkpoint, step)) = previous {
            self.save(checkpoint, step, guard.clone()).await?;
        }
        self.save(checkpoint, step, guard.clone()).await?;
        self.save_action_for_owner(action, checkpoint.owner.as_ref(), guard)
            .await
    }

    async fn load_action(
        &self,
        _run_id: &str,
        _action_id: &str,
    ) -> claw_api::Result<Option<ToolActionRecord>> {
        Ok(None)
    }
}

/// In-memory persistence for tests and explicitly ephemeral runs.
#[derive(Default)]
pub struct MemoryCheckpointStore {
    checkpoints: Mutex<HashMap<RunId, GraphCheckpoint>>,
    actions: Mutex<HashMap<(RunId, String), ToolActionRecord>>,
}

#[async_trait]
impl CheckpointStore for MemoryCheckpointStore {
    async fn save(
        &self,
        checkpoint: &GraphCheckpoint,
        _step: &GraphStep,
        _guard: Option<Arc<GraphWriteGuard>>,
    ) -> claw_api::Result<()> {
        self.checkpoints
            .lock()
            .await
            .insert(checkpoint.run_id.clone(), checkpoint.clone());
        Ok(())
    }

    async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
        Ok(self.checkpoints.lock().await.get(run_id).cloned())
    }

    async fn cancel(
        &self,
        run_id: &str,
        _reason: &str,
        _guard: Option<Arc<GraphWriteGuard>>,
    ) -> claw_api::Result<Option<GraphCheckpoint>> {
        let mut checkpoints = self.checkpoints.lock().await;
        let Some(checkpoint) = checkpoints.get_mut(run_id) else {
            return Ok(None);
        };
        if !matches!(
            checkpoint.status,
            RunStatus::Completed | RunStatus::Cancelled
        ) {
            checkpoint.status = RunStatus::Cancelled;
            checkpoint.current_node = NodeId::Complete;
            checkpoint.interrupt = None;
            checkpoint.sequence += 1;
            checkpoint.updated_at = Utc::now();
        }
        Ok(Some(checkpoint.clone()))
    }

    async fn save_action(&self, action: &ToolActionRecord) -> claw_api::Result<()> {
        self.actions.lock().await.insert(
            (action.run_id.clone(), action.action_id.clone()),
            action.clone(),
        );
        Ok(())
    }

    async fn load_action(
        &self,
        run_id: &str,
        action_id: &str,
    ) -> claw_api::Result<Option<ToolActionRecord>> {
        Ok(self
            .actions
            .lock()
            .await
            .get(&(run_id.to_string(), action_id.to_string()))
            .cloned())
    }
}

/// Fixed graph runner for the policy and tool-execution section of an agent run.
#[derive(Clone)]
pub struct GraphRunner {
    kernel: Arc<ExecutionKernel>,
    store: Arc<dyn CheckpointStore>,
    events: broadcast::Sender<GraphEvent>,
    /// Serializes lifecycle commands for one durable run while allowing
    /// unrelated runs to progress concurrently.
    run_locks: RunLocks,
    run_cancellations: RunCancellations,
    cancellation_slots: Arc<Semaphore>,
    skills: Arc<Vec<claw_api::SkillTemplate>>,
    media: Option<Arc<crate::media::MediaStore>>,
}

impl GraphRunner {
    pub(crate) fn skill_templates(&self) -> &[claw_api::SkillTemplate] {
        &self.skills
    }
    pub(crate) async fn load_owned_action(
        &self,
        run_id: &str,
        action_id: &str,
        owner: &GraphOwner,
    ) -> claw_api::Result<Option<ToolActionRecord>> {
        let checkpoint = self
            .store
            .load(run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(run_id.into()))?;
        if checkpoint.owner.as_ref() != Some(owner) {
            return Err(ClawError::PermissionDenied(
                "action inspection owner mismatch".into(),
            ));
        }
        self.store.load_action(run_id, action_id).await
    }

    pub(crate) async fn owned_tool_outcome(
        &self,
        run_id: &str,
        call: &claw_api::ToolCall,
        owner: &GraphOwner,
        snapshot_fingerprint: &str,
    ) -> claw_api::Result<GraphOutcome> {
        let checkpoint = self
            .store
            .load(run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(run_id.into()))?;
        let arguments: serde_json::Value = serde_json::from_str(&call.function.arguments)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if checkpoint.owner.as_ref() != Some(owner)
            || checkpoint.state.action.id != call.id
            || checkpoint.state.action.name != call.function.name
            || checkpoint.state.action.arguments != arguments
            || checkpoint.state.snapshot_fingerprint.as_deref() != Some(snapshot_fingerprint)
        {
            return Err(ClawError::PermissionDenied(
                "tool outcome does not match its original request".into(),
            ));
        }
        if checkpoint.collected {
            return Err(ClawError::Execution(
                "tool outcome has been collected".into(),
            ));
        }
        if let Some(interrupt) = checkpoint.interrupt {
            return Ok(GraphOutcome::Interrupted(interrupt));
        }
        if checkpoint.status == RunStatus::Cancelled {
            return Ok(GraphOutcome::Cancelled);
        }
        let record = self
            .store
            .load_action(run_id, &call.id)
            .await?
            .ok_or_else(|| ClawError::NotFound("durable tool result".into()))?;
        if record.run_id != run_id
            || record.action_id != call.id
            || record.tool_name != call.function.name
        {
            return Err(ClawError::PermissionDenied(
                "tool outcome action identity mismatch".into(),
            ));
        }
        if record.phase == ToolActionPhase::Uncertain {
            return Ok(GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                action_id: record.action_id,
                tool_name: record.tool_name,
            }));
        }
        if checkpoint.status != RunStatus::Completed || record.phase != ToolActionPhase::Committed {
            return Ok(GraphOutcome::Failed(record.error.map_or_else(
                || "tool work has no committed outcome".into(),
                |error| error.to_string(),
            )));
        }
        let output = record
            .output
            .ok_or_else(|| ClawError::Execution("committed tool output is missing".into()))?;
        let Some(metadata) = record.result_metadata else {
            return Ok(GraphOutcome::Recovered(output));
        };
        if metadata.state != ExecutionState::Succeeded {
            return Err(ClawError::Execution(
                "committed tool measurements contradict its state".into(),
            ));
        }
        Ok(GraphOutcome::Completed(ExecutionResult {
            trace_id: checkpoint.thread_id,
            action_id: record.action_id,
            tool_name: record.tool_name,
            state: metadata.state,
            decision: metadata.decision,
            output,
            output_summary: metadata.output_summary,
            raw_output_truncated: metadata.raw_output_truncated,
            error: record.error,
            metrics: metadata.metrics,
            next_steps: metadata.next_steps,
        }))
    }
    pub(crate) async fn child_checkpoint(
        &self,
        parent: &GraphCheckpoint,
        interruption: &claw_api::ToolInterruption,
        budget: &TaskBudget,
    ) -> Result<GraphCheckpoint, String> {
        Self::check_existing_budget(parent, budget)?;
        let owner = parent
            .owner
            .as_ref()
            .ok_or("child boundary has no original owner")?;
        if interruption.trace_id() != owner.trace_id {
            return Err("child trace does not match its parent".into());
        }
        let plan = parent
            .state
            .skill_plan
            .as_ref()
            .ok_or("child boundary has no frozen parent plan")?;
        let limit = budget
            .checkpoint()
            .map_err(|error| error.to_string())?
            .limits
            .max_item_bytes;
        plan.verify(&parent.state.action.arguments, limit)
            .map_err(|error| error.to_string())?;
        let mut expected_step = None;
        for (index, invocation) in plan.invocations.iter().enumerate() {
            let execution = invocation
                .template
                .execution
                .as_ref()
                .ok_or("frozen skill is not executable")?;
            for step in 0..execution.steps.len() {
                let action = plan
                    .child_action_id(
                        &parent.run_id,
                        &parent.state.action.id,
                        index as u64,
                        step,
                        limit,
                    )
                    .map_err(|error| error.to_string())?;
                if interruption.run_id() == format!("agent:{}:tool:{action}", owner.trace_id) {
                    expected_step = Some((action, index, invocation, step));
                    break;
                }
            }
            if expected_step.is_some() {
                break;
            }
        }
        let Some((expected_action, invocation_index, invocation, step_index)) = expected_step
        else {
            return Err("child identity does not belong to the frozen parent action".into());
        };
        let steps = &invocation
            .template
            .execution
            .as_ref()
            .ok_or("frozen skill is not executable")?
            .steps;
        let expected_tool = steps[step_index].action.as_str();
        let mut outputs = Vec::new();
        let fingerprint = parent
            .state
            .snapshot_fingerprint
            .as_deref()
            .ok_or("child boundary has no original snapshot")?;
        for (index, definition) in steps.iter().take(step_index).enumerate() {
            let records: Vec<_> = outputs.iter().collect();
            let arguments = crate::skill_run::bound_arguments(
                definition,
                &invocation.invocation.arguments,
                &records,
            )
            .map_err(|error| error.to_string())?;
            let action_id = plan
                .child_action_id(
                    &parent.run_id,
                    &parent.state.action.id,
                    invocation_index as u64,
                    index,
                    limit,
                )
                .map_err(|error| error.to_string())?;
            let run_id = format!("agent:{}:tool:{action_id}", owner.trace_id);
            let call = claw_api::ToolCall {
                id: action_id,
                function: claw_api::FunctionCall {
                    name: definition.action.clone(),
                    arguments: arguments.to_string(),
                },
            };
            let output = match self
                .owned_tool_outcome(&run_id, &call, owner, fingerprint)
                .await
                .map_err(|error| error.to_string())?
            {
                GraphOutcome::Completed(result) => result.output,
                GraphOutcome::Recovered(output) => output,
                _ => return Err("prior skill step has no committed result".into()),
            };
            if output.is_error {
                return Err("prior skill step did not succeed".into());
            }
            outputs.push(output);
        }
        let records: Vec<_> = outputs.iter().collect();
        let arguments = crate::skill_run::bound_arguments(
            &steps[step_index],
            &invocation.invocation.arguments,
            &records,
        )
        .map_err(|error| error.to_string())?;
        let child = self
            .store
            .load(interruption.run_id())
            .await
            .map_err(|error| error.to_string())?
            .ok_or("original child checkpoint is unavailable")?;
        if child.run_id != interruption.run_id()
            || child.thread_id != parent.thread_id
            || child.state.action.id != expected_action
            || child.owner.as_ref() != Some(owner)
            || child.state.snapshot_fingerprint != parent.state.snapshot_fingerprint
            || child.state.action.name != expected_tool
            || child.state.action.arguments != arguments
            || interruption
                .tool_name()
                .is_some_and(|tool| tool != expected_tool)
        {
            return Err(
                "child identity, ownership or snapshot does not match its frozen step".into(),
            );
        }
        if let claw_api::ToolInterruption::Recovery { action_id, .. } = interruption
            && action_id != &child.state.action.id
        {
            return Err("child action does not match its recovery identity".into());
        }
        Ok(child)
    }

    pub(crate) async fn validate_tool_confirmation(
        &self,
        run_id: &str,
        call: &claw_api::ToolCall,
        owner: &GraphOwner,
        fingerprint: Option<&str>,
        budget: &TaskBudget,
    ) -> claw_api::Result<bool> {
        let parent_run = format!("agent:{}:tool:{}", owner.trace_id, call.id);
        let Some(parent) = self.store.load(&parent_run).await? else {
            return Ok(false);
        };
        let arguments: serde_json::Value = serde_json::from_str(&call.function.arguments)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if parent.run_id != parent_run
            || parent.thread_id != owner.trace_id
            || parent.owner.as_ref() != Some(owner)
            || parent.state.action.id != call.id
            || parent.state.action.name != call.function.name
            || parent.state.action.arguments != arguments
            || parent.state.snapshot_fingerprint.as_deref() != fingerprint
            || parent.collected
        {
            return Err(ClawError::ContextRecoveryRequired {
                trace_id: owner.trace_id.clone(),
                run_id: run_id.into(),
                reason: "confirmation does not match its original pending tool call".into(),
            });
        }
        Self::check_existing_budget(&parent, budget).map_err(ClawError::Execution)?;
        if parent_run == run_id {
            return Ok(true);
        }
        if let Some(Interrupt::Child(interruption)) = &parent.interrupt
            && interruption.run_id() == run_id
        {
            self.child_checkpoint(&parent, interruption, budget)
                .await
                .map_err(|reason| ClawError::ContextRecoveryRequired {
                    trace_id: owner.trace_id.clone(),
                    run_id: run_id.into(),
                    reason,
                })?;
            return Ok(true);
        }
        Ok(false)
    }
    #[must_use]
    pub fn new(kernel: Arc<ExecutionKernel>, store: Arc<dyn CheckpointStore>) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            kernel,
            store,
            events,
            run_locks: Arc::new(Mutex::new(HashMap::new())),
            run_cancellations: Arc::new(Mutex::new(HashMap::new())),
            cancellation_slots: Arc::new(Semaphore::new(8)),
            skills: Arc::new(Vec::new()),
            media: None,
        }
    }

    pub(crate) fn with_skill_templates(
        mut self,
        skills: Arc<Vec<claw_api::SkillTemplate>>,
    ) -> Self {
        self.skills = skills;
        self
    }

    pub(crate) fn with_media_store(mut self, media: Arc<crate::media::MediaStore>) -> Self {
        self.media = Some(media);
        self
    }

    #[must_use]
    pub(crate) fn kernel(&self) -> &Arc<ExecutionKernel> {
        &self.kernel
    }

    /// Whether this runner's checkpoint store survives process restarts.
    #[must_use]
    pub fn has_durable_store(&self) -> bool {
        self.store.is_durable()
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<GraphEvent> {
        self.events.subscribe()
    }

    pub async fn command(&self, command: GraphCommand) -> GraphOutcome {
        self.command_with_owner(command, None).await
    }

    /// Execute a graph command using the original trusted task budget.
    pub async fn command_with_budget(
        &self,
        command: GraphCommand,
        budget: TaskBudget,
    ) -> GraphOutcome {
        self.command_with_owner_and_budget(command, None, budget)
            .await
    }

    pub(crate) async fn command_with_owner(
        &self,
        command: GraphCommand,
        owner: Option<GraphOwner>,
    ) -> GraphOutcome {
        let budget = match TaskBudget::new(ResourceLimits::default(), std::time::Instant::now()) {
            Ok(budget) => budget,
            Err(error) => return GraphOutcome::Failed(error.to_string()),
        };
        self.command_with_owner_impl(command, owner, budget, true)
            .await
    }

    pub(crate) async fn command_with_owner_and_budget(
        &self,
        command: GraphCommand,
        owner: Option<GraphOwner>,
        budget: TaskBudget,
    ) -> GraphOutcome {
        self.command_with_owner_impl(command, owner, budget, false)
            .await
    }

    async fn command_with_owner_impl(
        &self,
        command: GraphCommand,
        owner: Option<GraphOwner>,
        mut budget: TaskBudget,
        restore_saved_budget: bool,
    ) -> GraphOutcome {
        let run_id = match &command {
            GraphCommand::Start { run_id, .. }
            | GraphCommand::StartWithSnapshot { run_id, .. }
            | GraphCommand::Resume { run_id, .. }
            | GraphCommand::Cancel { run_id, .. } => run_id.clone(),
        };
        let is_cancel = matches!(&command, GraphCommand::Cancel { .. });
        let cancellation_slot = if is_cancel {
            match Arc::clone(&self.cancellation_slots).try_acquire_owned() {
                Ok(slot) => Some(slot),
                Err(_) => {
                    return GraphOutcome::Failed("cancellation capacity exhausted".to_string());
                }
            }
        } else {
            None
        };
        let is_safety = match &command {
            GraphCommand::Start { action, .. } | GraphCommand::StartWithSnapshot { action, .. } => {
                self.kernel
                    .tool_semantics_for(&action.name, &action.arguments)
                    .safety_action
            }
            _ => false,
        };
        let phase = if matches!(
            &command,
            GraphCommand::Resume { .. } | GraphCommand::Cancel { .. }
        ) {
            BudgetPhase::Recovery
        } else {
            BudgetPhase::Ordinary
        };
        if !is_cancel && budget.has_work_lifetime() {
            let remaining = budget.remaining(BudgetPhase::Recovery);
            if remaining.is_zero() {
                return GraphOutcome::Failed("task budget expired before replay".to_string());
            }
            match tokio::time::timeout(remaining, self.replay_start(&command, owner.as_ref())).await
            {
                Ok(Some(outcome)) => return outcome,
                Ok(None) => {}
                Err(_) => {
                    return GraphOutcome::Failed(
                        "task budget expired reading the original run".to_string(),
                    );
                }
            }
        }
        let admission = if is_cancel || is_safety || budget.has_work_lifetime() {
            None
        } else {
            let waiting = match self.kernel.admission_budget().try_enter() {
                Ok(waiting) => waiting,
                Err(error) => return GraphOutcome::Failed(error.to_string()),
            };
            let remaining = budget.remaining(BudgetPhase::Recovery);
            if remaining.is_zero() {
                return GraphOutcome::Failed("task budget expired before admission".to_string());
            }
            match tokio::time::timeout(remaining, self.replay_start(&command, owner.as_ref())).await
            {
                Ok(Some(outcome)) => return outcome,
                Ok(None) => {}
                Err(_) => {
                    return GraphOutcome::Failed(
                        "task budget expired reading the original run".to_string(),
                    );
                }
            }
            let remaining = budget.remaining(phase);
            let active = match tokio::time::timeout(remaining, waiting.start()).await {
                Ok(Ok(active)) => Arc::new(active),
                Ok(Err(error)) => return GraphOutcome::Failed(error.to_string()),
                Err(_) => {
                    return GraphOutcome::Failed(
                        "task budget expired waiting for admission".to_string(),
                    );
                }
            };
            if let Err(error) =
                budget.attach_work_lifetime(Arc::clone(&active) as Arc<dyn Send + Sync>)
            {
                return GraphOutcome::Failed(error.to_string());
            }
            Some(active)
        };
        if restore_saved_budget && !is_cancel {
            let saved = match self.store.load(&run_id).await {
                Ok(Some(checkpoint)) => checkpoint.state.budget,
                Ok(None) => None,
                Err(error) => return GraphOutcome::Failed(error.to_string()),
            };
            if let Some(saved) = saved {
                let restored =
                    match TaskBudget::from_checkpoint(saved, std::time::Instant::now(), Utc::now())
                    {
                        Ok(budget) => budget,
                        Err(error) => return GraphOutcome::Failed(error.to_string()),
                    };
                if let Some(active) = &admission
                    && let Err(error) =
                        restored.attach_work_lifetime(Arc::clone(active) as Arc<dyn Send + Sync>)
                {
                    return GraphOutcome::Failed(error.to_string());
                }
                budget = restored;
            }
        }
        let cancellation = self
            .run_cancellation(&run_id, &budget, owner.as_ref())
            .await;
        if cancellation.owner.as_ref() != owner.as_ref() {
            return GraphOutcome::Failed("graph run owner does not match".to_string());
        }
        match cancellation.cancelled.lock() {
            Ok(mut cancelled) => {
                if let GraphCommand::Cancel { reason, .. } = &command {
                    if cancellation.settled.load(Ordering::Acquire)
                        && cancellation.running.load(Ordering::Acquire)
                    {
                        return GraphOutcome::Failed("graph run has already settled".to_string());
                    }
                    if !*cancelled {
                        match cancellation.reason.lock() {
                            Ok(mut stored) => *stored = Some(reason.clone()),
                            Err(_) => {
                                return GraphOutcome::Failed(
                                    "cancellation reason unavailable".to_string(),
                                );
                            }
                        }
                    }
                    *cancelled = true;
                    // Rejecting an idle confirmation cancels this graph only.
                    // A live graph must also stop claiming ordinary work.
                    if cancellation.running.load(Ordering::Acquire) {
                        cancellation.budget.cancel();
                    }
                }
                if cancellation
                    .running
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return GraphOutcome::Interrupted(Interrupt::Busy {
                        scope: format!("graph_run:{run_id}"),
                        limit: 1,
                        active: 1,
                    });
                }
                if !is_cancel {
                    cancellation.settled.store(false, Ordering::Release);
                }
            }
            Err(_) => return GraphOutcome::Failed("cancellation state unavailable".to_string()),
        }
        let run_guard = GraphRunGuard(Arc::clone(&cancellation));
        let remaining = budget.remaining(phase);
        if !is_cancel && remaining.is_zero() && !budget.is_cancelled() {
            return GraphOutcome::Failed("task budget expired before graph work".to_string());
        }
        // The coordinator owns durable cleanup, even when ordinary work was
        // cancelled just before it started. Tool execution uses its own phase.
        let work = if is_cancel {
            None
        } else {
            match budget.try_begin_work(BudgetPhase::Recovery) {
                Ok(work) => Some(Arc::new(work)),
                Err(error) => return GraphOutcome::Failed(error.to_string()),
            }
        };
        let mut waiting = GraphWaitGuard {
            work: work.clone(),
            budget: budget.clone(),
        };
        let worker_budget = budget.clone();
        let runner = self.clone();
        let worker = tokio::spawn(async move {
            let outcome = runner
                .run_owned(
                    command,
                    owner,
                    worker_budget,
                    cancellation,
                    run_id,
                    work,
                    run_guard,
                    cancellation_slot,
                )
                .await;
            drop(admission);
            outcome
        });
        let result = if is_cancel {
            Some(worker.await)
        } else {
            tokio::time::timeout(remaining, worker).await.ok()
        };
        match result {
            Some(Ok(outcome)) => {
                waiting.work.take();
                outcome
            }
            Some(Err(error)) => {
                waiting.work.take();
                GraphOutcome::Failed(format!("graph worker failed: {error}"))
            }
            None => GraphOutcome::Interrupted(Interrupt::ContextRecovery {
                reason:
                    "graph wait expired; work may still be running and the outcome is unconfirmed"
                        .to_string(),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_owned(
        &self,
        command: GraphCommand,
        owner: Option<GraphOwner>,
        budget: TaskBudget,
        cancellation: Arc<RunCancellation>,
        run_id: String,
        work: Option<Arc<WorkReservation>>,
        run_guard: GraphRunGuard,
        cancel_slot: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> GraphOutcome {
        let is_cancel = matches!(&command, GraphCommand::Cancel { .. });
        let execution = match self.store.lock_execution().await {
            Ok(lock) => lock,
            Err(error) => {
                return GraphOutcome::Failed(format!("graph execution lock failed: {error}"));
            }
        };
        let run_lock = self.run_lock(&run_id).await;
        let run_lock = run_lock.lock_owned().await;
        let guard = Arc::new(GraphWriteGuard {
            run_id: run_id.clone(),
            work,
            _execution: execution,
            _run_lock: run_lock,
            _run: run_guard,
            cancel_slot,
        });
        let outcome = self
            .command_inner(command, owner, &budget, &cancellation, &guard)
            .await;
        if !is_cancel && !cancellation.audit_done.load(Ordering::Acquire) {
            let reason = match cancellation.cancelled.lock() {
                Ok(_cancelled) => match cancellation.reason.lock() {
                    Ok(reason) => {
                        let reason = reason.clone();
                        if reason.is_none() {
                            cancellation.settled.store(true, Ordering::Release);
                        }
                        reason
                    }
                    Err(_) => {
                        return GraphOutcome::Failed(
                            "cancellation audit state unavailable".to_string(),
                        );
                    }
                },
                Err(_) => {
                    return GraphOutcome::Failed(
                        "cancellation audit state unavailable".to_string(),
                    );
                }
            };
            if let Some(reason) = reason {
                let checkpoint = match self.store.load(&run_id).await {
                    Ok(Some(checkpoint)) => checkpoint,
                    Ok(None) => {
                        return GraphOutcome::Failed(
                            "cancellation audit has no durable graph".to_string(),
                        );
                    }
                    Err(error) => {
                        return GraphOutcome::Failed(format!(
                            "cancellation audit load failed: {error}"
                        ));
                    }
                };
                if let Err(error) = self
                    .kernel
                    .run_cancelled(&request_for_checkpoint(&checkpoint), &reason)
                {
                    return GraphOutcome::Failed(format!("cancellation audit failed: {error}"));
                }
                cancellation.audit_done.store(true, Ordering::Release);
            }
        }
        outcome
    }

    // A repeated start may read its existing result after reserving an entry,
    // without waiting for a slot that would permit a new execution.
    async fn replay_start(
        &self,
        command: &GraphCommand,
        owner: Option<&GraphOwner>,
    ) -> Option<GraphOutcome> {
        let (run_id, thread_id, goal, action, snapshot) = match command {
            GraphCommand::Start {
                run_id,
                thread_id,
                goal,
                action,
            } => (run_id, thread_id, goal, action, None),
            GraphCommand::StartWithSnapshot {
                run_id,
                thread_id,
                goal,
                action,
                snapshot_fingerprint,
            } => (
                run_id,
                thread_id,
                goal,
                action,
                Some(snapshot_fingerprint.as_str()),
            ),
            _ => return None,
        };
        let existing = match self.store.load(run_id).await {
            Ok(Some(existing)) => existing,
            Ok(None) => return None,
            Err(error) => {
                return Some(GraphOutcome::Failed(format!(
                    "durable checkpoint load failed: {error}"
                )));
            }
        };
        if existing.collected {
            return Some(GraphOutcome::Failed(format!(
                "run '{run_id}' has been collected"
            )));
        }
        if existing.thread_id != *thread_id
            || existing.state.goal != *goal
            || !same_action(&existing.state.action, action)
            || existing.state.snapshot_fingerprint.as_deref() != snapshot
            || existing.owner.as_ref() != owner
        {
            return Some(GraphOutcome::Failed(format!(
                "idempotency key collision for run '{run_id}'"
            )));
        }
        if let Some(interrupt) = existing.missing_skill_plan_interrupt() {
            return Some(GraphOutcome::Interrupted(interrupt));
        }
        if matches!(existing.interrupt, Some(Interrupt::Child(_)))
            && existing.status == RunStatus::Waiting
        {
            return None;
        }
        Some(match existing.status {
            RunStatus::Waiting => GraphOutcome::Interrupted(existing.interrupt.unwrap_or(
                Interrupt::ContextRecovery {
                    reason: "original confirmation context is unavailable".to_string(),
                },
            )),
            RunStatus::Completed => match self.store.load_action(run_id, &action.id).await {
                Ok(Some(record)) if record.phase == ToolActionPhase::Committed => {
                    GraphOutcome::Recovered(record.output.unwrap_or_default())
                }
                Ok(_) => GraphOutcome::Failed(format!(
                    "completed run '{run_id}' has no committed action"
                )),
                Err(error) => GraphOutcome::Failed(format!("durable action load failed: {error}")),
            },
            RunStatus::Cancelled => GraphOutcome::Cancelled,
            RunStatus::Failed => match self.store.load_action(run_id, &action.id).await {
                Ok(Some(record)) if record.phase == ToolActionPhase::Uncertain => {
                    GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                        action_id: record.action_id,
                        tool_name: record.tool_name,
                    })
                }
                Ok(Some(record)) => GraphOutcome::Failed(
                    record
                        .error
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| "tool execution failed".to_string()),
                ),
                Ok(None) => GraphOutcome::Failed("tool execution failed".to_string()),
                Err(error) => GraphOutcome::Failed(format!("durable action load failed: {error}")),
            },
            RunStatus::Running => match self.store.load_action(run_id, &action.id).await {
                Ok(Some(record))
                    if record.semantics.external_side_effect
                        && !record.semantics.read_only
                        && matches!(
                            record.phase,
                            ToolActionPhase::Prepared
                                | ToolActionPhase::Uncertain
                                | ToolActionPhase::Committed
                        ) =>
                {
                    GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                        action_id: record.action_id,
                        tool_name: record.tool_name,
                    })
                }
                Err(error) => GraphOutcome::Failed(format!("durable action load failed: {error}")),
                _ => GraphOutcome::Interrupted(Interrupt::ContextRecovery {
                    reason: "the original run is still active or requires recovery".to_string(),
                }),
            },
        })
    }

    async fn run_cancellation(
        &self,
        run_id: &str,
        budget: &TaskBudget,
        owner: Option<&GraphOwner>,
    ) -> Arc<RunCancellation> {
        let mut cancellations = self.run_cancellations.lock().await;
        cancellations.retain(|_, state| state.strong_count() > 0);
        if let Some(state) = cancellations.get(run_id).and_then(Weak::upgrade) {
            return state;
        }
        let state = Arc::new(RunCancellation {
            cancelled: StdMutex::new(false),
            reason: StdMutex::new(None),
            audit_done: AtomicBool::new(false),
            running: AtomicBool::new(false),
            settled: AtomicBool::new(false),
            budget: budget.clone(),
            owner: owner.cloned(),
            write: StdMutex::new(GraphWriteProgress::default()),
        });
        cancellations.insert(run_id.to_string(), Arc::downgrade(&state));
        state
    }

    pub(crate) async fn graph_write_diagnostics_for_owner(
        &self,
        owner: &GraphOwner,
    ) -> claw_api::Result<GraphWriteDiagnosticPage> {
        let cancellations = self.run_cancellations.lock().await;
        Self::collect_graph_write_diagnostics(&cancellations, owner, false)?
            .ok_or_else(|| ClawError::Execution("graph write diagnostics are unavailable".into()))
    }

    pub(crate) fn try_graph_write_diagnostics_for_owner(
        &self,
        owner: &GraphOwner,
    ) -> claw_api::Result<Option<GraphWriteDiagnosticPage>> {
        let Ok(cancellations) = self.run_cancellations.try_lock() else {
            return Ok(None);
        };
        Self::collect_graph_write_diagnostics(&cancellations, owner, true)
    }

    fn collect_graph_write_diagnostics(
        cancellations: &HashMap<RunId, Weak<RunCancellation>>,
        owner: &GraphOwner,
        nonblocking: bool,
    ) -> claw_api::Result<Option<GraphWriteDiagnosticPage>> {
        let mut page = GraphWriteDiagnosticPage {
            observed_at: Utc::now(),
            writes: Vec::new(),
            truncated: false,
        };
        for state in cancellations.values().filter_map(Weak::upgrade) {
            if state.owner.as_ref() != Some(owner) {
                continue;
            }
            let progress = if nonblocking {
                match state.write.try_lock() {
                    Ok(progress) => progress,
                    Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        return Err(ClawError::Execution(
                            "graph write diagnostics are unavailable".into(),
                        ));
                    }
                }
            } else {
                state.write.lock().map_err(|_| {
                    ClawError::Execution("graph write diagnostics are unavailable".into())
                })?
            };
            if let Some(write) = &progress.current {
                if page.writes.len() == MAX_GRAPH_WRITE_DIAGNOSTICS {
                    page.truncated = true;
                } else {
                    page.writes.push(write.diagnostic(Instant::now()));
                }
            }
        }
        page.writes
            .sort_by(|left, right| left.run_id.cmp(&right.run_id));
        Ok(Some(page))
    }

    async fn run_lock(&self, run_id: &str) -> Arc<RunLock> {
        let mut locks = self.run_locks.lock().await;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(run_id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(RunLock::new(()));
        locks.insert(run_id.to_string(), Arc::downgrade(&lock));
        lock
    }

    pub(crate) async fn lock_runs(
        &self,
        run_ids: &[String],
    ) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
        let mut guards = Vec::with_capacity(run_ids.len());
        for run_id in run_ids {
            guards.push(self.run_lock(run_id).await.lock_owned().await);
        }
        guards
    }

    async fn command_inner(
        &self,
        command: GraphCommand,
        owner: Option<GraphOwner>,
        budget: &TaskBudget,
        cancellation: &Arc<RunCancellation>,
        guard: &Arc<GraphWriteGuard>,
    ) -> GraphOutcome {
        match command {
            GraphCommand::Start {
                run_id,
                thread_id,
                goal,
                action,
            } => {
                self.start(
                    run_id,
                    thread_id,
                    goal,
                    action,
                    None,
                    owner,
                    budget,
                    cancellation,
                    guard,
                )
                .await
            }
            GraphCommand::StartWithSnapshot {
                run_id,
                thread_id,
                goal,
                action,
                snapshot_fingerprint,
            } => {
                self.start(
                    run_id,
                    thread_id,
                    goal,
                    action,
                    Some(snapshot_fingerprint),
                    owner,
                    budget,
                    cancellation,
                    guard,
                )
                .await
            }
            GraphCommand::Resume { run_id, approved } => match self.store.load(&run_id).await {
                Ok(Some(checkpoint)) if checkpoint.collected => {
                    GraphOutcome::Failed(format!("run '{run_id}' has been collected"))
                }
                Ok(Some(checkpoint)) if checkpoint.owner.as_ref() != owner.as_ref() => {
                    GraphOutcome::Failed("graph run owner does not match".to_string())
                }
                Ok(Some(checkpoint)) => {
                    self.resume(checkpoint, approved, budget, cancellation, guard)
                        .await
                }
                Ok(None) => GraphOutcome::Failed(format!("run '{run_id}' not found")),
                Err(error) => GraphOutcome::Failed(error.to_string()),
            },
            GraphCommand::Cancel { run_id, reason } => {
                let existing = match self.store.load(&run_id).await {
                    Ok(Some(checkpoint)) if checkpoint.collected => {
                        return GraphOutcome::Failed(format!("run '{run_id}' has been collected"));
                    }
                    Ok(Some(checkpoint)) => checkpoint,
                    Ok(None) => return GraphOutcome::Failed(format!("run '{run_id}' not found")),
                    Err(error) => return GraphOutcome::Failed(error.to_string()),
                };
                if existing.owner.as_ref() != owner.as_ref() {
                    return GraphOutcome::Failed("graph run owner does not match".to_string());
                }
                match existing.status {
                    RunStatus::Cancelled => return GraphOutcome::Cancelled,
                    RunStatus::Completed => {
                        return GraphOutcome::Failed(format!(
                            "completed run '{run_id}' {CANCEL_COMPLETED_RUN_REFUSAL}"
                        ));
                    }
                    RunStatus::Failed => {
                        match self
                            .store
                            .load_action(&run_id, &existing.state.action.id)
                            .await
                        {
                            Ok(Some(action)) if action.phase == ToolActionPhase::Uncertain => {}
                            Ok(_) => {
                                return GraphOutcome::Failed(format!(
                                    "failed run '{run_id}' {CANCEL_FAILED_RUN_REFUSAL}"
                                ));
                            }
                            Err(error) => return GraphOutcome::Failed(error.to_string()),
                        }
                    }
                    RunStatus::Running | RunStatus::Waiting => {}
                }
                let rejection = request_for_checkpoint(&existing);
                // Only a run that was actually awaiting confirmation may be
                // audited as a rejected confirmation. Cancelling a running run
                // or abandoning an uncertain side effect is a different
                // operator decision and gets its own audit event. Both paths
                // stay fail-closed: a failed audit write fails the command.
                let audit = if existing.status == RunStatus::Waiting {
                    self.kernel
                        .confirmation_rejected(&rejection, reason.as_str())
                } else {
                    self.kernel.run_cancelled(&rejection, reason.as_str())
                };
                if audit.is_ok() {
                    cancellation.audit_done.store(true, Ordering::Release);
                }
                match self
                    .store
                    .cancel(&run_id, &reason, Some(Arc::clone(guard)))
                    .await
                {
                    Ok(Some(checkpoint)) if checkpoint.status == RunStatus::Cancelled => {
                        self.emit(&checkpoint);
                        match audit {
                            Ok(()) => GraphOutcome::Cancelled,
                            Err(error) => GraphOutcome::Failed(format!(
                                "run '{run_id}' is cancelled, but cancellation audit failed: {error}"
                            )),
                        }
                    }
                    Ok(Some(_)) => GraphOutcome::Failed(format!(
                        "run '{run_id}' did not reach the cancelled state"
                    )),
                    Ok(None) => GraphOutcome::Failed(format!("run '{run_id}' not found")),
                    Err(error) => GraphOutcome::Failed(error.to_string()),
                }
            }
        }
    }

    async fn fail_before_dispatch(
        &self,
        checkpoint: GraphCheckpoint,
        error: ClawError,
        guard: &Arc<GraphWriteGuard>,
    ) -> GraphOutcome {
        let action = &checkpoint.state.action;
        let record = ToolActionRecord {
            result_metadata: None,
            run_id: checkpoint.run_id.clone(),
            action_id: action.id.clone(),
            tool_name: action.name.clone(),
            idempotency_key: format!("{}:{}", checkpoint.run_id, action.id),
            semantics: self
                .kernel
                .tool_semantics_for(&action.name, &action.arguments),
            phase: ToolActionPhase::FailedBeforeEffect,
            output: None,
            error: Some(claw_api::ExecutionFailure::from_error(&error)),
            updated_at: Utc::now(),
            recovery: self
                .kernel
                .recovery_snapshot_for(&action.name, &action.arguments),
        };
        if let Err(persistence) = self
            .store
            .save_action_for_owner(&record, checkpoint.owner.as_ref(), Some(Arc::clone(guard)))
            .await
        {
            return GraphOutcome::Failed(format!(
                "before-dispatch failure persistence failed: {persistence}"
            ));
        }
        match self
            .persist_terminal(checkpoint, RunStatus::Failed, guard)
            .await
        {
            Ok(()) => GraphOutcome::Failed(error.to_string()),
            Err(persistence) => GraphOutcome::Failed(persistence),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn start(
        &self,
        run_id: RunId,
        thread_id: ThreadId,
        goal: String,
        action: Action,
        snapshot_fingerprint: Option<String>,
        owner: Option<GraphOwner>,
        budget: &TaskBudget,
        cancellation: &Arc<RunCancellation>,
        guard: &Arc<GraphWriteGuard>,
    ) -> GraphOutcome {
        let existing = match self.store.load(&run_id).await {
            Ok(existing) => existing,
            Err(error) => {
                return GraphOutcome::Failed(format!("durable checkpoint load failed: {error}"));
            }
        };
        if let Some(existing) = existing {
            if existing.collected {
                return GraphOutcome::Failed(format!("run '{run_id}' has been collected"));
            }
            if existing.thread_id != thread_id
                || existing.state.goal != goal
                || !same_action(&existing.state.action, &action)
                || existing.state.snapshot_fingerprint != snapshot_fingerprint
                || existing.owner.as_ref() != owner.as_ref()
            {
                return GraphOutcome::Failed(format!(
                    "idempotency key collision for run '{run_id}'"
                ));
            }
            if let Some(interrupt) = existing.missing_skill_plan_interrupt() {
                return GraphOutcome::Interrupted(interrupt);
            }
            match existing.status {
                RunStatus::Waiting => {
                    if matches!(existing.interrupt, Some(Interrupt::Child(_))) {
                        return self
                            .resume(existing, false, budget, cancellation, guard)
                            .await;
                    }
                    return GraphOutcome::Interrupted(existing.interrupt.unwrap_or(
                        Interrupt::ContextRecovery {
                            reason: "original confirmation context is unavailable".to_string(),
                        },
                    ));
                }
                RunStatus::Completed => {
                    return match self.store.load_action(&run_id, &action.id).await {
                        Ok(Some(record)) if record.phase == ToolActionPhase::Committed => {
                            GraphOutcome::Recovered(record.output.unwrap_or_default())
                        }
                        Ok(_) => GraphOutcome::Failed(format!(
                            "completed run '{run_id}' has no committed action"
                        )),
                        Err(error) => {
                            GraphOutcome::Failed(format!("durable action load failed: {error}"))
                        }
                    };
                }
                RunStatus::Cancelled => return GraphOutcome::Cancelled,
                RunStatus::Failed => {
                    return match self.store.load_action(&run_id, &action.id).await {
                        Ok(Some(record)) if record.phase == ToolActionPhase::Uncertain => {
                            if Self::check_existing_budget(&existing, budget).is_ok() {
                                self.reconcile_action(existing, record, budget, guard).await
                            } else {
                                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                                    action_id: record.action_id,
                                    tool_name: record.tool_name,
                                })
                            }
                        }
                        Ok(Some(record)) => GraphOutcome::Failed(
                            record
                                .error
                                .map(|error| error.to_string())
                                .unwrap_or_else(|| "tool execution failed".into()),
                        ),
                        Ok(None) => GraphOutcome::Failed("tool execution failed".into()),
                        Err(error) => {
                            GraphOutcome::Failed(format!("durable action load failed: {error}"))
                        }
                    };
                }
                RunStatus::Running => {
                    return match existing.current_node {
                        NodeId::PrepareContext | NodeId::AuthorizeTool => {
                            if let Err(error) = Self::check_existing_budget(&existing, budget) {
                                return GraphOutcome::Failed(error);
                            }
                            self.advance(
                                existing,
                                NodeId::AuthorizeTool,
                                RunStatus::Running,
                                None,
                                (budget, cancellation, guard),
                            )
                            .await
                        }
                        NodeId::ExecuteTool => {
                            self.resume(existing, false, budget, cancellation, guard)
                                .await
                        }
                        _ => GraphOutcome::Failed(format!(
                            "run '{run_id}' is at an invalid recovery boundary"
                        )),
                    };
                }
            }
        }
        let budget_checkpoint = match budget.checkpoint() {
            Ok(checkpoint) => checkpoint,
            Err(error) => return GraphOutcome::Failed(error.to_string()),
        };
        let checkpoint = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id,
            thread_id,
            status: RunStatus::Running,
            current_node: NodeId::PrepareContext,
            sequence: 0,
            state: GraphState {
                skill_plan: None,
                goal,
                action,
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint,
                budget: Some(budget_checkpoint),
            },
            interrupt: None,
            updated_at: Utc::now(),
            owner,
            collected: false,
        };
        self.advance(
            checkpoint,
            NodeId::AuthorizeTool,
            RunStatus::Running,
            None,
            (budget, cancellation, guard),
        )
        .await
    }

    async fn resume(
        &self,
        mut checkpoint: GraphCheckpoint,
        approved: bool,
        budget: &TaskBudget,
        cancellation: &Arc<RunCancellation>,
        guard: &Arc<GraphWriteGuard>,
    ) -> GraphOutcome {
        if let Some(interrupt) = checkpoint.missing_skill_plan_interrupt() {
            return GraphOutcome::Interrupted(interrupt);
        }
        if let Some(
            interrupt @ (Interrupt::ExternalInput { .. } | Interrupt::ContextRecovery { .. }),
        ) = checkpoint.interrupt.clone()
        {
            return GraphOutcome::Interrupted(interrupt);
        }
        if let Some(Interrupt::Child(interruption)) = checkpoint.interrupt.clone() {
            let child = match self
                .child_checkpoint(&checkpoint, &interruption, budget)
                .await
            {
                Ok(child) => child,
                Err(reason) => {
                    return GraphOutcome::Interrupted(Interrupt::ContextRecovery { reason });
                }
            };
            if child.status != RunStatus::Completed {
                return GraphOutcome::Interrupted(Interrupt::Child(interruption));
            }
            return Box::pin(self.advance(
                checkpoint,
                NodeId::ExecuteTool,
                RunStatus::Running,
                None,
                (budget, cancellation, guard),
            ))
            .await;
        }
        if checkpoint.status == RunStatus::Failed
            && let Ok(Some(action)) = self
                .store
                .load_action(&checkpoint.run_id, &checkpoint.state.action.id)
                .await
            && action.phase == ToolActionPhase::Uncertain
        {
            if Self::check_existing_budget(&checkpoint, budget).is_ok() {
                return self
                    .reconcile_action(checkpoint, action, budget, guard)
                    .await;
            }
            return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                action_id: action.action_id,
                tool_name: action.tool_name,
            });
        }
        if checkpoint.status.is_terminal() {
            return if checkpoint.status == RunStatus::Cancelled {
                GraphOutcome::Cancelled
            } else {
                GraphOutcome::Failed("cannot resume a terminal run".to_string())
            };
        }
        let confirmation_requested = checkpoint.current_node == NodeId::AwaitConfirmation
            && checkpoint.status == RunStatus::Waiting
            && !checkpoint.state.confirmation_granted
            && matches!(&checkpoint.interrupt, Some(Interrupt::Confirmation { tool_name, .. })
                if tool_name == &checkpoint.state.action.name);
        if (checkpoint.current_node == NodeId::AwaitConfirmation
            || checkpoint.status == RunStatus::Waiting
            || matches!(&checkpoint.interrupt, Some(Interrupt::Confirmation { .. })))
            && !confirmation_requested
        {
            return GraphOutcome::Interrupted(Interrupt::ContextRecovery {
                reason: "original confirmation contract is missing or inconsistent".into(),
            });
        }
        if confirmation_requested && !approved {
            return GraphOutcome::Interrupted(checkpoint.interrupt.unwrap_or(
                Interrupt::ContextRecovery {
                    reason: "original confirmation context is unavailable".to_string(),
                },
            ));
        }
        if checkpoint.current_node == NodeId::ExecuteTool {
            match self
                .store
                .load_action(&checkpoint.run_id, &checkpoint.state.action.id)
                .await
            {
                Ok(Some(action)) if action.phase == ToolActionPhase::Committed => {
                    let output = action.output.clone().unwrap_or_default();
                    if output.content.iter().any(|content| {
                        matches!(
                            content,
                            claw_api::ToolContent::Media { .. }
                                | claw_api::ToolContent::Binary { .. }
                        )
                    }) {
                        let valid = match (&self.media, checkpoint.owner.as_ref()) {
                            (Some(media), Some(owner)) => {
                                media.verify_output(owner, &output).await.is_ok()
                            }
                            _ => false,
                        };
                        if !valid {
                            return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                                action_id: action.action_id,
                                tool_name: action.tool_name,
                            });
                        }
                    }
                    let potentially_effectful =
                        action.semantics.external_side_effect && !action.semantics.read_only;
                    let recovery = action.recovery.clone();
                    let completion_known = recovery.as_ref().is_some_and(|recovery| {
                        !matches!(
                            recovery.capabilities.completion,
                            ToolCompletionEvidence::Unknown
                        ) && self.kernel.recovery_snapshot_matches(
                            &checkpoint.state.action.name,
                            &checkpoint.state.action.arguments,
                            recovery,
                        )
                    });
                    if potentially_effectful && !completion_known {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action.action_id,
                            tool_name: action.tool_name,
                        });
                    }
                    let request = request_for_checkpoint(&checkpoint);
                    let recovery_run_id = checkpoint.run_id.clone();
                    return match self
                        .persist_terminal(checkpoint, RunStatus::Completed, guard)
                        .await
                    {
                        Ok(()) => {
                            if potentially_effectful
                                && let Some(recovery) = &recovery
                                && (!action.semantics.safety_action
                                    || recovery.physical_resource.is_some())
                                && self
                                    .kernel
                                    .release_reconciled_resource(
                                        &recovery_run_id,
                                        &request,
                                        recovery,
                                    )
                                    .is_err()
                            {
                                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                                    action_id: action.action_id,
                                    tool_name: action.tool_name,
                                })
                            } else {
                                GraphOutcome::Recovered(output)
                            }
                        }
                        Err(error) if potentially_effectful => {
                            tracing::error!(
                                action_id = %action.action_id,
                                tool_name = %action.tool_name,
                                error = %error,
                                "committed effect remains recovery-required because terminal persistence failed"
                            );
                            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                                action_id: action.action_id,
                                tool_name: action.tool_name,
                            })
                        }
                        Err(error) => GraphOutcome::Failed(error),
                    };
                }
                Ok(Some(action)) if action.phase == ToolActionPhase::Uncertain => {
                    if let Err(error) = Self::check_existing_budget(&checkpoint, budget) {
                        tracing::warn!(%error, "uncertain action cannot receive a new recovery budget");
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action.action_id,
                            tool_name: action.tool_name,
                        });
                    }
                    return self
                        .reconcile_action(checkpoint, action, budget, guard)
                        .await;
                }
                Ok(Some(action))
                    if action.phase == ToolActionPhase::Prepared
                        && !(action.semantics.read_only && action.semantics.idempotent) =>
                {
                    let mut uncertain = action;
                    uncertain.phase = ToolActionPhase::Uncertain;
                    uncertain.updated_at = Utc::now();
                    if let Err(error) = self
                        .store
                        .save_action_for_owner(
                            &uncertain,
                            checkpoint.owner.as_ref(),
                            Some(Arc::clone(guard)),
                        )
                        .await
                    {
                        return GraphOutcome::Failed(format!(
                            "durable action checkpoint failed: {error}"
                        ));
                    }
                    if Self::check_existing_budget(&checkpoint, budget).is_err() {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: uncertain.action_id,
                            tool_name: uncertain.tool_name,
                        });
                    }
                    return self
                        .reconcile_action(checkpoint, uncertain, budget, guard)
                        .await;
                }
                Ok(None) => {
                    // No action record means nothing proves whether this action
                    // already ran. Only read-only work may be dispatched again;
                    // anything else would re-enter a
                    // non-idempotent boundary that may already have produced an
                    // external side effect, so it stays `Uncertain` until an
                    // operator decides. A store that does not override
                    // `save_action`/`load_action` therefore cannot replay a
                    // committed effectful action.
                    let replayable = self
                        .kernel
                        .get_tool(&checkpoint.state.action.name)
                        .is_some_and(|tool| {
                            let semantics = tool.semantics_for(&checkpoint.state.action.arguments);
                            semantics.read_only && semantics.idempotent
                        });
                    if !replayable {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: checkpoint.state.action.id.clone(),
                            tool_name: checkpoint.state.action.name.clone(),
                        });
                    }
                }
                Ok(_) => {}
                Err(error) => return GraphOutcome::Failed(error.to_string()),
            }
        }
        if let Err(error) = Self::check_existing_budget(&checkpoint, budget) {
            return GraphOutcome::Failed(error);
        }
        checkpoint.state.confirmation_granted |= approved && confirmation_requested;
        self.advance(
            checkpoint,
            NodeId::ExecuteTool,
            RunStatus::Running,
            None,
            (budget, cancellation, guard),
        )
        .await
    }

    fn check_existing_budget(
        checkpoint: &GraphCheckpoint,
        budget: &TaskBudget,
    ) -> Result<(), String> {
        let old = checkpoint.state.budget.as_ref().ok_or_else(|| {
            "legacy graph has no trusted parent budget; automatic replay is unavailable".to_string()
        })?;
        let current = budget.checkpoint().map_err(|error| error.to_string())?;
        crate::session::validate_budget_advance(old, &current).map_err(|error| error.to_string())
    }

    async fn advance(
        &self,
        mut checkpoint: GraphCheckpoint,
        node: NodeId,
        status: RunStatus,
        interrupt: Option<Interrupt>,
        run: (&TaskBudget, &Arc<RunCancellation>, &Arc<GraphWriteGuard>),
    ) -> GraphOutcome {
        let (budget, cancellation, guard) = run;
        if node == NodeId::AuthorizeTool
            && checkpoint.state.action.name == crate::skill_run::SKILL_RUN_TOOL
            && checkpoint.state.skill_plan.is_none()
        {
            if checkpoint.graph_version < GRAPH_VERSION {
                return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                    action_id: checkpoint.state.action.id.clone(),
                    tool_name: checkpoint.state.action.name.clone(),
                });
            }
            let limit = match budget.checkpoint() {
                Ok(saved) => saved.limits.max_item_bytes,
                Err(error) => return GraphOutcome::Failed(error.to_string()),
            };
            let plan = match crate::skill_run::freeze_plan(
                &self.skills,
                &checkpoint.state.action.arguments,
                limit,
            ) {
                Ok(plan) => plan,
                Err(error) => return GraphOutcome::Failed(error.to_string()),
            };
            checkpoint.state.skill_plan = Some(Arc::new(plan));
        }
        checkpoint.sequence += 1;
        checkpoint.current_node = node;
        checkpoint.status = status;
        checkpoint.interrupt = interrupt;
        checkpoint.updated_at = Utc::now();
        let step = GraphStep {
            run_id: checkpoint.run_id.clone(),
            sequence: checkpoint.sequence,
            node,
            status,
            action_id: checkpoint.state.action.id.clone(),
            idempotency_key: format!("{}:{}", checkpoint.run_id, checkpoint.state.action.id),
            committed: false,
            created_at: checkpoint.updated_at,
        };
        // ExecuteTool's two original steps commit with Prepared before leaf I/O.
        if node != NodeId::ExecuteTool {
            if let Err(error) = self
                .store
                .save(&checkpoint, &step, Some(Arc::clone(guard)))
                .await
            {
                return GraphOutcome::Failed(format!("durable checkpoint failed: {error}"));
            }
            self.emit(&checkpoint);
        }

        match node {
            NodeId::AuthorizeTool => {
                let prepared = match self
                    .kernel
                    .prepare_tool(
                        &request_for_checkpoint(&checkpoint),
                        Some(&checkpoint.run_id),
                    )
                    .await
                {
                    Ok(prepared) => prepared,
                    Err(error) => return self.fail_before_dispatch(checkpoint, error, guard).await,
                };
                let decision = self
                    .kernel
                    .selected_policy_decision(&prepared, &checkpoint.state.action.arguments);
                match decision {
                    PolicyDecision::Confirm { reason } => {
                        let interrupt = Interrupt::Confirmation {
                            tool_name: checkpoint.state.action.name.clone(),
                            reason,
                        };
                        return Box::pin(self.advance(
                            checkpoint,
                            NodeId::AwaitConfirmation,
                            RunStatus::Waiting,
                            Some(interrupt.clone()),
                            (budget, cancellation, guard),
                        ))
                        .await;
                    }
                    PolicyDecision::Deny { reason } => {
                        let request = request_for_checkpoint(&checkpoint);
                        let result = self
                            .kernel
                            .dispatch_with_budget(request, budget.clone())
                            .await;
                        let error = ClawError::PermissionDenied(
                            result
                                .error
                                .map(|error| error.to_string())
                                .unwrap_or(reason),
                        );
                        return self.fail_before_dispatch(checkpoint, error, guard).await;
                    }
                    PolicyDecision::Allow => {}
                }
                Box::pin(self.advance(
                    checkpoint,
                    NodeId::ExecuteTool,
                    RunStatus::Running,
                    None,
                    (budget, cancellation, guard),
                ))
                .await
            }
            NodeId::AwaitConfirmation => GraphOutcome::Interrupted(checkpoint.interrupt.unwrap_or(
                Interrupt::ContextRecovery {
                    reason: "original confirmation context is unavailable".to_string(),
                },
            )),
            NodeId::ExecuteTool => {
                let setup = async {
                    if let Some(interrupt) = checkpoint.missing_skill_plan_interrupt() {
                        return Err(GraphOutcome::Interrupted(interrupt));
                    }
                    let plan_bytes = if let Some(plan) = &checkpoint.state.skill_plan {
                        let size = budget
                            .checkpoint()
                            .map_err(|error| error.to_string())
                            .and_then(|saved| {
                                plan.verify(
                                    &checkpoint.state.action.arguments,
                                    saved.limits.max_item_bytes,
                                )
                                .map_err(|error| error.to_string())
                            })
                            .map_err(GraphOutcome::Failed)?;
                        Some(
                            budget
                                .reserve_bytes(size)
                                .map_err(|error| GraphOutcome::Failed(error.to_string()))?,
                        )
                    } else {
                        None
                    };
                    let prepared = self
                        .kernel
                        .prepare_tool(
                            &request_for_checkpoint(&checkpoint),
                            Some(&checkpoint.run_id),
                        )
                        .await
                        .map_err(|error| GraphOutcome::Failed(error.to_string()))?;
                    let recovery = self
                        .kernel
                        .recovery_snapshot_for(
                            &checkpoint.state.action.name,
                            &checkpoint.state.action.arguments,
                        )
                        .ok_or_else(|| {
                            GraphOutcome::Failed("tool disappeared from the registry".to_string())
                        })?;
                    Ok((plan_bytes, prepared, recovery))
                }
                .await;
                let (_plan_bytes, prepared, recovery) = match setup {
                    Ok(setup) => setup,
                    Err(outcome) => {
                        if let Err(error) = self
                            .store
                            .save(&checkpoint, &step, Some(Arc::clone(guard)))
                            .await
                        {
                            return GraphOutcome::Failed(format!(
                                "durable checkpoint failed: {error}"
                            ));
                        }
                        self.emit(&checkpoint);
                        return outcome;
                    }
                };
                let semantics = prepared
                    .tool()
                    .semantics_for(&checkpoint.state.action.arguments);
                let mut action_record = ToolActionRecord {
                    result_metadata: None,
                    run_id: checkpoint.run_id.clone(),
                    action_id: checkpoint.state.action.id.clone(),
                    tool_name: checkpoint.state.action.name.clone(),
                    idempotency_key: format!(
                        "{}:{}",
                        checkpoint.run_id, checkpoint.state.action.id
                    ),
                    semantics,
                    phase: ToolActionPhase::Prepared,
                    output: None,
                    error: None,
                    updated_at: Utc::now(),
                    recovery: Some(recovery.clone()),
                };
                // Acquire limits before publishing Prepared. Waiting for a
                // permit is represented only by the Agent's ToolsPending
                // checkpoint, so a crash cannot misclassify a queued action as
                // an uncertain side effect.
                let mut permit = match self
                    .kernel
                    .acquire_selected_tool_permit(
                        prepared,
                        &checkpoint.state.action.arguments,
                        budget,
                    )
                    .await
                {
                    Ok(permit) => permit,
                    Err(error) => {
                        if let Err(error) = self
                            .store
                            .save(&checkpoint, &step, Some(Arc::clone(guard)))
                            .await
                        {
                            return GraphOutcome::Failed(format!(
                                "durable checkpoint failed: {error}"
                            ));
                        }
                        self.emit(&checkpoint);
                        return self.fail_before_dispatch(checkpoint, error, guard).await;
                    }
                };
                permit.expect_recovery(recovery.clone());
                let previous = checkpoint.clone();
                if let Err(error) = self
                    .persist_budget_for_action(
                        &mut checkpoint,
                        budget,
                        guard,
                        Some(&action_record),
                        Some((&previous, &step)),
                    )
                    .await
                {
                    return GraphOutcome::Failed(error);
                }
                self.emit(&previous);
                let request = request_for_checkpoint(&checkpoint);
                let recovery_request = request.clone();
                let recovery_run_id = checkpoint.run_id.clone();
                let mut result = self
                    .kernel
                    .dispatch_with_permit(
                        request,
                        checkpoint.state.confirmation_granted,
                        permit,
                        budget.clone(),
                        (Arc::clone(cancellation), recovery_run_id.clone()),
                    )
                    .await;
                if result.output.content.iter().any(|content| {
                    matches!(
                        content,
                        claw_api::ToolContent::Binary { .. } | claw_api::ToolContent::Media { .. }
                    )
                }) {
                    let Some(media) = &self.media else {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action_record.action_id,
                            tool_name: action_record.tool_name,
                        });
                    };
                    let Some(owner) = checkpoint.owner.as_ref() else {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action_record.action_id,
                            tool_name: action_record.tool_name,
                        });
                    };
                    if budget.is_cancelled() {
                        result.output = claw_api::ToolOutput::default();
                    } else {
                        match media
                            .normalize(
                                owner,
                                &action_record,
                                std::mem::take(&mut result.output),
                                Arc::clone(guard),
                            )
                            .await
                        {
                            Ok(output) => result.output = output,
                            Err(_) => {
                                return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                                    action_id: action_record.action_id,
                                    tool_name: action_record.tool_name,
                                });
                            }
                        }
                    }
                }
                if budget.is_cancelled() && result.state == ExecutionState::Succeeded {
                    result.state = if action_record.semantics.external_side_effect
                        && !action_record.semantics.read_only
                    {
                        ExecutionState::Failed
                    } else {
                        ExecutionState::Cancelled
                    };
                    result.error = Some("run cancelled while persisting the tool result".into());
                }
                if let Err(error) = self
                    .persist_budget_for_action(&mut checkpoint, budget, guard, None, None)
                    .await
                {
                    if action_record.semantics.external_side_effect
                        && !action_record.semantics.read_only
                    {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action_record.action_id,
                            tool_name: action_record.tool_name,
                        });
                    }
                    return GraphOutcome::Failed(error);
                }
                if let Some(interruption) = result
                    .error
                    .as_ref()
                    .and_then(|error| error.interruption.as_deref().cloned())
                    && checkpoint.state.action.name == crate::skill_run::SKILL_RUN_TOOL
                    && self
                        .kernel
                        .tool_registration_source(&checkpoint.state.action.name)
                        == Some("builtin")
                {
                    if let Err(error) = self
                        .child_checkpoint(&checkpoint, &interruption, budget)
                        .await
                    {
                        return GraphOutcome::Failed(error);
                    }
                    action_record.phase = ToolActionPhase::AwaitingChild;
                    action_record.error = result.error.clone();
                    action_record.updated_at = Utc::now();
                    if let Err(error) = self
                        .store
                        .save_action_for_owner(
                            &action_record,
                            checkpoint.owner.as_ref(),
                            Some(Arc::clone(guard)),
                        )
                        .await
                    {
                        return GraphOutcome::Failed(format!(
                            "durable child boundary failed: {error}"
                        ));
                    }
                    // The dispatcher ended; the child retains its own unresolved effect.
                    if action_record.semantics.external_side_effect
                        && !action_record.semantics.read_only
                        && let Err(error) = self.kernel.release_reconciled_resource(
                            &recovery_run_id,
                            &request_for_checkpoint(&checkpoint),
                            &recovery,
                        )
                    {
                        return GraphOutcome::Failed(format!(
                            "skill dispatcher settlement failed: {error}"
                        ));
                    }
                    return Box::pin(self.advance(
                        checkpoint,
                        NodeId::AwaitConfirmation,
                        RunStatus::Waiting,
                        Some(Interrupt::Child(interruption)),
                        (budget, cancellation, guard),
                    ))
                    .await;
                }
                let potentially_effectful = action_record.semantics.external_side_effect
                    && !action_record.semantics.read_only;
                let completion_known = self.kernel.recovery_snapshot_matches(
                    &checkpoint.state.action.name,
                    &checkpoint.state.action.arguments,
                    &recovery,
                ) && (!potentially_effectful
                    || !matches!(
                        recovery.capabilities.completion,
                        ToolCompletionEvidence::Unknown
                    ));
                let status = if result.state == ExecutionState::Cancelled {
                    RunStatus::Cancelled
                } else if result.state == ExecutionState::Succeeded && completion_known {
                    RunStatus::Completed
                } else {
                    RunStatus::Failed
                };
                let outcome = match status {
                    RunStatus::Completed => GraphOutcome::Completed(result.clone()),
                    RunStatus::Cancelled => GraphOutcome::Cancelled,
                    _ => GraphOutcome::Failed(
                        result
                            .error
                            .clone()
                            .map(|error| error.to_string())
                            .unwrap_or_else(|| result.output_summary.clone()),
                    ),
                };
                action_record.updated_at = Utc::now();
                action_record.output = Some(result.output.clone());
                action_record.error = result.error.clone();
                action_record.result_metadata = Some(ToolResultMetadata::from(&result));
                // Idempotency permits a deliberate retry after reconciliation;
                // it does not prove that a failed dispatch produced no effect.
                // Any non-read-only external action must therefore remain
                // uncertain when the tool cannot report a committed result.
                action_record.phase = if status == RunStatus::Completed {
                    ToolActionPhase::Committed
                } else if status == RunStatus::Cancelled
                    || result.state == ExecutionState::Denied
                    || !potentially_effectful
                {
                    ToolActionPhase::FailedBeforeEffect
                } else {
                    ToolActionPhase::Uncertain
                };
                if let Err(error) = self
                    .store
                    .save_action_for_owner(
                        &action_record,
                        checkpoint.owner.as_ref(),
                        Some(Arc::clone(guard)),
                    )
                    .await
                {
                    if potentially_effectful {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action_record.action_id,
                            tool_name: action_record.tool_name,
                        });
                    }
                    return GraphOutcome::Failed(format!("durable action commit failed: {error}"));
                }
                if action_record.phase == ToolActionPhase::Uncertain {
                    return self
                        .reconcile_action(checkpoint, action_record, budget, guard)
                        .await;
                }
                if action_record.semantics.read_only
                    && status != RunStatus::Completed
                    && !self
                        .kernel
                        .tool_isolation_persisted(&action_record.tool_name)
                {
                    return GraphOutcome::Failed(
                        "tool isolation has not been durably recorded".to_string(),
                    );
                }
                if let Err(error) = self.persist_terminal(checkpoint, status, guard).await {
                    if potentially_effectful {
                        tracing::error!(
                            action_id = %action_record.action_id,
                            tool_name = %action_record.tool_name,
                            error = %error,
                            "effectful action committed but terminal checkpoint persistence failed"
                        );
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action_record.action_id,
                            tool_name: action_record.tool_name,
                        });
                    }
                    return GraphOutcome::Failed(error);
                }
                if potentially_effectful
                    && status == RunStatus::Completed
                    && (!action_record.semantics.safety_action
                        || recovery.physical_resource.is_some())
                    && let Err(error) = self.kernel.release_reconciled_resource(
                        &recovery_run_id,
                        &recovery_request,
                        &recovery,
                    )
                {
                    return GraphOutcome::Failed(format!(
                        "physical resource remains isolated: {error}"
                    ));
                }
                outcome
            }
            NodeId::Complete => {
                if status == RunStatus::Cancelled {
                    GraphOutcome::Cancelled
                } else {
                    GraphOutcome::Failed("graph reached completion without a result".to_string())
                }
            }
            _ => GraphOutcome::Failed("unsupported graph node".to_string()),
        }
    }

    async fn persist_budget_for_action(
        &self,
        checkpoint: &mut GraphCheckpoint,
        budget: &TaskBudget,
        guard: &Arc<GraphWriteGuard>,
        prepared: Option<&ToolActionRecord>,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
    ) -> Result<(), String> {
        checkpoint.state.budget = Some(budget.checkpoint().map_err(|error| error.to_string())?);
        checkpoint.sequence += 1;
        checkpoint.updated_at = Utc::now();
        let step = GraphStep {
            run_id: checkpoint.run_id.clone(),
            sequence: checkpoint.sequence,
            node: checkpoint.current_node,
            status: checkpoint.status,
            action_id: checkpoint.state.action.id.clone(),
            idempotency_key: format!("{}:{}", checkpoint.run_id, checkpoint.state.action.id),
            committed: false,
            created_at: checkpoint.updated_at,
        };
        let result = match prepared {
            Some(action) => {
                self.store
                    .save_prepared_action(
                        checkpoint,
                        &step,
                        action,
                        previous,
                        Some(Arc::clone(guard)),
                    )
                    .await
            }
            None => {
                self.store
                    .save(checkpoint, &step, Some(Arc::clone(guard)))
                    .await
            }
        };
        result.map_err(|error| format!("durable budget checkpoint failed: {error}"))
    }

    async fn reconcile_action(
        &self,
        mut checkpoint: GraphCheckpoint,
        mut action: ToolActionRecord,
        budget: &TaskBudget,
        guard: &Arc<GraphWriteGuard>,
    ) -> GraphOutcome {
        let action_id = action.action_id.clone();
        let tool_name = action.tool_name.clone();
        let uncertain = || {
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                action_id: action_id.clone(),
                tool_name: tool_name.clone(),
            })
        };
        let Some(recovery) = action.recovery.clone() else {
            return uncertain();
        };
        if recovery.capabilities.query.is_none() {
            return uncertain();
        }
        let request = request_for_checkpoint(&checkpoint);
        let recovery_run_id = checkpoint.run_id.clone();
        if self
            .kernel
            .restore_resource_quarantine(&recovery_run_id, &request, Some(&recovery))
            .is_err()
        {
            return uncertain();
        }
        if !self.kernel.can_query_original_action(&request, &recovery) {
            return uncertain();
        }
        for attempt in 0..3 {
            if self.kernel.charge_recovery_query(budget).is_err() {
                break;
            }
            if self
                .persist_budget_for_action(&mut checkpoint, budget, guard, None, None)
                .await
                .is_err()
            {
                return uncertain();
            }
            match self
                .kernel
                .query_original_action(&recovery_run_id, &request, &recovery, budget)
                .await
            {
                Ok(ToolActionQuery::Finished { mut output, .. }) if !output.is_error => {
                    let saved = match budget.checkpoint() {
                        Ok(saved) => saved,
                        Err(_) => return uncertain(),
                    };
                    let bytes = match claw_api::budget::serialized_json_size(
                        &output,
                        saved.limits.max_item_bytes,
                    ) {
                        Ok(bytes) => bytes,
                        Err(_) => return uncertain(),
                    };
                    if budget.charge_output(bytes).is_err() {
                        return uncertain();
                    }
                    if output.content.iter().any(|content| {
                        matches!(
                            content,
                            claw_api::ToolContent::Binary { .. }
                                | claw_api::ToolContent::Media { .. }
                        )
                    }) {
                        let (Some(media), Some(owner)) = (&self.media, checkpoint.owner.as_ref())
                        else {
                            return uncertain();
                        };
                        if budget.is_cancelled() {
                            return uncertain();
                        }
                        output = match media
                            .normalize(owner, &action, output, Arc::clone(guard))
                            .await
                        {
                            Ok(output) => output,
                            Err(_) => return uncertain(),
                        };
                    }
                    if self
                        .persist_budget_for_action(&mut checkpoint, budget, guard, None, None)
                        .await
                        .is_err()
                    {
                        return uncertain();
                    }
                    action.phase = ToolActionPhase::Committed;
                    action.output = Some(output.clone());
                    action.error = None;
                    action.updated_at = Utc::now();
                    if self
                        .store
                        .save_action_for_owner(
                            &action,
                            checkpoint.owner.as_ref(),
                            Some(Arc::clone(guard)),
                        )
                        .await
                        .is_err()
                    {
                        return uncertain();
                    }
                    if self
                        .persist_terminal(checkpoint, RunStatus::Completed, guard)
                        .await
                        .is_err()
                    {
                        return uncertain();
                    }
                    if self
                        .kernel
                        .release_reconciled_resource(&recovery_run_id, &request, &recovery)
                        .is_err()
                    {
                        return uncertain();
                    }
                    return GraphOutcome::Recovered(output);
                }
                Ok(ToolActionQuery::Unknown | ToolActionQuery::Pending { .. }) | Err(_) => {
                    if attempt < 2 {
                        let delay = budget
                            .remaining(claw_api::budget::BudgetPhase::Recovery)
                            .min(std::time::Duration::from_millis(250));
                        if delay.is_zero() {
                            break;
                        }
                        tokio::time::sleep(delay).await;
                    }
                }
                Ok(ToolActionQuery::Finished { .. }) => break,
            }
        }
        uncertain()
    }

    async fn persist_terminal(
        &self,
        mut checkpoint: GraphCheckpoint,
        status: RunStatus,
        guard: &Arc<GraphWriteGuard>,
    ) -> Result<(), String> {
        checkpoint.sequence += 1;
        checkpoint.current_node = NodeId::Complete;
        checkpoint.status = status;
        checkpoint.interrupt = None;
        checkpoint.updated_at = Utc::now();
        let step = GraphStep {
            run_id: checkpoint.run_id.clone(),
            sequence: checkpoint.sequence,
            node: NodeId::Complete,
            status,
            action_id: checkpoint.state.action.id.clone(),
            idempotency_key: format!("{}:{}", checkpoint.run_id, checkpoint.state.action.id),
            committed: true,
            created_at: checkpoint.updated_at,
        };
        self.store
            .save(&checkpoint, &step, Some(Arc::clone(guard)))
            .await
            .map_err(|error| format!("durable terminal checkpoint failed: {error}"))?;
        self.emit(&checkpoint);
        Ok(())
    }

    fn emit(&self, checkpoint: &GraphCheckpoint) {
        let _ = self.events.send(GraphEvent {
            run_id: checkpoint.run_id.clone(),
            thread_id: checkpoint.thread_id.clone(),
            sequence: checkpoint.sequence,
            node: checkpoint.current_node,
            status: checkpoint.status,
            at: checkpoint.updated_at,
        });
    }
}

#[cfg(test)]
mod tests {
    struct UnfrozenSkillTool(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait]
    impl claw_api::Tool for UnfrozenSkillTool {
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
        fn name(&self) -> &str {
            crate::skill_run::SKILL_RUN_TOOL
        }
        fn description(&self) -> &str {
            "Detect forbidden dispatch of an unknown legacy plan"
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
        async fn execute(&self, _: serde_json::Value) -> claw_api::Result<String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("executed".into())
        }
    }

    #[tokio::test]
    async fn legacy_skill_without_frozen_plan_never_rebuilds_or_dispatches() {
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = ToolRegistry::with_tools(vec![Arc::new(UnfrozenSkillTool(calls.clone()))]);
        let store = Arc::new(MemoryCheckpointStore::default());
        let template: claw_api::SkillTemplate = serde_json::from_value(serde_json::json!({
            "id":"legacy", "description":"new template", "prompt":"new plan",
            "source":"/tmp/legacy/SKILL.md", "fingerprint":"new-template",
            "input_schema":{"type":"object","properties":{}}, "allowed_tools":["leaf"],
            "execution":{"steps":[{"action":"leaf","args":{}}]}
        }))
        .unwrap();
        let runner = GraphRunner::new(
            Arc::new(ExecutionKernel::new(registry, PolicyGate::default())),
            store.clone(),
        )
        .with_skill_templates(Arc::new(vec![template]));
        let budget = TaskBudget::new(ResourceLimits::default(), std::time::Instant::now()).unwrap();
        let action = Action::new(
            "legacy-action",
            ActionKind::Custom(crate::skill_run::SKILL_RUN_TOOL.into()),
            crate::skill_run::SKILL_RUN_TOOL,
            serde_json::json!({"invocations":[{"skill":"legacy","arguments":{}}]}),
        );
        let checkpoint = GraphCheckpoint {
            graph_version: 1,
            run_id: "legacy-run".into(),
            thread_id: "legacy-thread".into(),
            status: RunStatus::Running,
            current_node: NodeId::AuthorizeTool,
            sequence: 1,
            state: GraphState {
                goal: "legacy skill".into(),
                action: action.clone(),
                parent_namespace: vec![],
                confirmation_granted: false,
                snapshot_fingerprint: None,
                budget: Some(budget.checkpoint().unwrap()),
                skill_plan: None,
            },
            interrupt: None,
            updated_at: Utc::now(),
            owner: None,
            collected: false,
        };
        let step = GraphStep {
            run_id: checkpoint.run_id.clone(),
            sequence: 1,
            node: NodeId::AuthorizeTool,
            status: RunStatus::Running,
            action_id: action.id.clone(),
            idempotency_key: "legacy-run:legacy-action".into(),
            committed: false,
            created_at: Utc::now(),
        };
        store.save(&checkpoint, &step, None).await.unwrap();
        for command in [
            GraphCommand::Start {
                run_id: "legacy-run".into(),
                thread_id: "legacy-thread".into(),
                goal: "legacy skill".into(),
                action,
            },
            GraphCommand::Resume {
                run_id: "legacy-run".into(),
                approved: true,
            },
        ] {
            let outcome = runner.command_with_budget(command, budget.clone()).await;
            assert!(
                matches!(
                    outcome,
                    GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
                ),
                "{outcome:?}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            store
                .load("legacy-run")
                .await
                .unwrap()
                .unwrap()
                .state
                .skill_plan
                .is_none()
        );
    }

    use super::*;
    use async_trait::async_trait;
    use claw_api::{
        ActionKind, Tool, ToolExecutionContext, ToolLimits, ToolOutput, ToolRisk, ToolSemantics,
    };
    use claw_tools::{PolicyGate, ToolRegistry};
    use serde_json::Value;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use tokio::sync::{Notify, Semaphore};

    struct ConfirmTool;

    struct CountingTool(Arc<AtomicUsize>);

    struct FailingSideEffectTool(Arc<AtomicUsize>);

    #[derive(Default)]
    struct FailingTerminalStore {
        inner: MemoryCheckpointStore,
    }

    #[async_trait]
    impl CheckpointStore for FailingTerminalStore {
        async fn save(
            &self,
            checkpoint: &GraphCheckpoint,
            step: &GraphStep,
            guard: Option<Arc<GraphWriteGuard>>,
        ) -> claw_api::Result<()> {
            if checkpoint.current_node == NodeId::Complete {
                return Err(claw_api::ClawError::Database(
                    "injected terminal checkpoint failure".to_string(),
                ));
            }
            self.inner.save(checkpoint, step, guard).await
        }

        async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
            self.inner.load(run_id).await
        }

        async fn cancel(
            &self,
            run_id: &str,
            reason: &str,
            guard: Option<Arc<GraphWriteGuard>>,
        ) -> claw_api::Result<Option<GraphCheckpoint>> {
            self.inner.cancel(run_id, reason, guard).await
        }

        async fn save_action(&self, action: &ToolActionRecord) -> claw_api::Result<()> {
            self.inner.save_action(action).await
        }

        async fn load_action(
            &self,
            run_id: &str,
            action_id: &str,
        ) -> claw_api::Result<Option<ToolActionRecord>> {
            self.inner.load_action(run_id, action_id).await
        }
    }

    struct ContextRecordingTool(Arc<Mutex<Vec<String>>>);

    struct LaneTool {
        started: Arc<AtomicUsize>,
        started_notify: Arc<Notify>,
        release: Arc<Semaphore>,
    }

    macro_rules! owned_test_work {
        () => {
            fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
                ToolRecoveryCapabilities {
                    local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
                    completion: ToolCompletionEvidence::ExecutionFinished,
                    ..ToolRecoveryCapabilities::default()
                }
            }
        };
    }

    #[async_trait]
    impl Tool for ContextRecordingTool {
        owned_test_work!();
        fn name(&self) -> &str {
            "context_recording"
        }
        fn description(&self) -> &str {
            "records the trusted execution identity"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            Ok("done".to_string())
        }
        async fn execute_output_with_context(
            &self,
            _arguments: Value,
            context: &ToolExecutionContext,
        ) -> claw_api::Result<ToolOutput> {
            self.0
                .lock()
                .expect("trace recorder mutex should not be poisoned")
                .push(context.trace_id.clone());
            Ok(ToolOutput::text("done"))
        }
    }

    #[async_trait]
    impl Tool for CountingTool {
        owned_test_work!();
        fn name(&self) -> &str {
            "counting"
        }
        fn description(&self) -> &str {
            "non-idempotent counting test tool"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            Ok((self.0.fetch_add(1, Ordering::SeqCst) + 1).to_string())
        }
    }

    #[async_trait]
    impl Tool for FailingSideEffectTool {
        owned_test_work!();
        fn name(&self) -> &str {
            "failing_side_effect"
        }
        fn description(&self) -> &str {
            "changes state and then reports an error"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(claw_api::ClawError::Tool(
                "remote acknowledgement was lost".to_string(),
            ))
        }

        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                idempotent: true,
                ..ToolSemantics::default()
            }
        }
    }

    #[async_trait]
    impl Tool for LaneTool {
        owned_test_work!();
        fn name(&self) -> &str {
            "lane"
        }
        fn description(&self) -> &str {
            "test tool with action-sensitive safety semantics"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        fn limits(&self) -> ToolLimits {
            ToolLimits {
                max_concurrency: 4,
                ..ToolLimits::default()
            }
        }
        fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
            if arguments
                .get("safety")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                ToolSemantics {
                    safety_action: true,
                    ..ToolSemantics::default()
                }
            } else {
                ToolSemantics {
                    read_only: true,
                    idempotent: true,
                    external_side_effect: false,
                    ..ToolSemantics::default()
                }
            }
        }
        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            self.started.fetch_add(1, Ordering::AcqRel);
            self.started_notify.notify_waiters();
            let permit =
                self.release.acquire().await.map_err(|_| {
                    claw_api::ClawError::ResourceLimit("test release closed".into())
                })?;
            drop(permit);
            Ok("released".to_string())
        }
    }

    #[async_trait]
    impl Tool for ConfirmTool {
        owned_test_work!();
        fn name(&self) -> &str {
            "confirm"
        }
        fn description(&self) -> &str {
            "confirmation test tool"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
            Ok("done".to_string())
        }
        fn requires_confirmation(&self) -> bool {
            true
        }
        fn classify(&self, _arguments: &Value) -> ToolRisk {
            ToolRisk::High
        }
    }

    fn runner() -> (GraphRunner, Arc<MemoryCheckpointStore>) {
        let mut registry = ToolRegistry::new();
        registry.register(ConfirmTool).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let store = Arc::new(MemoryCheckpointStore::default());
        (GraphRunner::new(kernel, store.clone()), store)
    }

    #[tokio::test]
    async fn graph_write_diagnostics_preserve_owner_generation_and_work_lifetime() {
        fn sample_with_held_lock<T>(
            held: T,
            runner: &GraphRunner,
            owner: &GraphOwner,
        ) -> claw_api::Result<Option<GraphWriteDiagnosticPage>> {
            let observed = std::thread::scope(|scope| {
                let (sender, receiver) = std::sync::mpsc::channel();
                let probe = scope.spawn(move || {
                    sender
                        .send(runner.try_graph_write_diagnostics_for_owner(owner))
                        .unwrap();
                });
                let observed = receiver.recv_timeout(Duration::from_secs(1));
                drop(held);
                probe.join().unwrap();
                observed
            });
            observed.expect("the observation must return before its lock is released")
        }

        let (runner, _) = runner();
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "trace".into(),
        };
        let state = runner.run_cancellation("run", &budget, Some(&owner)).await;
        let old = state.observe_write("run", Some("action"), Some(1)).unwrap();
        old.stage(GraphWriteStage::LedgerReservation);
        let current = state.observe_write("run", Some("action"), Some(2)).unwrap();
        current.stage(GraphWriteStage::SqliteConnection);
        old.stage(GraphWriteStage::SqliteCommit);
        drop(old);
        let page = runner
            .graph_write_diagnostics_for_owner(&owner)
            .await
            .unwrap();
        assert_eq!(page.writes.len(), 1);
        assert_eq!(page.writes[0].sequence, Some(2));
        assert_eq!(page.writes[0].stage, GraphWriteStage::SqliteConnection);
        assert!(!page.writes[0].finished);
        let frozen = runner
            .try_graph_write_diagnostics_for_owner(&owner)
            .unwrap()
            .unwrap();
        assert_eq!(frozen.writes.len(), 1);
        assert_eq!(frozen.writes[0].run_id, "run");
        assert_eq!(frozen.writes[0].action_id.as_deref(), Some("action"));
        assert_eq!(frozen.writes[0].sequence, Some(2));
        assert!(!frozen.writes[0].finished);
        assert_eq!(Arc::strong_count(&state), 1);
        let map_lock = runner.run_cancellations.lock().await;
        assert!(
            sample_with_held_lock(map_lock, &runner, &owner)
                .unwrap()
                .is_none()
        );
        let write_lock = state.write.lock().unwrap();
        assert!(
            sample_with_held_lock(write_lock, &runner, &owner)
                .unwrap()
                .is_none()
        );
        for field in ["namespace", "thread_id", "request_id", "trace_id"] {
            let mut other = owner.clone();
            match field {
                "namespace" => other.namespace = "other".into(),
                "thread_id" => other.thread_id = "other".into(),
                "request_id" => other.request_id = "other".into(),
                "trace_id" => other.trace_id = "other".into(),
                _ => unreachable!(),
            }
            assert!(
                runner
                    .graph_write_diagnostics_for_owner(&other)
                    .await
                    .unwrap()
                    .writes
                    .is_empty(),
                "{field}"
            );
            assert!(
                runner
                    .try_graph_write_diagnostics_for_owner(&other)
                    .unwrap()
                    .unwrap()
                    .writes
                    .is_empty(),
                "{field}"
            );
        }
        for _ in 0..MAX_GRAPH_WRITE_STAGES {
            current.stage(GraphWriteStage::SqliteBegin);
            current.stage(GraphWriteStage::SqliteWrite);
        }
        drop(current);
        let first = runner
            .graph_write_diagnostics_for_owner(&owner)
            .await
            .unwrap();
        let second = runner
            .graph_write_diagnostics_for_owner(&owner)
            .await
            .unwrap();
        assert!(first.writes[0].finished);
        assert_eq!(first.writes[0].stages.len(), MAX_GRAPH_WRITE_STAGES);
        assert!(first.writes[0].stages_truncated);
        assert_eq!(first.writes[0].elapsed_us, second.writes[0].elapsed_us);
        let immediate = runner
            .try_graph_write_diagnostics_for_owner(&owner)
            .unwrap()
            .unwrap();
        assert!(immediate.writes[0].finished);
        assert_eq!(immediate.writes[0].stages.len(), MAX_GRAPH_WRITE_STAGES);
        assert!(immediate.writes[0].stages_truncated);
        assert_eq!(immediate.writes[0].elapsed_us, first.writes[0].elapsed_us);
        assert_eq!(frozen.writes[0].stage, GraphWriteStage::SqliteConnection);
        assert!(!frozen.writes[0].finished);
        assert_eq!(budget.snapshot().usage.tool_calls, 0);
        assert_eq!(budget.snapshot().usage.provider_calls, 0);
        assert_eq!(budget.active_work(), 0);
        let late = state.observe_write("run", None, None).unwrap();
        drop(state);
        late.stage(GraphWriteStage::WalSettlement);
        assert!(
            runner
                .graph_write_diagnostics_for_owner(&owner)
                .await
                .unwrap()
                .writes
                .is_empty()
        );
    }

    #[tokio::test]
    async fn graph_write_diagnostics_bound_the_page_and_report_missing_state() {
        let (runner, _) = runner();
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "trace".into(),
        };
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let mut states = Vec::new();
        for index in 0..=MAX_GRAPH_WRITE_DIAGNOSTICS {
            let run_id = format!("run-{index}");
            let state = runner
                .run_cancellation(&run_id, &budget, Some(&owner))
                .await;
            drop(
                state
                    .observe_write(&run_id, Some("action"), Some(1))
                    .unwrap(),
            );
            states.push(state);
        }
        let page = runner
            .graph_write_diagnostics_for_owner(&owner)
            .await
            .unwrap();
        assert_eq!(page.writes.len(), MAX_GRAPH_WRITE_DIAGNOSTICS);
        assert!(page.truncated);
        assert!(page.writes.iter().all(|write| write.finished));
        let immediate = runner
            .try_graph_write_diagnostics_for_owner(&owner)
            .unwrap()
            .unwrap();
        assert_eq!(immediate.writes.len(), MAX_GRAPH_WRITE_DIAGNOSTICS);
        assert!(immediate.truncated);
        assert!(immediate.writes.iter().all(|write| write.finished));
        drop(states);
        let page = runner
            .graph_write_diagnostics_for_owner(&owner)
            .await
            .unwrap();
        assert!(page.writes.is_empty());
        assert!(!page.truncated);
        let immediate = runner
            .try_graph_write_diagnostics_for_owner(&owner)
            .unwrap()
            .unwrap();
        assert!(immediate.writes.is_empty());
        assert!(!immediate.truncated);
    }

    #[tokio::test]
    async fn missing_confirmation_cannot_be_replaced_by_an_approval_boolean() {
        for mismatch in [
            "wrong-node",
            "missing",
            "wrong-tool",
            "wrong-status",
            "already-granted",
            "missing-node",
        ] {
            let (runner, store) = runner();
            let budget =
                TaskBudget::new(ResourceLimits::default(), std::time::Instant::now()).unwrap();
            let run_id = "missing-original-confirmation";
            let first = runner
                .command_with_budget(
                    GraphCommand::Start {
                        run_id: run_id.into(),
                        thread_id: "original-thread".into(),
                        goal: "original goal".into(),
                        action: Action::new(
                            "original-action",
                            ActionKind::Custom("confirm".into()),
                            "confirm",
                            serde_json::json!({}),
                        ),
                    },
                    budget.clone(),
                )
                .await;
            assert!(matches!(
                first,
                GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
            ));
            let mut checkpoint = store.load(run_id).await.unwrap().unwrap();
            match mismatch {
                "wrong-node" => checkpoint.current_node = NodeId::AuthorizeTool,
                "missing" => checkpoint.interrupt = None,
                "wrong-tool" => {
                    checkpoint.interrupt = Some(Interrupt::Confirmation {
                        tool_name: "another-tool".into(),
                        reason: "original".into(),
                    })
                }
                "wrong-status" => checkpoint.status = RunStatus::Running,
                "already-granted" => checkpoint.state.confirmation_granted = true,
                "missing-node" => {
                    checkpoint.interrupt = None;
                    checkpoint.current_node = NodeId::PrepareContext;
                }
                _ => unreachable!(),
            }
            let before = checkpoint.clone();
            store
                .checkpoints
                .lock()
                .await
                .insert(run_id.into(), checkpoint);
            let mut events = runner.subscribe();
            let reply = runner
                .command_with_budget(
                    GraphCommand::Resume {
                        run_id: run_id.into(),
                        approved: true,
                    },
                    budget,
                )
                .await;
            let persisted = store.load(run_id).await.unwrap().unwrap();
            assert!(
                store
                    .load_action(run_id, "original-action")
                    .await
                    .unwrap()
                    .is_none(),
                "{mismatch}: approval without the original contract prepared or dispatched work: {reply:?}"
            );
            assert_eq!(persisted.sequence, before.sequence, "{mismatch}");
            assert_eq!(persisted.status, before.status, "{mismatch}");
            assert_eq!(
                persisted.state.confirmation_granted, before.state.confirmation_granted,
                "{mismatch}"
            );
            assert_eq!(persisted.state.budget, before.state.budget, "{mismatch}");
            assert!(
                matches!(
                    reply,
                    GraphOutcome::Interrupted(Interrupt::ContextRecovery { .. })
                ),
                "{mismatch}: {reply:?}"
            );
            assert!(
                matches!(
                    events.try_recv(),
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty)
                ),
                "{mismatch}"
            );
        }
    }

    #[tokio::test]
    async fn frozen_child_control_rejects_payload_identity_mismatch() {
        let (runner, store) = runner();
        let budget = TaskBudget::new(ResourceLimits::default(), std::time::Instant::now()).unwrap();
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "request-thread".into(),
            request_id: "original-request".into(),
            trace_id: "original-trace".into(),
        };
        let template: claw_api::SkillTemplate = serde_json::from_value(serde_json::json!({
            "id":"boundary", "description":"original skill", "prompt":"original plan",
            "source":"/tmp/boundary/SKILL.md", "fingerprint":"original-template",
            "input_schema":{"type":"object","properties":{}}, "allowed_tools":["confirm"],
            "execution":{"steps":[{"action":"confirm","args":{}}]}
        }))
        .unwrap();
        let arguments = serde_json::json!({"invocations":[{"skill":"boundary","arguments":{}}]});
        let plan = crate::skill_run::freeze_plan(
            &[template],
            &arguments,
            budget.checkpoint().unwrap().limits.max_item_bytes,
        )
        .unwrap();
        let mut parent = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id: "parent-run".into(),
            thread_id: "original-thread".into(),
            status: RunStatus::Waiting,
            current_node: NodeId::ExecuteTool,
            sequence: 1,
            state: GraphState {
                goal: "original goal".into(),
                action: Action::new(
                    "outer-action",
                    ActionKind::Custom(crate::skill_run::SKILL_RUN_TOOL.into()),
                    crate::skill_run::SKILL_RUN_TOOL,
                    arguments,
                ),
                parent_namespace: vec![],
                confirmation_granted: false,
                snapshot_fingerprint: Some("original-snapshot".into()),
                budget: Some(budget.checkpoint().unwrap()),
                skill_plan: Some(Arc::new(plan)),
            },
            interrupt: None,
            updated_at: Utc::now(),
            owner: Some(owner.clone()),
            collected: false,
        };
        let action_id = parent
            .state
            .skill_plan
            .as_ref()
            .unwrap()
            .child_action_id(
                &parent.run_id,
                &parent.state.action.id,
                0,
                0,
                budget.checkpoint().unwrap().limits.max_item_bytes,
            )
            .unwrap();
        let child_run_id = format!("agent:{}:tool:{action_id}", owner.trace_id);
        let first = runner
            .command_with_owner_and_budget(
                GraphCommand::StartWithSnapshot {
                    run_id: child_run_id.clone(),
                    thread_id: parent.thread_id.clone(),
                    goal: "original child".into(),
                    action: Action::new(
                        action_id.clone(),
                        ActionKind::Custom("confirm".into()),
                        "confirm",
                        serde_json::json!({}),
                    ),
                    snapshot_fingerprint: "original-snapshot".into(),
                },
                Some(owner.clone()),
                budget.clone(),
            )
            .await;
        let GraphOutcome::Interrupted(Interrupt::Confirmation { tool_name, reason }) = first else {
            panic!("expected an original child confirmation: {first:?}")
        };
        let interruption = claw_api::ToolInterruption::Confirmation {
            trace_id: owner.trace_id.clone(),
            run_id: child_run_id.clone(),
            tool_name,
            reason,
        };
        parent.interrupt = Some(Interrupt::Child(interruption.clone()));
        store
            .checkpoints
            .lock()
            .await
            .insert(parent.run_id.clone(), parent.clone());
        let original = store.load(&child_run_id).await.unwrap().unwrap();
        assert!(
            runner
                .child_checkpoint(&parent, &interruption, &budget)
                .await
                .is_ok()
        );
        for mismatch in [
            "action_id",
            "run_id",
            "thread_id",
            "tool",
            "owner",
            "snapshot",
            "arguments",
        ] {
            let mut child = original.clone();
            match mismatch {
                "action_id" => child.state.action.id = "different-action".into(),
                "run_id" => child.run_id = "different-run".into(),
                "thread_id" => child.thread_id = "different-thread".into(),
                "tool" => child.state.action.name = "different-tool".into(),
                "owner" => child.owner = None,
                "snapshot" => child.state.snapshot_fingerprint = None,
                "arguments" => child.state.action.arguments = serde_json::json!({"changed": true}),
                _ => unreachable!(),
            }
            store
                .checkpoints
                .lock()
                .await
                .insert(child_run_id.clone(), child);
            assert!(
                runner
                    .child_checkpoint(&parent, &interruption, &budget)
                    .await
                    .is_err(),
                "{mismatch}"
            );
            let reply = runner
                .command_with_owner_and_budget(
                    GraphCommand::Resume {
                        run_id: parent.run_id.clone(),
                        approved: true,
                    },
                    Some(owner.clone()),
                    budget.clone(),
                )
                .await;
            assert!(
                matches!(
                    reply,
                    GraphOutcome::Interrupted(Interrupt::ContextRecovery { .. })
                ),
                "{mismatch}: {reply:?}"
            );
            let retained = store.load(&parent.run_id).await.unwrap().unwrap();
            assert_eq!(retained.sequence, parent.sequence);
            assert_eq!(retained.state.budget, parent.state.budget);
            assert!(
                store
                    .load_action(&child_run_id, &action_id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                store
                    .load_action(&parent.run_id, &parent.state.action.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(!budget.is_cancelled());
        }
        store
            .checkpoints
            .lock()
            .await
            .insert(child_run_id, original);
        assert!(
            runner
                .child_checkpoint(&parent, &interruption, &budget)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn different_runs_in_same_thread_share_tool_execution_identity() {
        let trace_ids = Arc::new(Mutex::new(Vec::new()));
        let mut registry = ToolRegistry::new();
        registry
            .register(ContextRecordingTool(Arc::clone(&trace_ids)))
            .unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
        let thread_id = "thread-shared";

        for (run_id, action_id) in [
            ("agent:thread-shared:tool:call-1", "action-1"),
            ("agent:thread-shared:tool:call-2", "action-2"),
        ] {
            assert!(matches!(
                runner
                    .command(GraphCommand::Start {
                        run_id: run_id.to_string(),
                        thread_id: thread_id.to_string(),
                        goal: "record execution identity".to_string(),
                        action: Action::new(
                            action_id,
                            ActionKind::Custom("context_recording".to_string()),
                            "context_recording",
                            serde_json::json!({}),
                        ),
                    })
                    .await,
                GraphOutcome::Completed(_)
            ));
        }

        assert_eq!(
            *trace_ids
                .lock()
                .expect("trace recorder mutex should not be poisoned"),
            vec![thread_id.to_string(), thread_id.to_string()]
        );
    }

    #[tokio::test]
    async fn trusted_snapshot_identity_is_frozen_in_graph_checkpoint() {
        let (runner, store) = runner();
        let fingerprint = "snapshot-abc".to_string();
        let action = Action::new(
            "action-trusted",
            ActionKind::Custom("confirm".to_string()),
            "confirm",
            serde_json::json!({}),
        );
        let outcome = runner
            .command(GraphCommand::StartWithSnapshot {
                run_id: "run-trusted".to_string(),
                thread_id: "thread-trusted".to_string(),
                goal: "confirm trusted snapshot".to_string(),
                action: action.clone(),
                snapshot_fingerprint: fingerprint.clone(),
            })
            .await;
        assert!(matches!(outcome, GraphOutcome::Interrupted(_)));
        let checkpoint = store
            .load("run-trusted")
            .await
            .expect("checkpoint load")
            .expect("trusted checkpoint");
        assert_eq!(
            checkpoint.state.snapshot_fingerprint.as_deref(),
            Some(fingerprint.as_str())
        );

        let collision = runner
            .command(GraphCommand::StartWithSnapshot {
                run_id: "run-trusted".to_string(),
                thread_id: "thread-trusted".to_string(),
                goal: "confirm trusted snapshot".to_string(),
                action,
                snapshot_fingerprint: "different-snapshot".to_string(),
            })
            .await;
        assert!(matches!(
            collision,
            GraphOutcome::Failed(error) if error.contains("idempotency key collision")
        ));
    }

    #[tokio::test]
    async fn confirmation_is_checkpointed_before_it_is_returned() {
        let (runner, store) = runner();
        let outcome = runner
            .command(GraphCommand::Start {
                run_id: "run-1".to_string(),
                thread_id: "thread-1".to_string(),
                goal: "confirm".to_string(),
                action: Action::new(
                    "action-1",
                    ActionKind::Custom("confirm".to_string()),
                    "confirm",
                    serde_json::json!({}),
                ),
            })
            .await;
        assert!(matches!(
            outcome,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        let checkpoint = store.load("run-1").await.unwrap().unwrap();
        assert_eq!(checkpoint.status, RunStatus::Waiting);
        assert_eq!(checkpoint.current_node, NodeId::AwaitConfirmation);

        let outcome = runner
            .command(GraphCommand::Resume {
                run_id: "run-1".to_string(),
                approved: true,
            })
            .await;
        assert!(matches!(outcome, GraphOutcome::Completed(_)));
        assert_eq!(
            store.load("run-1").await.unwrap().unwrap().status,
            RunStatus::Completed
        );
    }

    #[tokio::test]
    async fn expired_budget_does_not_block_cancelling_a_waiting_graph() {
        let (runner, store) = runner();
        let start = runner
            .command(GraphCommand::Start {
                run_id: "expired-cancel".to_string(),
                thread_id: "original-thread".to_string(),
                goal: "confirm".to_string(),
                action: Action::new(
                    "original-action",
                    ActionKind::Custom("confirm".to_string()),
                    "confirm",
                    serde_json::json!({}),
                ),
            })
            .await;
        assert!(matches!(
            start,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        let mut saved = TaskBudget::new(
            ResourceLimits::default(),
            std::time::Instant::now() - std::time::Duration::from_secs(60),
        )
        .unwrap()
        .checkpoint()
        .unwrap();
        saved.usage.provider_calls = 1;
        saved.usage.tool_calls = 1;
        let expired =
            TaskBudget::from_checkpoint(saved.clone(), std::time::Instant::now(), Utc::now())
                .unwrap();
        let mut checkpoint = store.load("expired-cancel").await.unwrap().unwrap();
        checkpoint.state.budget = Some(saved.clone());
        let step = GraphStep {
            run_id: checkpoint.run_id.clone(),
            sequence: checkpoint.sequence,
            node: checkpoint.current_node,
            status: checkpoint.status,
            action_id: checkpoint.state.action.id.clone(),
            idempotency_key: "expired-cancel:original-action".into(),
            committed: false,
            created_at: Utc::now(),
        };
        store.save(&checkpoint, &step, None).await.unwrap();
        let outcome = runner
            .command_with_budget(
                GraphCommand::Cancel {
                    run_id: checkpoint.run_id.clone(),
                    reason: "rejected".into(),
                },
                expired.clone(),
            )
            .await;
        assert!(matches!(outcome, GraphOutcome::Cancelled));
        let final_checkpoint = store.load(&checkpoint.run_id).await.unwrap().unwrap();
        assert_eq!(final_checkpoint.status, RunStatus::Cancelled);
        assert_eq!(final_checkpoint.state.budget, Some(saved));
        let usage = expired.snapshot().usage;
        assert_eq!(usage.provider_calls, 1);
        assert_eq!(usage.tool_calls, 1);
        assert_eq!(expired.active_work(), 0);
    }

    #[tokio::test]
    async fn cancelled_waiter_keeps_cancel_locks_and_slot_until_store_finishes() {
        struct BlockingCancelStore {
            inner: MemoryCheckpointStore,
            operation: crate::file_lock::FileLock,
            entered: Notify,
            release: Notify,
        }

        #[async_trait]
        impl CheckpointStore for BlockingCancelStore {
            async fn lock_operation(&self) -> claw_api::Result<Option<std::fs::File>> {
                self.operation.shared().await.map(Some)
            }

            async fn save(
                &self,
                checkpoint: &GraphCheckpoint,
                step: &GraphStep,
                guard: Option<Arc<GraphWriteGuard>>,
            ) -> claw_api::Result<()> {
                let _operation = self.lock_operation().await?;
                self.inner.save(checkpoint, step, guard).await
            }

            async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
                self.inner.load(run_id).await
            }

            async fn cancel(
                &self,
                run_id: &str,
                reason: &str,
                guard: Option<Arc<GraphWriteGuard>>,
            ) -> claw_api::Result<Option<GraphCheckpoint>> {
                let _operation = self.lock_operation().await?;
                assert!(
                    guard
                        .as_ref()
                        .is_some_and(|guard| guard.permits_cancel(run_id))
                );
                self.entered.notify_one();
                self.release.notified().await;
                self.inner.cancel(run_id, reason, guard).await
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let lock = crate::file_lock::FileLock::for_database(
            &directory.path().join("graph.sqlite3"),
            crate::file_lock::LockKind::Operations,
        )
        .unwrap();
        let store = Arc::new(BlockingCancelStore {
            inner: MemoryCheckpointStore::default(),
            operation: lock.clone(),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let mut registry = ToolRegistry::new();
        registry.register(ConfirmTool).unwrap();
        let runner = GraphRunner::new(
            Arc::new(ExecutionKernel::new(registry, PolicyGate::default())),
            store.clone(),
        );
        assert!(matches!(
            runner
                .command(GraphCommand::Start {
                    run_id: "cancel-locks".into(),
                    thread_id: "thread".into(),
                    goal: "confirm".into(),
                    action: Action::new(
                        "action",
                        ActionKind::Custom("confirm".into()),
                        "confirm",
                        serde_json::json!({})
                    ),
                })
                .await,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        let expired = TaskBudget::new(
            ResourceLimits::default(),
            std::time::Instant::now() - std::time::Duration::from_secs(60),
        )
        .unwrap();
        let waiter = {
            let runner = runner.clone();
            tokio::spawn(async move {
                runner
                    .command_with_budget(
                        GraphCommand::Cancel {
                            run_id: "cancel-locks".into(),
                            reason: "rejected".into(),
                        },
                        expired,
                    )
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), store.entered.notified())
            .await
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        let run_lock = runner.run_lock("cancel-locks").await;
        assert!(run_lock.try_lock().is_err());
        assert!(lock.try_exclusive().await.unwrap().is_none());
        assert_eq!(runner.cancellation_slots.available_permits(), 7);
        store.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if runner.cancellation_slots.available_permits() == 8 && run_lock.try_lock().is_ok()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(lock.try_exclusive().await.unwrap().is_some());
        assert_eq!(
            store.load("cancel-locks").await.unwrap().unwrap().status,
            RunStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn graph_selects_safety_lane_from_action_semantics_before_prepared() {
        let started = Arc::new(AtomicUsize::new(0));
        let started_notify = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let mut registry = ToolRegistry::new();
        registry
            .register(LaneTool {
                started: Arc::clone(&started),
                started_notify: Arc::clone(&started_notify),
                release: Arc::clone(&release),
            })
            .unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));

        let make_command = |index: usize, safety: bool| GraphCommand::Start {
            run_id: format!("lane-run-{index}"),
            thread_id: format!("lane-thread-{index}"),
            goal: "exercise dispatch lanes".to_string(),
            action: Action::new(
                format!("lane-action-{index}"),
                ActionKind::Custom("lane".to_string()),
                "lane",
                serde_json::json!({"safety": safety}),
            ),
        };

        let mut ordinary = Vec::new();
        for index in 0..4 {
            let runner = runner.clone();
            let command = make_command(index, false);
            ordinary.push(tokio::spawn(async move { runner.command(command).await }));
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while started.load(Ordering::Acquire) < 4 {
                started_notify.notified().await;
            }
        })
        .await
        .expect("ordinary graph actions did not fill the normal lane");

        let safety_runner = runner.clone();
        let safety_command = make_command(4, true);
        let safety = tokio::spawn(async move { safety_runner.command(safety_command).await });
        tokio::time::timeout(Duration::from_secs(1), async {
            while started.load(Ordering::Acquire) < 5 {
                started_notify.notified().await;
            }
        })
        .await
        .expect("safety graph action was blocked by normal permits");
        assert!(
            !safety.is_finished(),
            "safety action bypassed its bounded execution"
        );

        release.add_permits(5);
        for task in ordinary {
            assert!(matches!(
                task.await.expect("ordinary graph task"),
                GraphOutcome::Completed(_)
            ));
        }
        assert!(matches!(
            safety.await.expect("safety graph task"),
            GraphOutcome::Completed(_)
        ));
    }

    #[tokio::test]
    async fn repeated_start_does_not_implicitly_confirm_a_waiting_run() {
        let (runner, store) = runner();
        let command = || GraphCommand::Start {
            run_id: "run-repeat".to_string(),
            thread_id: "thread-1".to_string(),
            goal: "confirm".to_string(),
            action: Action::new(
                "action-repeat",
                ActionKind::Custom("confirm".to_string()),
                "confirm",
                serde_json::json!({}),
            ),
        };

        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        assert_eq!(
            store.load("run-repeat").await.unwrap().unwrap().status,
            RunStatus::Waiting
        );
    }

    #[tokio::test]
    async fn repeated_committed_start_recovers_without_reexecution() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(CountingTool(Arc::clone(&calls))).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let store = Arc::new(MemoryCheckpointStore::default());
        let runner = GraphRunner::new(kernel, store);
        let command = || GraphCommand::Start {
            run_id: "run-committed".to_string(),
            thread_id: "thread-1".to_string(),
            goal: "count once".to_string(),
            action: Action::new(
                "action-count",
                ActionKind::Custom("counting".to_string()),
                "counting",
                serde_json::json!({"value": 1}),
            ),
        };

        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Completed(_)
        ));
        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Recovered(ref output) if output == &claw_api::ToolOutput::text("1")
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let collision = GraphCommand::Start {
            run_id: "run-committed".to_string(),
            thread_id: "thread-1".to_string(),
            goal: "count once".to_string(),
            action: Action::new(
                "action-count",
                ActionKind::Custom("counting".to_string()),
                "counting",
                serde_json::json!({"value": 2}),
            ),
        };
        assert!(matches!(
            runner.command(collision).await,
            GraphOutcome::Failed(ref error) if error.contains("idempotency key collision")
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn concurrent_start_for_one_run_serializes_before_side_effect() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(CountingTool(Arc::clone(&calls))).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let runner = GraphRunner::new(kernel, Arc::new(MemoryCheckpointStore::default()));
        let command = || GraphCommand::Start {
            run_id: "run-concurrent".to_string(),
            thread_id: "thread-concurrent".to_string(),
            goal: "count once under contention".to_string(),
            action: Action::new(
                "action-concurrent",
                ActionKind::Custom("counting".to_string()),
                "counting",
                serde_json::json!({}),
            ),
        };

        let (first, second) = tokio::join!(runner.command(command()), runner.command(command()));
        assert!(matches!(
            first,
            GraphOutcome::Completed(_) | GraphOutcome::Recovered(_) | GraphOutcome::Interrupted(_)
        ));
        assert!(matches!(
            second,
            GraphOutcome::Completed(_) | GraphOutcome::Recovered(_) | GraphOutcome::Interrupted(_)
        ));
        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Recovered(_)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn uncertain_non_idempotent_action_never_reexecutes_without_explicit_cancellation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(CountingTool(Arc::clone(&calls))).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let store = Arc::new(MemoryCheckpointStore::default());
        let runner = GraphRunner::new(kernel, store.clone());
        let now = Utc::now();
        let action = Action::new(
            "action-uncertain",
            ActionKind::Custom("counting".to_string()),
            "counting",
            serde_json::json!({}),
        );
        let checkpoint = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id: "run-uncertain".to_string(),
            thread_id: "thread-1".to_string(),
            status: RunStatus::Running,
            current_node: NodeId::ExecuteTool,
            sequence: 1,
            state: GraphState {
                skill_plan: None,
                goal: "count once".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: true,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: None,
            collected: false,
        };
        store
            .save(
                &checkpoint,
                &GraphStep {
                    run_id: checkpoint.run_id.clone(),
                    sequence: 1,
                    node: NodeId::ExecuteTool,
                    status: RunStatus::Running,
                    action_id: action.id.clone(),
                    idempotency_key: "run-uncertain:action-uncertain".to_string(),
                    committed: false,
                    created_at: now,
                },
                None,
            )
            .await
            .unwrap();
        store
            .save_action(&ToolActionRecord {
                result_metadata: None,
                run_id: checkpoint.run_id.clone(),
                action_id: action.id.clone(),
                tool_name: action.name.clone(),
                idempotency_key: "run-uncertain:action-uncertain".to_string(),
                semantics: ToolSemantics::default(),
                phase: ToolActionPhase::Prepared,
                output: None,
                error: None,
                updated_at: now,
                recovery: None,
            })
            .await
            .unwrap();

        for approved in [true, false, true] {
            assert!(matches!(
                runner
                    .command(GraphCommand::Resume {
                        run_id: checkpoint.run_id.clone(),
                        approved,
                    })
                    .await,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ));
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(
                store
                    .load_action(&checkpoint.run_id, &action.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .phase,
                ToolActionPhase::Uncertain
            );
        }
    }

    #[tokio::test]
    async fn legacy_failed_uncertain_action_is_recoverable_only_by_explicit_cancellation() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(CountingTool(Arc::clone(&calls))).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let store = Arc::new(MemoryCheckpointStore::default());
        let runner = GraphRunner::new(kernel, store.clone());
        let now = Utc::now();
        let action = Action::new(
            "action-legacy-uncertain",
            ActionKind::Custom("counting".to_string()),
            "counting",
            serde_json::json!({}),
        );
        let checkpoint = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id: "run-legacy-uncertain".to_string(),
            thread_id: "thread-legacy".to_string(),
            status: RunStatus::Failed,
            current_node: NodeId::Complete,
            sequence: 2,
            state: GraphState {
                skill_plan: None,
                goal: "recover an older uncertain checkpoint".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: true,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: None,
            collected: false,
        };
        store
            .save(
                &checkpoint,
                &GraphStep {
                    run_id: checkpoint.run_id.clone(),
                    sequence: checkpoint.sequence,
                    node: checkpoint.current_node,
                    status: checkpoint.status,
                    action_id: action.id.clone(),
                    idempotency_key: "run-legacy-uncertain:action-legacy-uncertain".to_string(),
                    committed: false,
                    created_at: now,
                },
                None,
            )
            .await
            .unwrap();
        store
            .save_action(&ToolActionRecord {
                result_metadata: None,
                run_id: checkpoint.run_id.clone(),
                action_id: action.id.clone(),
                tool_name: action.name.clone(),
                idempotency_key: "run-legacy-uncertain:action-legacy-uncertain".to_string(),
                semantics: ToolSemantics::default(),
                phase: ToolActionPhase::Uncertain,
                output: None,
                error: Some("older runtime marked the graph failed".into()),
                updated_at: now,
                recovery: None,
            })
            .await
            .unwrap();

        assert!(matches!(
            runner
                .command(GraphCommand::Start {
                    run_id: checkpoint.run_id.clone(),
                    thread_id: checkpoint.thread_id.clone(),
                    goal: checkpoint.state.goal.clone(),
                    action: action.clone(),
                })
                .await,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        assert!(matches!(
            runner
                .command(GraphCommand::Cancel {
                    run_id: checkpoint.run_id.clone(),
                    reason: "external state reconciled".to_string(),
                })
                .await,
            GraphOutcome::Cancelled
        ));
        assert_eq!(
            store
                .load(&checkpoint.run_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            RunStatus::Cancelled
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn failed_idempotent_external_dispatch_is_uncertain_and_never_implicitly_retried() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry
            .register(FailingSideEffectTool(Arc::clone(&calls)))
            .unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let store = Arc::new(MemoryCheckpointStore::default());
        let runner = GraphRunner::new(kernel, store.clone());
        let command = || GraphCommand::Start {
            run_id: "run-failed-side-effect".to_string(),
            thread_id: "thread-failed-side-effect".to_string(),
            goal: "change external state once".to_string(),
            action: Action::new(
                "action-failed-side-effect",
                ActionKind::Custom("failing_side_effect".to_string()),
                "failing_side_effect",
                serde_json::json!({}),
            ),
        };

        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store
                .load_action("run-failed-side-effect", "action-failed-side-effect")
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Uncertain
        );

        for outcome in [
            runner.command(command()).await,
            runner
                .command(GraphCommand::Resume {
                    run_id: "run-failed-side-effect".to_string(),
                    approved: true,
                })
                .await,
        ] {
            assert!(matches!(
                outcome,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }

        assert!(matches!(
            runner
                .command(GraphCommand::Cancel {
                    run_id: "run-failed-side-effect".to_string(),
                    reason: "external state reconciled".to_string(),
                })
                .await,
            GraphOutcome::Cancelled
        ));
        assert!(matches!(
            runner.command(command()).await,
            GraphOutcome::Cancelled
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn effectful_terminal_checkpoint_failure_requires_recovery_without_reexecution() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(CountingTool(Arc::clone(&calls))).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let store = Arc::new(FailingTerminalStore::default());
        let runner = GraphRunner::new(kernel, store.clone());

        let outcome = runner
            .command(GraphCommand::Start {
                run_id: "run-terminal-save-failure".to_string(),
                thread_id: "thread-terminal-save-failure".to_string(),
                goal: "surface terminal persistence failure".to_string(),
                action: Action::new(
                    "action-terminal-save-failure",
                    ActionKind::Custom("counting".to_string()),
                    "counting",
                    serde_json::json!({}),
                ),
            })
            .await;

        assert!(matches!(
            outcome,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                ref action_id,
                ref tool_name,
            }) if action_id == "action-terminal-save-failure" && tool_name == "counting"
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store
                .load_action("run-terminal-save-failure", "action-terminal-save-failure")
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Committed
        );
        assert_eq!(
            store
                .load("run-terminal-save-failure")
                .await
                .unwrap()
                .unwrap()
                .status,
            RunStatus::Running
        );

        let replay = runner
            .command(GraphCommand::Start {
                run_id: "run-terminal-save-failure".to_string(),
                thread_id: "thread-terminal-save-failure".to_string(),
                goal: "surface terminal persistence failure".to_string(),
                action: Action::new(
                    "action-terminal-save-failure",
                    ActionKind::Custom("counting".to_string()),
                    "counting",
                    serde_json::json!({}),
                ),
            })
            .await;
        assert!(matches!(
            replay,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A7: a store that does not override `save_action`/`load_action` cannot prove
    /// a committed non-idempotent action was not executed, so resume must stop
    /// at `Uncertain` instead of re-dispatching it.
    #[tokio::test]
    async fn store_without_action_records_cannot_replay_a_committed_effectful_action() {
        /// Delegates checkpoint persistence but never records action phases.
        struct ActionlessStore(MemoryCheckpointStore);

        #[async_trait]
        impl CheckpointStore for ActionlessStore {
            async fn save(
                &self,
                checkpoint: &GraphCheckpoint,
                step: &GraphStep,
                guard: Option<Arc<GraphWriteGuard>>,
            ) -> claw_api::Result<()> {
                self.0.save(checkpoint, step, guard).await
            }

            async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
                self.0.load(run_id).await
            }

            async fn cancel(
                &self,
                run_id: &str,
                reason: &str,
                guard: Option<Arc<GraphWriteGuard>>,
            ) -> claw_api::Result<Option<GraphCheckpoint>> {
                self.0.cancel(run_id, reason, guard).await
            }
        }

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(CountingTool(Arc::clone(&calls))).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(registry, PolicyGate::default()));
        let inner = Arc::new(MemoryCheckpointStore::default());
        let store: Arc<dyn CheckpointStore> =
            Arc::new(ActionlessStore(MemoryCheckpointStore::default()));
        let runner = GraphRunner::new(Arc::clone(&kernel), Arc::clone(&store));
        let now = Utc::now();
        let action = Action::new(
            "action-committed",
            ActionKind::Custom("counting".to_string()),
            "counting",
            serde_json::json!({}),
        );
        let mut checkpoint = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id: "run-actionless".to_string(),
            thread_id: "thread-actionless".to_string(),
            status: RunStatus::Failed,
            current_node: NodeId::ExecuteTool,
            sequence: 1,
            state: GraphState {
                skill_plan: None,
                goal: "count once".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: true,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: None,
            collected: false,
        };
        checkpoint.status = RunStatus::Running;
        store
            .save(
                &checkpoint,
                &GraphStep {
                    run_id: checkpoint.run_id.clone(),
                    sequence: 1,
                    node: NodeId::ExecuteTool,
                    status: RunStatus::Running,
                    action_id: action.id.clone(),
                    idempotency_key: "run-actionless:action-committed".to_string(),
                    committed: true,
                    created_at: now,
                },
                None,
            )
            .await
            .unwrap();
        // The real record exists, but this store never exposes it.
        inner
            .save_action(&ToolActionRecord {
                result_metadata: None,
                run_id: checkpoint.run_id.clone(),
                action_id: action.id.clone(),
                tool_name: action.name.clone(),
                idempotency_key: "run-actionless:action-committed".to_string(),
                semantics: ToolSemantics {
                    read_only: false,
                    idempotent: false,
                    external_side_effect: true,
                    ..ToolSemantics::default()
                },
                phase: ToolActionPhase::Committed,
                output: Some(claw_api::ToolOutput::text("done")),
                error: None,
                updated_at: now,
                recovery: None,
            })
            .await
            .unwrap();

        let outcome = runner
            .command(GraphCommand::Resume {
                run_id: "run-actionless".to_string(),
                approved: true,
            })
            .await;
        assert!(
            matches!(
                outcome,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ),
            "a store without action records must not replay a committed effectful action: {outcome:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the non-idempotent action must never be dispatched twice"
        );
    }

    /// A6 regression: cancelling a run that was **not** awaiting a confirmation
    /// must not be audited as a rejected confirmation.
    #[tokio::test]
    async fn cancelling_a_running_run_is_not_audited_as_a_rejected_confirmation() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let audit_path = tmp.path().to_path_buf();
        let logger = Arc::new(claw_tools::AuditLogger::new(audit_path.clone()).unwrap());
        let mut registry = ToolRegistry::new();
        registry.register(ConfirmTool).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(
            registry.with_audit_logger(logger),
            PolicyGate::default(),
        ));
        let store = Arc::new(MemoryCheckpointStore::default());
        let runner = GraphRunner::new(Arc::clone(&kernel), store.clone());
        let now = Utc::now();
        let action = Action::new(
            "action-running",
            ActionKind::Custom("confirm".to_string()),
            "confirm",
            serde_json::json!({}),
        );
        // A durable `Running` checkpoint is exactly the state a process crash
        // or a host abort leaves behind; the operator cancel below is an
        // in-flight cancellation, not a rejected confirmation.
        let checkpoint = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id: "run-running".to_string(),
            thread_id: "thread-running".to_string(),
            status: RunStatus::Running,
            current_node: NodeId::ExecuteTool,
            sequence: 1,
            state: GraphState {
                skill_plan: None,
                goal: "confirm".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: None,
            collected: false,
        };
        store
            .save(
                &checkpoint,
                &GraphStep {
                    run_id: checkpoint.run_id.clone(),
                    sequence: 1,
                    node: NodeId::ExecuteTool,
                    status: RunStatus::Running,
                    action_id: action.id.clone(),
                    idempotency_key: "run-running:action-running".to_string(),
                    committed: false,
                    created_at: now,
                },
                None,
            )
            .await
            .unwrap();

        assert!(matches!(
            runner
                .command(GraphCommand::Cancel {
                    run_id: "run-running".to_string(),
                    reason: "operator abort".to_string(),
                })
                .await,
            GraphOutcome::Cancelled
        ));

        let log = std::fs::read_to_string(&audit_path).unwrap_or_default();
        assert!(
            !log.contains("confirmation_rejected"),
            "cancelling a running run must not be audited as a rejected confirmation: {log}"
        );
        assert!(
            log.contains("run_cancelled"),
            "the operator cancellation must still be audited: {log}"
        );
    }

    /// Cancelling a run that really was awaiting confirmation keeps the
    /// `confirmation_rejected` audit event.
    #[tokio::test]
    async fn cancelling_a_waiting_run_is_still_audited_as_a_rejected_confirmation() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let audit_path = tmp.path().to_path_buf();
        let logger = Arc::new(claw_tools::AuditLogger::new(audit_path.clone()).unwrap());
        let mut registry = ToolRegistry::new();
        registry.register(ConfirmTool).unwrap();
        let kernel = Arc::new(ExecutionKernel::new(
            registry.with_audit_logger(logger),
            PolicyGate::default(),
        ));
        let runner = GraphRunner::new(
            Arc::clone(&kernel),
            Arc::new(MemoryCheckpointStore::default()),
        );

        let _ = runner
            .command(GraphCommand::Start {
                run_id: "run-waiting".to_string(),
                thread_id: "thread-waiting".to_string(),
                goal: "confirm".to_string(),
                action: Action::new(
                    "action-waiting",
                    ActionKind::Custom("confirm".to_string()),
                    "confirm",
                    serde_json::json!({}),
                ),
            })
            .await;
        assert!(
            matches!(
                runner
                    .command(GraphCommand::Cancel {
                        run_id: "run-waiting".to_string(),
                        reason: "operator rejected".to_string(),
                    })
                    .await,
                GraphOutcome::Cancelled
            ),
            "cancelling a confirmation must still cancel the run"
        );

        let log = std::fs::read_to_string(&audit_path).unwrap_or_default();
        assert!(
            log.contains("confirmation_rejected"),
            "a rejected confirmation must keep its audit event: {log}"
        );
        assert!(
            !log.contains("run_cancelled"),
            "a rejected confirmation must not be relabelled: {log}"
        );
    }

    #[tokio::test]
    async fn cancellation_is_terminal_and_persisted() {
        for owner in [
            None,
            Some(GraphOwner {
                namespace: "runtime".into(),
                thread_id: "thread-2".into(),
                request_id: "request-2".into(),
                trace_id: "trace-2".into(),
            }),
        ] {
            let (runner, store) = runner();
            let budget =
                TaskBudget::new(ResourceLimits::default(), std::time::Instant::now()).unwrap();
            assert!(matches!(
                runner
                    .command_with_owner_and_budget(
                        GraphCommand::Start {
                            run_id: "run-2".into(),
                            thread_id: "thread-2".into(),
                            goal: "confirm".into(),
                            action: Action::new(
                                "action-2",
                                ActionKind::Custom("confirm".into()),
                                "confirm",
                                serde_json::json!({}),
                            ),
                        },
                        owner.clone(),
                        budget.clone(),
                    )
                    .await,
                GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
            ));
            let cancel = GraphCommand::Cancel {
                run_id: "run-2".into(),
                reason: "user cancelled".into(),
            };
            assert!(matches!(
                runner
                    .command_with_owner_and_budget(cancel.clone(), owner.clone(), budget.clone())
                    .await,
                GraphOutcome::Cancelled
            ));
            let cancelled = store.load("run-2").await.unwrap().unwrap();
            assert_eq!(cancelled.status, RunStatus::Cancelled);
            assert_eq!(cancelled.owner, owner);
            for command in [
                cancel,
                GraphCommand::Resume {
                    run_id: "run-2".into(),
                    approved: true,
                },
            ] {
                assert!(matches!(
                    runner
                        .command_with_owner_and_budget(command, owner.clone(), budget.clone())
                        .await,
                    GraphOutcome::Cancelled
                ));
                assert_eq!(
                    store.load("run-2").await.unwrap().unwrap().sequence,
                    cancelled.sequence
                );
                assert_eq!(budget.snapshot().usage.tool_calls, 0);
                assert!(
                    store
                        .load_action("run-2", "action-2")
                        .await
                        .unwrap()
                        .is_none()
                );
            }
        }
    }
    #[tokio::test]
    async fn owned_graph_control_requires_the_complete_original_owner() {
        for command_kind in ["resume", "cancel", "start"] {
            for mismatch in [
                "namespace",
                "thread_id",
                "request_id",
                "trace_id",
                "missing",
            ] {
                let (runner, store) = runner();
                let budget =
                    TaskBudget::new(ResourceLimits::default(), std::time::Instant::now()).unwrap();
                let owner = GraphOwner {
                    namespace: "runtime".into(),
                    thread_id: "original-thread".into(),
                    request_id: "original-request".into(),
                    trace_id: "original-trace".into(),
                };
                let run_id = "owned-confirmation";
                let start = GraphCommand::Start {
                    run_id: run_id.into(),
                    thread_id: owner.thread_id.clone(),
                    goal: "original goal".into(),
                    action: Action::new(
                        "original-action",
                        ActionKind::Custom("confirm".into()),
                        "confirm",
                        serde_json::json!({}),
                    ),
                };
                assert!(matches!(
                    runner
                        .command_with_owner_and_budget(
                            start.clone(),
                            Some(owner.clone()),
                            budget.clone()
                        )
                        .await,
                    GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
                ));
                let before = store.load(run_id).await.unwrap().unwrap();
                let mut supplied = owner.clone();
                match mismatch {
                    "namespace" => supplied.namespace = "other".into(),
                    "thread_id" => supplied.thread_id = "other".into(),
                    "request_id" => supplied.request_id = "other".into(),
                    "trace_id" => supplied.trace_id = "other".into(),
                    "missing" => {}
                    _ => unreachable!(),
                }
                let supplied = (mismatch != "missing").then_some(supplied);
                let command = match command_kind {
                    "resume" => GraphCommand::Resume {
                        run_id: run_id.into(),
                        approved: true,
                    },
                    "cancel" => GraphCommand::Cancel {
                        run_id: run_id.into(),
                        reason: "forged".into(),
                    },
                    "start" => start,
                    _ => unreachable!(),
                };
                let result = runner
                    .command_with_owner_and_budget(command, supplied, budget.clone())
                    .await;
                let after = store.load(run_id).await.unwrap().unwrap();
                assert!(
                    matches!(result, GraphOutcome::Failed(_)),
                    "{command_kind}/{mismatch}: {result:?}"
                );
                assert_eq!(after.sequence, before.sequence, "{command_kind}/{mismatch}");
                assert_eq!(after.owner, Some(owner.clone()));
                assert_eq!(after.status, RunStatus::Waiting);
                assert!(!budget.is_cancelled());
                assert!(
                    store
                        .load_action(run_id, "original-action")
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    matches!(
                        runner
                            .command_with_owner_and_budget(
                                GraphCommand::Resume {
                                    run_id: run_id.into(),
                                    approved: true
                                },
                                Some(owner.clone()),
                                budget.clone()
                            )
                            .await,
                        GraphOutcome::Completed(_)
                    ),
                    "the original owner lost its ability to confirm"
                );
                let completed = store.load(run_id).await.unwrap().unwrap();
                assert!(matches!(
                    runner
                        .command_with_owner_and_budget(
                            GraphCommand::Resume {
                                run_id: run_id.into(),
                                approved: true
                            },
                            Some(owner),
                            budget
                        )
                        .await,
                    GraphOutcome::Failed(_)
                ));
                assert_eq!(
                    store.load(run_id).await.unwrap().unwrap().sequence,
                    completed.sequence
                );
            }
        }
    }

    #[tokio::test]
    async fn graph_resume_rejects_changed_original_resource_limits() {
        for dimension in [
            "provider", "tools", "output", "item", "retained", "recovery",
        ] {
            let (runner, store) = runner();
            let budget = TaskBudget::new(
                ResourceLimits {
                    run: claw_api::RunBudget {
                        max_provider_calls: 1,
                        max_tool_calls: 4,
                        max_tool_output_bytes: 128 * 1024,
                        ..ResourceLimits::default().run
                    },
                    max_item_bytes: 128 * 1024,
                    max_retained_bytes: 1024 * 1024,
                    ..ResourceLimits::default()
                },
                std::time::Instant::now(),
            )
            .unwrap();
            let run_id = "frozen-budget-confirmation";
            assert!(matches!(
                runner
                    .command_with_budget(
                        GraphCommand::Start {
                            run_id: run_id.into(),
                            thread_id: "original-thread".into(),
                            goal: "original".into(),
                            action: Action::new(
                                "original-action",
                                ActionKind::Custom("confirm".into()),
                                "confirm",
                                serde_json::json!({})
                            ),
                        },
                        budget.clone()
                    )
                    .await,
                GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
            ));
            let before = store.load(run_id).await.unwrap().unwrap();
            let mut forged = before.state.budget.clone().unwrap();
            match dimension {
                "provider" => forged.limits.run.max_provider_calls += 1,
                "tools" => forged.limits.run.max_tool_calls += 1,
                "output" => forged.limits.run.max_tool_output_bytes += 1,
                "item" => forged.limits.max_item_bytes += 1,
                "retained" => forged.limits.max_retained_bytes += 1,
                "recovery" => forged.limits.recovery_reserved_tools -= 1,
                _ => unreachable!(),
            }
            let forged =
                TaskBudget::from_checkpoint(forged, std::time::Instant::now(), Utc::now()).unwrap();
            let result = runner
                .command_with_budget(
                    GraphCommand::Resume {
                        run_id: run_id.into(),
                        approved: true,
                    },
                    forged,
                )
                .await;
            assert!(
                matches!(result, GraphOutcome::Failed(_)),
                "{dimension}: {result:?}"
            );
            let after = store.load(run_id).await.unwrap().unwrap();
            assert_eq!(after.sequence, before.sequence);
            assert!(!after.state.confirmation_granted);
            assert!(
                store
                    .load_action(run_id, "original-action")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(matches!(
                runner
                    .command_with_budget(
                        GraphCommand::Resume {
                            run_id: run_id.into(),
                            approved: true
                        },
                        budget
                    )
                    .await,
                GraphOutcome::Completed(_)
            ));
        }
    }
}
