//! Durable, bounded execution graph for agent tool actions.
//!
//! The graph deliberately uses a fixed enum rather than dynamically loaded
//! nodes. That keeps the hot path allocation-light and makes every persisted
//! state transition auditable on embedded targets.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use claw_api::{
    Action, ExecutionRequest, ExecutionResult, ExecutionState, PolicyDecision, ToolSemantics,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Weak};
use tokio::sync::{Mutex, broadcast};

use crate::ExecutionKernel;

pub const GRAPH_VERSION: u32 = 1;

pub type RunId = String;
pub type ThreadId = String;
type RunLock = Mutex<()>;
type RunLocks = Arc<Mutex<HashMap<RunId, Weak<RunLock>>>>;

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
    Confirmation {
        tool_name: String,
        reason: String,
    },
    ExternalInput {
        prompt: String,
    },
    UncertainSideEffect {
        action_id: String,
        tool_name: String,
    },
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
}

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolActionRecord {
    pub run_id: RunId,
    pub action_id: String,
    pub tool_name: String,
    pub idempotency_key: String,
    pub semantics: ToolSemantics,
    pub phase: ToolActionPhase,
    pub output: Option<String>,
    pub error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum GraphOutcome {
    Completed(ExecutionResult),
    Recovered(String),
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

fn same_action(left: &Action, right: &Action) -> bool {
    left.id == right.id
        && left.kind == right.kind
        && left.name == right.name
        && left.arguments == right.arguments
}

fn request_for_checkpoint(checkpoint: &GraphCheckpoint) -> ExecutionRequest {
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

    async fn save(&self, checkpoint: &GraphCheckpoint, step: &GraphStep) -> claw_api::Result<()>;
    async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>>;
    async fn cancel(&self, run_id: &str, reason: &str)
    -> claw_api::Result<Option<GraphCheckpoint>>;

    async fn save_action(&self, _action: &ToolActionRecord) -> claw_api::Result<()> {
        Ok(())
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
    async fn save(&self, checkpoint: &GraphCheckpoint, _step: &GraphStep) -> claw_api::Result<()> {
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
}

impl GraphRunner {
    #[must_use]
    pub fn new(kernel: Arc<ExecutionKernel>, store: Arc<dyn CheckpointStore>) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            kernel,
            store,
            events,
            run_locks: Arc::new(Mutex::new(HashMap::new())),
        }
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
        let run_id = match &command {
            GraphCommand::Start { run_id, .. }
            | GraphCommand::StartWithSnapshot { run_id, .. }
            | GraphCommand::Resume { run_id, .. }
            | GraphCommand::Cancel { run_id, .. } => run_id.clone(),
        };
        let run_lock = self.run_lock(&run_id).await;
        let _run_guard = run_lock.lock().await;
        self.command_inner(command).await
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

    async fn command_inner(&self, command: GraphCommand) -> GraphOutcome {
        match command {
            GraphCommand::Start {
                run_id,
                thread_id,
                goal,
                action,
            } => self.start(run_id, thread_id, goal, action, None).await,
            GraphCommand::StartWithSnapshot {
                run_id,
                thread_id,
                goal,
                action,
                snapshot_fingerprint,
            } => {
                self.start(run_id, thread_id, goal, action, Some(snapshot_fingerprint))
                    .await
            }
            GraphCommand::Resume { run_id, approved } => match self.store.load(&run_id).await {
                Ok(Some(checkpoint)) => self.resume(checkpoint, approved).await,
                Ok(None) => GraphOutcome::Failed(format!("run '{run_id}' not found")),
                Err(error) => GraphOutcome::Failed(error.to_string()),
            },
            GraphCommand::Cancel { run_id, reason } => {
                let existing = match self.store.load(&run_id).await {
                    Ok(Some(checkpoint)) => checkpoint,
                    Ok(None) => return GraphOutcome::Failed(format!("run '{run_id}' not found")),
                    Err(error) => return GraphOutcome::Failed(error.to_string()),
                };
                match existing.status {
                    RunStatus::Cancelled => return GraphOutcome::Cancelled,
                    RunStatus::Completed => {
                        return GraphOutcome::Failed(format!(
                            "completed run '{run_id}' cannot be cancelled"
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
                                    "failed run '{run_id}' has no uncertain side effect to cancel"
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
                match self.store.cancel(&run_id, &reason).await {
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

    async fn start(
        &self,
        run_id: RunId,
        thread_id: ThreadId,
        goal: String,
        action: Action,
        snapshot_fingerprint: Option<String>,
    ) -> GraphOutcome {
        let existing = match self.store.load(&run_id).await {
            Ok(existing) => existing,
            Err(error) => {
                return GraphOutcome::Failed(format!("durable checkpoint load failed: {error}"));
            }
        };
        if let Some(existing) = existing {
            if existing.thread_id != thread_id
                || existing.state.goal != goal
                || !same_action(&existing.state.action, &action)
                || existing.state.snapshot_fingerprint != snapshot_fingerprint
            {
                return GraphOutcome::Failed(format!(
                    "idempotency key collision for run '{run_id}'"
                ));
            }
            match existing.status {
                RunStatus::Waiting => {
                    return GraphOutcome::Interrupted(existing.interrupt.unwrap_or(
                        Interrupt::ExternalInput {
                            prompt: "confirmation is required".to_string(),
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
                            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                                action_id: record.action_id,
                                tool_name: record.tool_name,
                            })
                        }
                        Ok(Some(record)) => GraphOutcome::Failed(
                            record
                                .error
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
                            self.advance(
                                existing,
                                NodeId::AuthorizeTool,
                                RunStatus::Running,
                                None,
                                false,
                            )
                            .await
                        }
                        NodeId::ExecuteTool => self.resume(existing, false).await,
                        _ => GraphOutcome::Failed(format!(
                            "run '{run_id}' is at an invalid recovery boundary"
                        )),
                    };
                }
            }
        }
        let checkpoint = GraphCheckpoint {
            graph_version: GRAPH_VERSION,
            run_id,
            thread_id,
            status: RunStatus::Running,
            current_node: NodeId::PrepareContext,
            sequence: 0,
            state: GraphState {
                goal,
                action,
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint,
            },
            interrupt: None,
            updated_at: Utc::now(),
        };
        self.advance(
            checkpoint,
            NodeId::AuthorizeTool,
            RunStatus::Running,
            None,
            false,
        )
        .await
    }

    async fn resume(&self, mut checkpoint: GraphCheckpoint, approved: bool) -> GraphOutcome {
        if checkpoint.status.is_terminal() {
            return if checkpoint.status == RunStatus::Cancelled {
                GraphOutcome::Cancelled
            } else {
                GraphOutcome::Failed("cannot resume a terminal run".to_string())
            };
        }
        if checkpoint.current_node == NodeId::AwaitConfirmation && !approved {
            return GraphOutcome::Interrupted(checkpoint.interrupt.unwrap_or(
                Interrupt::ExternalInput {
                    prompt: "confirmation is required".to_string(),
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
                    let potentially_effectful =
                        action.semantics.external_side_effect && !action.semantics.read_only;
                    return match self
                        .persist_terminal(checkpoint, RunStatus::Completed)
                        .await
                    {
                        Ok(()) => GraphOutcome::Recovered(output),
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
                    return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                        action_id: action.action_id,
                        tool_name: action.tool_name,
                    });
                }
                Ok(Some(action))
                    if action.phase == ToolActionPhase::Prepared
                        && !(action.semantics.read_only || action.semantics.idempotent) =>
                {
                    let mut uncertain = action;
                    uncertain.phase = ToolActionPhase::Uncertain;
                    uncertain.updated_at = Utc::now();
                    if let Err(error) = self.store.save_action(&uncertain).await {
                        return GraphOutcome::Failed(format!(
                            "durable action checkpoint failed: {error}"
                        ));
                    }
                    return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                        action_id: uncertain.action_id,
                        tool_name: uncertain.tool_name,
                    });
                }
                Ok(None) => {
                    // No action record means nothing proves whether this action
                    // already ran. A read-only or idempotent action is safe to
                    // dispatch again; anything else would re-enter a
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
                            semantics.read_only || semantics.idempotent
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
        checkpoint.state.confirmation_granted |= approved;
        self.advance(
            checkpoint,
            NodeId::ExecuteTool,
            RunStatus::Running,
            None,
            false,
        )
        .await
    }

    async fn advance(
        &self,
        mut checkpoint: GraphCheckpoint,
        node: NodeId,
        status: RunStatus,
        interrupt: Option<Interrupt>,
        committed: bool,
    ) -> GraphOutcome {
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
            committed,
            created_at: checkpoint.updated_at,
        };
        if let Err(error) = self.store.save(&checkpoint, &step).await {
            return GraphOutcome::Failed(format!("durable checkpoint failed: {error}"));
        }
        self.emit(&checkpoint);

        match node {
            NodeId::AuthorizeTool => {
                let decision = self.kernel.policy_decision(
                    &checkpoint.state.action.name,
                    &checkpoint.state.action.arguments,
                );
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
                            false,
                        ))
                        .await;
                    }
                    PolicyDecision::Deny { reason } => {
                        let request = request_for_checkpoint(&checkpoint);
                        let result = self.kernel.dispatch(request).await;
                        let outcome = GraphOutcome::Failed(result.error.unwrap_or(reason));
                        if let Err(error) =
                            self.persist_terminal(checkpoint, RunStatus::Failed).await
                        {
                            return GraphOutcome::Failed(error);
                        }
                        return outcome;
                    }
                    PolicyDecision::Allow => {}
                }
                Box::pin(self.advance(
                    checkpoint,
                    NodeId::ExecuteTool,
                    RunStatus::Running,
                    None,
                    false,
                ))
                .await
            }
            NodeId::AwaitConfirmation => GraphOutcome::Interrupted(checkpoint.interrupt.unwrap_or(
                Interrupt::ExternalInput {
                    prompt: "confirmation is required".to_string(),
                },
            )),
            NodeId::ExecuteTool => {
                let semantics = self
                    .kernel
                    .get_tool(&checkpoint.state.action.name)
                    .map_or_else(ToolSemantics::default, |tool| {
                        tool.semantics_for(&checkpoint.state.action.arguments)
                    });
                let mut action_record = ToolActionRecord {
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
                };
                // Acquire limits before publishing Prepared. Waiting for a
                // permit is represented only by the Agent's ToolsPending
                // checkpoint, so a crash cannot misclassify a queued action as
                // an uncertain side effect.
                let permit = match self
                    .kernel
                    .acquire_tool_permit_for(
                        &checkpoint.state.action.name,
                        &checkpoint.state.action.arguments,
                    )
                    .await
                {
                    Ok(permit) => permit,
                    Err(error) => {
                        return GraphOutcome::Failed(error.to_string());
                    }
                };
                if let Err(error) = self.store.save_action(&action_record).await {
                    return GraphOutcome::Failed(format!(
                        "durable action checkpoint failed: {error}"
                    ));
                }
                let request = request_for_checkpoint(&checkpoint);
                let result = if checkpoint.state.confirmation_granted {
                    self.kernel
                        .dispatch_with_permit(request, true, permit)
                        .await
                } else {
                    self.kernel
                        .dispatch_with_permit(request, false, permit)
                        .await
                };
                let status = if result.state == ExecutionState::Succeeded {
                    RunStatus::Completed
                } else {
                    RunStatus::Failed
                };
                let outcome = if status == RunStatus::Completed {
                    GraphOutcome::Completed(result.clone())
                } else {
                    GraphOutcome::Failed(
                        result
                            .error
                            .clone()
                            .unwrap_or_else(|| result.output_summary.clone()),
                    )
                };
                action_record.updated_at = Utc::now();
                action_record.output = Some(result.output.clone());
                action_record.error = result.error.clone();
                // Idempotency permits a deliberate retry after reconciliation;
                // it does not prove that a failed dispatch produced no effect.
                // Any non-read-only external action must therefore remain
                // uncertain when the tool cannot report a committed result.
                let potentially_effectful = action_record.semantics.external_side_effect
                    && !action_record.semantics.read_only;
                action_record.phase = if status == RunStatus::Completed {
                    ToolActionPhase::Committed
                } else if !potentially_effectful {
                    ToolActionPhase::FailedBeforeEffect
                } else {
                    ToolActionPhase::Uncertain
                };
                if let Err(error) = self.store.save_action(&action_record).await {
                    if potentially_effectful {
                        return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                            action_id: action_record.action_id,
                            tool_name: action_record.tool_name,
                        });
                    }
                    return GraphOutcome::Failed(format!("durable action commit failed: {error}"));
                }
                if action_record.phase == ToolActionPhase::Uncertain {
                    return GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
                        action_id: action_record.action_id,
                        tool_name: action_record.tool_name,
                    });
                }
                if let Err(error) = self.persist_terminal(checkpoint, status).await {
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

    async fn persist_terminal(
        &self,
        mut checkpoint: GraphCheckpoint,
        status: RunStatus,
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
            .save(&checkpoint, &step)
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
        ) -> claw_api::Result<()> {
            if checkpoint.current_node == NodeId::Complete {
                return Err(claw_api::ClawError::Database(
                    "injected terminal checkpoint failure".to_string(),
                ));
            }
            self.inner.save(checkpoint, step).await
        }

        async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
            self.inner.load(run_id).await
        }

        async fn cancel(
            &self,
            run_id: &str,
            reason: &str,
        ) -> claw_api::Result<Option<GraphCheckpoint>> {
            self.inner.cancel(run_id, reason).await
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

    #[async_trait]
    impl Tool for ContextRecordingTool {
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
                ToolSemantics::default()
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
            GraphOutcome::Recovered(ref output) if output == "1"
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
            GraphOutcome::Completed(_) | GraphOutcome::Recovered(_)
        ));
        assert!(matches!(
            second,
            GraphOutcome::Completed(_) | GraphOutcome::Recovered(_)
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
                goal: "count once".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: true,
                snapshot_fingerprint: None,
            },
            interrupt: None,
            updated_at: now,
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
            )
            .await
            .unwrap();
        store
            .save_action(&ToolActionRecord {
                run_id: checkpoint.run_id.clone(),
                action_id: action.id.clone(),
                tool_name: action.name.clone(),
                idempotency_key: "run-uncertain:action-uncertain".to_string(),
                semantics: ToolSemantics::default(),
                phase: ToolActionPhase::Prepared,
                output: None,
                error: None,
                updated_at: now,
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
                goal: "recover an older uncertain checkpoint".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: true,
                snapshot_fingerprint: None,
            },
            interrupt: None,
            updated_at: now,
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
            )
            .await
            .unwrap();
        store
            .save_action(&ToolActionRecord {
                run_id: checkpoint.run_id.clone(),
                action_id: action.id.clone(),
                tool_name: action.name.clone(),
                idempotency_key: "run-legacy-uncertain:action-legacy-uncertain".to_string(),
                semantics: ToolSemantics::default(),
                phase: ToolActionPhase::Uncertain,
                output: None,
                error: Some("older runtime marked the graph failed".to_string()),
                updated_at: now,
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
            ) -> claw_api::Result<()> {
                self.0.save(checkpoint, step).await
            }

            async fn load(&self, run_id: &str) -> claw_api::Result<Option<GraphCheckpoint>> {
                self.0.load(run_id).await
            }

            async fn cancel(
                &self,
                run_id: &str,
                reason: &str,
            ) -> claw_api::Result<Option<GraphCheckpoint>> {
                self.0.cancel(run_id, reason).await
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
                goal: "count once".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: true,
                snapshot_fingerprint: None,
            },
            interrupt: None,
            updated_at: now,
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
            )
            .await
            .unwrap();
        // The real record exists, but this store never exposes it.
        inner
            .save_action(&ToolActionRecord {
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
                output: Some("done".to_string()),
                error: None,
                updated_at: now,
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
                goal: "confirm".to_string(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: None,
            },
            interrupt: None,
            updated_at: now,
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
        let (runner, store) = runner();
        let _ = runner
            .command(GraphCommand::Start {
                run_id: "run-2".to_string(),
                thread_id: "thread-2".to_string(),
                goal: "confirm".to_string(),
                action: Action::new(
                    "action-2",
                    ActionKind::Custom("confirm".to_string()),
                    "confirm",
                    serde_json::json!({}),
                ),
            })
            .await;
        assert!(matches!(
            runner
                .command(GraphCommand::Cancel {
                    run_id: "run-2".to_string(),
                    reason: "user cancelled".to_string()
                })
                .await,
            GraphOutcome::Cancelled
        ));
        assert_eq!(
            store.load("run-2").await.unwrap().unwrap().status,
            RunStatus::Cancelled
        );
    }
}
