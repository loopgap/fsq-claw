//! Crash-safe checkpoint system for agent loop state persistence.
//!
//! # Design Goals
//!
//! - **Crash safety**: Uses SQLite WAL mode — a crash mid-write won't corrupt
//!   the checkpoint. The last successfully committed checkpoint is always recoverable.
//! - **Bounded state**: Only the latest agent-loop checkpoint per trace is kept
//!   (overwrite semantics); graph action records provide per-run idempotency and
//!   explicit recovery for uncertain effects.
//! - **No durable I/O when unused**: The checkpoint manager is optional on
//!   `Agent`; an unbound agent uses only its explicit in-memory graph store.
//! - **Minimal overhead**: Each boundary is one SQLite upsert using JSON.
//!
//! # Recovery Flow
//!
//! ```text
//! Agent::process() called
//!   → checkpoint_manager.has_checkpoint(trace_id)?
//!   → YES: load checkpoint, restore context + iteration counter
//!   → NO:  start fresh
//!   → Each iteration: checkpoint_manager.save(trace_id, state)
//!   → On completion: save Completed tombstone
//!   → After host delivery/persistence: explicitly acknowledge and clear it
//! ```

use async_trait::async_trait;
use claw_api::storage_budget::WalWriteScope;
use claw_api::{ClawError, ContentPart, Message, ToolCall};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Connection, SqlitePool};
use std::fs::File;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{Mutex, watch};
use tracing::{debug, info, warn};

use crate::file_lock::{FileLock, LockKind};
use crate::graph::{GraphWriteObservation, GraphWriteStage, PROTECTIVE_STOP_THREAD_ID};
use crate::{
    CheckpointStore, GraphCheckpoint, GraphOwner, GraphStep, GraphWriteGuard, NodeId, RunStatus,
    ToolActionPhase, ToolActionRecord,
};

type StoredGraphRow = (Option<String>, Option<String>, Vec<u8>);
type SerializedGraphStep = (GraphStep, Vec<u8>);

fn graph_action_is_settled(status: RunStatus, action: &ToolActionRecord) -> bool {
    match status {
        RunStatus::Completed => action.phase == ToolActionPhase::Committed,
        RunStatus::Failed => action.phase == ToolActionPhase::FailedBeforeEffect,
        _ => false,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CollectionBudget {
    pub graphs: usize,
    pub steps: usize,
    pub actions: usize,
    pub bytes: usize,
}

/// Keep the existing maintenance and per-run locks alive for a detached writer.
pub(crate) struct GraphCollectionGuards {
    _operation: Arc<File>,
    _maintenance: Arc<crate::file_lock::MaintenanceGuard>,
    _runs: Vec<tokio::sync::OwnedMutexGuard<()>>,
}

impl GraphCollectionGuards {
    pub(crate) fn new(
        operation: Arc<File>,
        maintenance: Arc<crate::file_lock::MaintenanceGuard>,
        runs: Vec<tokio::sync::OwnedMutexGuard<()>>,
    ) -> Self {
        Self {
            _operation: operation,
            _maintenance: maintenance,
            _runs: runs,
        }
    }
}

enum GraphTransactionOutcome<T> {
    Committed(T),
    RolledBack(Result<T, ClawError>),
    Uncertain(ClawError),
}

impl<T> GraphTransactionOutcome<T> {
    fn into_result(self) -> Result<T, ClawError> {
        match self {
            Self::Committed(value) => Ok(value),
            Self::RolledBack(result) => result,
            Self::Uncertain(error) => Err(error),
        }
    }
}

async fn finish_collection_transaction(
    transaction: sqlx::Transaction<'_, sqlx::Sqlite>,
    result: Result<(bool, bool), ClawError>,
) -> GraphTransactionOutcome<bool> {
    match result {
        Ok((value, true)) => match transaction.commit().await {
            Ok(()) => GraphTransactionOutcome::Committed(value),
            Err(error) => {
                GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()))
            }
        },
        Ok((value, false)) => match transaction.rollback().await {
            Ok(()) => GraphTransactionOutcome::RolledBack(Ok(value)),
            Err(error) => {
                GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()))
            }
        },
        Err(error) => match transaction.rollback().await {
            Ok(()) => GraphTransactionOutcome::RolledBack(Err(error)),
            Err(rollback) => GraphTransactionOutcome::Uncertain(ClawError::Execution(format!(
                "{error}; graph collection rollback failed: {rollback}"
            ))),
        },
    }
}

async fn finish_graph_transaction<T>(
    transaction: sqlx::Transaction<'_, sqlx::Sqlite>,
    result: Result<T, ClawError>,
) -> GraphTransactionOutcome<T> {
    match result {
        Ok(value) => match transaction.commit().await {
            Ok(()) => GraphTransactionOutcome::Committed(value),
            Err(error) => {
                GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()))
            }
        },
        Err(error) => match transaction.rollback().await {
            Ok(()) => GraphTransactionOutcome::RolledBack(Err(error)),
            Err(rollback) => GraphTransactionOutcome::Uncertain(ClawError::Execution(format!(
                "{error}; graph rollback failed: {rollback}"
            ))),
        },
    }
}

async fn settle_graph_transaction<T>(
    connection: claw_memory::sqlite::ManagedWalConnection,
    outcome: GraphTransactionOutcome<T>,
) -> Result<T, ClawError> {
    use claw_memory::sqlite::ManagedWalOutcome;
    match outcome {
        GraphTransactionOutcome::Committed(value) => {
            connection.finish(ManagedWalOutcome::Committed).await?;
            Ok(value)
        }
        GraphTransactionOutcome::RolledBack(result) => {
            connection.finish(ManagedWalOutcome::RolledBack).await?;
            result
        }
        GraphTransactionOutcome::Uncertain(error) => Err(connection.discard(error).await),
    }
}

/// A bounded page of actions that may still own an execution resource.
pub(crate) struct PendingActionPage {
    pub records: Vec<(GraphCheckpoint, ToolActionRecord)>,
    pub next_cursor: Option<(String, String)>,
    pub has_more: bool,
}

impl CollectionBudget {
    pub(crate) fn new() -> Self {
        Self {
            graphs: 16,
            steps: 256,
            actions: 256,
            bytes: 1024 * 1024,
        }
    }

    pub(crate) fn consume_bytes(&mut self, bytes: usize) -> bool {
        if bytes > self.bytes {
            return false;
        }
        self.bytes -= bytes;
        true
    }
}

async fn with_graph_reservation<T>(
    limiter: Option<&dyn claw_api::storage_budget::StorageLimiter>,
    payload_bytes: usize,
    recovery: bool,
    database_growth: bool,
    operation: impl std::future::Future<Output = Result<T, ClawError>>,
) -> Result<T, ClawError> {
    use claw_api::storage_budget::with_storage_reservation;
    let demands = graph_storage_demands(payload_bytes, recovery, database_growth);
    with_storage_reservation(limiter, &demands, operation).await
}

fn graph_storage_demands(
    payload_bytes: usize,
    recovery: bool,
    database_growth: bool,
) -> Vec<claw_api::storage_budget::StorageDemand> {
    use claw_api::storage_budget::{StorageClass, StorageDemand};
    let payload = u64::try_from(payload_bytes).unwrap_or(u64::MAX);
    let mut demands = Vec::with_capacity(2);
    if database_growth {
        demands.push(StorageDemand {
            class: StorageClass::GraphDatabase,
            bytes: payload.saturating_mul(4).saturating_add(256 * 1024),
        });
    }
    demands.push(StorageDemand {
        class: if recovery {
            StorageClass::GraphWalRecovery
        } else {
            StorageClass::GraphWal
        },
        bytes: payload.saturating_mul(8).saturating_add(512 * 1024),
    });
    demands
}

fn managed_graph_collection_demands(
    transaction_growth_bytes: Option<u64>,
) -> Result<[claw_api::storage_budget::StorageDemand; 1], ClawError> {
    use claw_api::storage_budget::{StorageClass, StorageDemand};
    let bytes = transaction_growth_bytes
        .filter(|bytes| *bytes != 0)
        .ok_or_else(|| {
            ClawError::Execution("managed graph transaction WAL limit is unavailable".to_string())
        })?;
    Ok([StorageDemand {
        class: StorageClass::GraphWalRecovery,
        bytes,
    }])
}

pub(crate) async fn reserve_managed_graph_request(
    limiter: &dyn claw_api::storage_budget::StorageLimiter,
    trace_id: &str,
    payload_bytes: usize,
    recovery: bool,
    database_growth: bool,
    independent: bool,
) -> Result<claw_memory::sqlite::ManagedWalReservation, ClawError> {
    use claw_api::storage_budget::{RequestWalTail, StorageClass, WalDatabase};
    let demands = graph_storage_demands(payload_bytes, recovery, database_growth);
    let mut request_bound = true;
    let storage = if recovery {
        let wal_bytes = demands
            .iter()
            .find(|demand| demand.class == StorageClass::GraphWalRecovery)
            .ok_or_else(|| ClawError::Execution("graph WAL demand is unavailable".to_string()))?
            .bytes;
        let non_wal: Vec<_> = demands
            .iter()
            .copied()
            .filter(|demand| demand.class != StorageClass::GraphWalRecovery)
            .collect();
        let tail = RequestWalTail {
            memory_bytes: 0,
            graph_bytes: wal_bytes,
        };
        match limiter
            .replenish_request_tail_and_wal(trace_id, tail, &non_wal)
            .await?
        {
            Some(storage) => storage,
            None => {
                // A retired request's cleanup uses shared accounting, without recreating its tail.
                request_bound = false;
                limiter
                    .reserve_wal_write(WalWriteScope::Independent, &demands)
                    .await?
            }
        }
    } else if independent {
        // A runtime-initiated safety action is not bound to an authenticated
        // session request, so it is accounted on the independent WAL channel
        // instead of a request tail. Reservation and budget checks still run
        // unchanged; an exhausted budget fails closed here.
        request_bound = false;
        limiter
            .reserve_wal_write(WalWriteScope::Independent, &demands)
            .await?
    } else {
        limiter
            .reserve_wal_write(
                WalWriteScope::Request {
                    trace_id: trace_id.to_string(),
                },
                &demands,
            )
            .await?
    };
    claw_memory::sqlite::ManagedWalReservation::new(
        storage,
        WalDatabase::Graph,
        request_bound.then_some(trace_id),
    )
    .await
}

async fn lock_managed_checkpoint(
    operation_lock: Option<FileLock>,
    gate: Arc<Mutex<()>>,
    reservation: &mut claw_memory::sqlite::ManagedWalReservation,
) -> Result<(Option<File>, tokio::sync::OwnedMutexGuard<()>), ClawError> {
    let operation = match operation_lock {
        Some(lock) => match lock.shared().await {
            Ok(operation) => Some(operation),
            Err(error) => {
                reservation.finish_unbound()?;
                reservation
                    .settle(claw_memory::sqlite::ManagedWalOutcome::RolledBack)
                    .await?;
                return Err(error);
            }
        },
        None => None,
    };
    Ok((operation, gate.lock_owned().await))
}

async fn graph_write_operation(lock: Option<FileLock>) -> Result<Option<File>, ClawError> {
    let Some(lock) = lock else {
        return Ok(None);
    };
    for attempt in 0..=5 {
        match lock.shared().await {
            Ok(operation) => return Ok(Some(operation)),
            Err(ClawError::Busy { .. }) if attempt < 5 => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(ClawError::Execution(
        "graph write lock attempts exhausted".into(),
    ))
}

enum CheckpointWriteFailure {
    NotStarted(ClawError),
    Unknown(ClawError),
}

struct CheckpointWaitGuard {
    work: claw_api::WorkReservation,
    finished: bool,
}

impl Drop for CheckpointWaitGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.work.mark_retained();
        }
    }
}

struct ManagedCheckpointStartup {
    schema: ManagedCheckpointSchema,
    startup: Box<dyn claw_api::storage_budget::StorageReservation>,
}

struct ManagedCheckpointSchema {
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    wal_vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
    transaction_growth_bytes: u64,
}

async fn checkpoint_schema_statement(
    pool: &SqlitePool,
    managed: Option<&ManagedCheckpointSchema>,
    statement: &'static str,
) -> Result<(), ClawError> {
    if let Some(managed) = managed {
        claw_memory::sqlite::execute_managed_schema_statement(
            pool.clone(),
            managed.wal_vfs.clone(),
            Arc::clone(&managed.limiter),
            claw_api::storage_budget::WalDatabase::Graph,
            managed.transaction_growth_bytes,
            statement,
        )
        .await
    } else {
        sqlx::query(statement)
            .execute(pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
    }
}

fn completed_lock_remaining(
    budget: &claw_api::TaskBudget,
    cancellation: Option<&watch::Receiver<bool>>,
) -> Result<Duration, ClawError> {
    if budget.is_cancelled() || cancellation.is_some_and(|signal| *signal.borrow()) {
        return Err(ClawError::Agent("run cancelled".to_string()));
    }
    let remaining = budget.remaining(claw_api::BudgetPhase::Recovery);
    if remaining.is_zero() {
        return Err(ClawError::ResourceLimit(
            "checkpoint lock deadline expired".to_string(),
        ));
    }
    Ok(remaining)
}

fn request_checkpoint_ready(
    budget: &claw_api::TaskBudget,
    cancellation: Option<&watch::Receiver<bool>>,
    completed: bool,
) -> Result<(), ClawError> {
    if completed {
        return completed_lock_remaining(budget, cancellation).map(|_| ());
    }
    if budget.is_cancelled() || cancellation.is_some_and(|signal| *signal.borrow()) {
        return Err(ClawError::Agent("run cancelled".to_string()));
    }
    if budget.remaining(claw_api::BudgetPhase::Ordinary).is_zero() {
        return Err(ClawError::ResourceLimit(
            "checkpoint deadline expired".to_string(),
        ));
    }
    Ok(())
}

async fn wait_completed_cancellation(cancellation: &mut Option<watch::Receiver<bool>>) {
    loop {
        match cancellation.as_mut() {
            Some(signal) => {
                if *signal.borrow_and_update() {
                    return;
                }
                if signal.changed().await.is_err() {
                    *cancellation = None;
                }
            }
            None => std::future::pending::<()>().await,
        }
    }
}

// Note: We use JSON for checkpoint serialization rather than MessagePack (rmp-serde)
// because Message's `#[serde(skip_serializing_if = "Option::is_none")]` causes
// rmp-serde to omit None fields, which breaks deserialization (expects all 5 fields).
// JSON is slightly larger but handles optional fields correctly and is human-readable
// for debugging. The checkpoint data is small (bounded by max context messages).

/// Current durable schema for agent-loop checkpoints.
pub const AGENT_CHECKPOINT_VERSION: u32 = 5;
const RECOVERY_DISCOVERY_LIMIT: i64 = 256;

const fn legacy_checkpoint_version() -> u32 {
    1
}

/// The restart boundary represented by an [`AgentCheckpoint`].
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentCheckpointPhase {
    /// The provider has not yet been called for `iteration`.
    #[default]
    BeforeProvider,
    /// The provider response is durable and these tool calls must be recovered.
    ToolsPending,
    /// The provider response is final and can be returned without replaying work.
    Completed,
}

impl AgentCheckpointPhase {
    const fn storage_name(self) -> &'static str {
        match self {
            Self::BeforeProvider => "before_provider",
            Self::ToolsPending => "tools_pending",
            Self::Completed => "completed",
        }
    }
}

fn user_message_hash(message: &str) -> String {
    format!("{:x}", Sha256::digest(message.as_bytes()))
}

/// Serializable snapshot of the agent loop state at a specific iteration.
///
/// This is the minimal state needed to resume an interrupted agent loop.
/// Provider, tools, and config are NOT stored — they are reconstructed from
/// the application configuration on resume.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCheckpoint {
    /// Schema version. Missing means the legacy before-provider format.
    #[serde(default = "legacy_checkpoint_version")]
    pub version: u32,
    /// Unique trace identifier for this processing run
    pub trace_id: String,
    /// Original user message that started the loop
    pub user_message: String,
    /// Request-scoped multimodal input. Missing in pre-v4 checkpoints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_parts: Vec<ContentPart>,
    /// Explicit deterministic request, absent from pre-v5 checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_invocations: Option<Vec<claw_api::SkillInvocation>>,
    /// Frozen single-tool request; never reconstructed from model output on resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<ToolCall>,
    /// Current conversation context (all messages so far)
    pub messages: Vec<Message>,
    /// Which iteration the loop was on (0-indexed)
    pub iteration: u32,
    /// Cumulative tool calls received so far (for budget validation)
    pub tool_calls_received: usize,
    /// Exact restart boundary for this snapshot.
    #[serde(default)]
    pub phase: AgentCheckpointPhase,
    /// Provider-issued calls awaiting durable graph execution.
    #[serde(default)]
    pub pending_tool_calls: Vec<ToolCall>,
    /// Final response retained by a completion tombstone until cleanup succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_response: Option<String>,
    /// ISO 8601 timestamp of last checkpoint
    pub saved_at: String,
    /// Estimated tokens at checkpoint time
    pub estimated_tokens: usize,
}

/// Incremental checkpoint delta — only the messages added since the last save.
///
/// Used by `save_incremental()` to avoid re-serializing the entire message
/// history on each iteration. On resume, the loader reconstructs the full
/// context by applying deltas in order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointDelta {
    /// Trace this delta belongs to
    pub trace_id: String,
    /// New messages to append (in order)
    pub new_messages: Vec<Message>,
    /// Updated iteration counter
    pub iteration: u32,
    /// Updated tool call count
    pub tool_calls_received: usize,
    /// Updated token estimate
    pub estimated_tokens: usize,
    /// ISO 8601 timestamp
    pub saved_at: String,
}

/// Checkpoint manager with SQLite persistence.
///
/// Uses WAL mode for crash safety — a crash during `save()` will not corrupt
/// the database. The previous checkpoint remains valid until the new one is
/// fully committed.
pub struct CheckpointManager {
    pool: SqlitePool,
    lifecycle_guard: Mutex<Option<Arc<File>>>,
    operation_lock: Option<FileLock>,
    #[cfg(windows)]
    database_path: Option<PathBuf>,
    write_gate: Arc<Mutex<()>>,
    storage_limiter: OnceLock<Arc<dyn claw_api::storage_budget::StorageLimiter>>,
    wal_vfs: OnceLock<claw_memory::sqlite_vfs::WalVfsDatabase>,
    #[cfg(test)]
    completed_lock_contention: tokio::sync::Notify,
}

impl CheckpointManager {
    /// Create a new checkpoint manager and initialize the schema.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` if connection or schema init fails.
    pub async fn new(database_url: &str) -> Result<Self, ClawError> {
        let database_path = database_path_from_url(database_url);
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::open_with_options(options, database_path, None, None).await
    }

    /// Open the runtime graph database through the managed WAL and storage limiter.
    pub(crate) async fn open_with_managed_storage(
        path: &std::path::Path,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        wal_vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
    ) -> Result<Self, ClawError> {
        use claw_api::storage_budget::{StorageClass, StorageDemand};
        limits.validate().map_err(ClawError::Config)?;
        let path = path.to_path_buf();
        let limits = *limits;
        tokio::spawn(async move {
            let startup = limiter
                .reserve(&[StorageDemand {
                    class: StorageClass::GraphDatabase,
                    bytes: 1024 * 1024,
                }])
                .await?;
            let options = claw_memory::sqlite::with_sqlite_lifetime_guard(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
                "__claw_storage_writer_lifetime",
                Arc::clone(&limiter),
            );
            let options = wal_vfs.options(options);
            let managed = ManagedCheckpointStartup {
                schema: ManagedCheckpointSchema {
                    limiter,
                    wal_vfs,
                    transaction_growth_bytes: limits.wal_transaction_growth_bytes,
                },
                startup,
            };
            Self::open_with_options(
                options,
                Some(path),
                Some(limits.graph_db_bytes),
                Some(managed),
            )
            .await
        })
        .await
        .map_err(|error| {
            ClawError::Execution(format!("checkpoint startup worker failed: {error}"))
        })?
    }

    /// Share the bounded graph pool with the node checkpoint store.
    pub(crate) fn shared_pool(&self) -> SqlitePool {
        self.pool.clone()
    }

    pub(crate) fn runtime_wal_vfs(&self) -> Option<claw_memory::sqlite_vfs::WalVfsDatabase> {
        self.wal_vfs.get().cloned()
    }

    /// Hold the existing graph operation lock until the caller releases the
    /// original request tail. A successful snapshot alone is not sufficient:
    /// a new graph could otherwise publish Prepared after the snapshot.
    pub(crate) async fn verify_owner_has_no_recovery(
        &self,
        owner: &GraphOwner,
    ) -> Result<File, ClawError> {
        let fields = [
            owner.namespace.as_str(),
            owner.thread_id.as_str(),
            owner.request_id.as_str(),
            owner.trace_id.as_str(),
        ];
        if fields
            .iter()
            .any(|field| field.is_empty() || field.len() > 256 * 1024)
            || fields.iter().map(|field| field.len()).sum::<usize>() > 1024 * 1024
        {
            return Err(ClawError::ResourceLimit(
                "graph owner is empty or exceeds the storage limits".to_string(),
            ));
        }
        let lock = self.operation_lock.as_ref().ok_or_else(|| {
            ClawError::Execution("graph operation lock is unavailable".to_string())
        })?;
        let operation = lock.try_exclusive().await?.ok_or_else(|| ClawError::Busy {
            scope: "graph_operation_lock".to_string(),
            limit: 1,
            active: 1,
        })?;
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::verify_owner_graph_snapshot(&mut transaction, owner).await?;
        transaction
            .commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(operation)
    }

    async fn verify_owner_graph_snapshot(
        connection: &mut sqlx::SqliteConnection,
        owner: &GraphOwner,
    ) -> Result<(), ClawError> {
        // Each lookup returns only one bounded identifier. The owner index is
        // ordered by rowid within its fixed namespace and trace; the second
        // pass uses the run_id primary key to catch missing or mismatched owner
        // columns. Both passes share the caller's SQLite read snapshot.
        let mut after_rowid: Option<i64> = None;
        loop {
            let row: Option<(i64, Option<i64>)> = match after_rowid {
                Some(cursor) => sqlx::query_as(
                    "SELECT rowid, length(CAST(run_id AS BLOB)) FROM graph_runs INDEXED BY idx_graph_runs_owner WHERE owner_namespace = ? AND owner_trace_id = ? AND rowid > ? ORDER BY rowid LIMIT 1",
                ).bind(&owner.namespace).bind(&owner.trace_id).bind(cursor).fetch_optional(&mut *connection).await,
                None => sqlx::query_as(
                    "SELECT rowid, length(CAST(run_id AS BLOB)) FROM graph_runs INDEXED BY idx_graph_runs_owner WHERE owner_namespace = ? AND owner_trace_id = ? ORDER BY rowid LIMIT 1",
                ).bind(&owner.namespace).bind(&owner.trace_id).fetch_optional(&mut *connection).await,
            }.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((rowid, length)) = row else { break };
            let length = length.ok_or_else(|| {
                ClawError::Execution("owned graph run ID is unavailable".to_string())
            })?;
            if !(1..=262_144).contains(&length) {
                return Err(ClawError::ResourceLimit(
                    "owned graph run ID exceeds the bounded check".to_string(),
                ));
            }
            let (run_id,): (String,) =
                sqlx::query_as("SELECT run_id FROM graph_runs WHERE rowid = ?")
                    .bind(rowid)
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            Self::verify_owner_graph_candidate(connection, owner, &run_id).await?;
            after_rowid = Some(rowid);
        }

        let lower = format!("agent:{}:tool:", owner.trace_id);
        let upper = format!("agent:{}:tool;", owner.trace_id);
        let mut after_run_id: Option<String> = None;
        loop {
            let row: Option<(i64, Option<i64>)> = match &after_run_id {
                Some(cursor) => sqlx::query_as(
                    "SELECT rowid, length(CAST(run_id AS BLOB)) FROM graph_runs WHERE run_id >= ? AND run_id < ? AND run_id > ? ORDER BY run_id LIMIT 1",
                ).bind(&lower).bind(&upper).bind(cursor).fetch_optional(&mut *connection).await,
                None => sqlx::query_as(
                    "SELECT rowid, length(CAST(run_id AS BLOB)) FROM graph_runs WHERE run_id >= ? AND run_id < ? ORDER BY run_id LIMIT 1",
                ).bind(&lower).bind(&upper).fetch_optional(&mut *connection).await,
            }.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((rowid, length)) = row else { break };
            let length = length
                .ok_or_else(|| ClawError::Execution("graph run ID is unavailable".to_string()))?;
            if !(1..=262_144).contains(&length) {
                return Err(ClawError::ResourceLimit(
                    "graph run ID exceeds the bounded check".to_string(),
                ));
            }
            let (run_id,): (String,) =
                sqlx::query_as("SELECT run_id FROM graph_runs WHERE rowid = ?")
                    .bind(rowid)
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            Self::verify_owner_graph_candidate(connection, owner, &run_id).await?;
            after_run_id = Some(run_id);
        }
        Ok(())
    }

    async fn verify_owner_graph_candidate(
        connection: &mut sqlx::SqliteConnection,
        owner: &GraphOwner,
        run_id: &str,
    ) -> Result<(), ClawError> {
        let mut budget = CollectionBudget::new();
        if !budget.consume_bytes(run_id.len()) {
            return Err(ClawError::ResourceLimit(
                "graph run ID exceeds the bounded check".to_string(),
            ));
        }
        let (namespace_len, trace_len, graph_len): (Option<i64>, Option<i64>, i64) =
            sqlx::query_as("SELECT length(CAST(owner_namespace AS BLOB)), length(CAST(owner_trace_id AS BLOB)), length(data) FROM graph_runs WHERE run_id = ?")
                .bind(run_id).fetch_one(&mut *connection).await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let (Some(namespace_len), Some(trace_len)) = (namespace_len, trace_len) else {
            return Err(ClawError::Execution(
                "graph request ownership is unavailable".to_string(),
            ));
        };
        if [namespace_len, trace_len, graph_len]
            .into_iter()
            .any(|length| !(0..=262_144).contains(&length))
        {
            return Err(ClawError::ResourceLimit(
                "graph ownership or checkpoint exceeds 256 KiB".to_string(),
            ));
        }
        let bytes = usize::try_from(namespace_len + trace_len + graph_len)
            .map_err(|_| ClawError::Serialization("invalid graph checkpoint size".to_string()))?;
        if !budget.consume_bytes(bytes) {
            return Err(ClawError::ResourceLimit(
                "owned graphs exceed the bounded check".to_string(),
            ));
        }
        let (namespace, trace, data): (String, String, Vec<u8>) = sqlx::query_as(
            "SELECT owner_namespace, owner_trace_id, data FROM graph_runs WHERE run_id = ?",
        )
        .bind(run_id)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        let graph: GraphCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let stored_owner = graph.owner.as_ref().ok_or_else(|| {
            ClawError::Execution("graph request ownership is unavailable".to_string())
        })?;
        if stored_owner.namespace.is_empty()
            || stored_owner.thread_id.is_empty()
            || stored_owner.request_id.is_empty()
            || stored_owner.trace_id.is_empty()
            || graph.state.action.id.is_empty()
            || namespace != stored_owner.namespace
            || trace != stored_owner.trace_id
            || graph.run_id != run_id
            || graph.thread_id != stored_owner.trace_id
            || run_id
                != format!(
                    "agent:{}:tool:{}",
                    stored_owner.trace_id, graph.state.action.id
                )
        {
            return Err(ClawError::Execution(
                "graph identity or owner index does not match".to_string(),
            ));
        }
        if stored_owner != owner {
            // A different trace can contain the target prefix. Ignore it
            // only after its own index, complete owner and run ID agree.
            if stored_owner.trace_id == owner.trace_id {
                return Err(ClawError::Execution(
                    "graph owner does not match the request".to_string(),
                ));
            }
            return Ok(());
        }
        if !matches!(graph.status, RunStatus::Completed | RunStatus::Failed)
            || graph.current_node != NodeId::Complete
            || graph.interrupt.is_some()
            || graph.collected
        {
            return Err(ClawError::Execution(
                "graph requires recovery or is unavailable".to_string(),
            ));
        }
        let actions: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT length(CAST(action_id AS BLOB)), length(data) FROM tool_actions WHERE run_id = ? LIMIT 2",
        ).bind(run_id).fetch_all(&mut *connection).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let [(action_id_len, action_len)] = actions.as_slice() else {
            return Err(ClawError::Execution(
                "graph action is missing or ambiguous".to_string(),
            ));
        };
        let step: Option<(i64, i64)> = sqlx::query_as(
            "SELECT sequence, length(data) FROM graph_steps WHERE run_id = ? ORDER BY sequence DESC LIMIT 1",
        ).bind(run_id).fetch_optional(&mut *connection).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let (sequence, step_len) =
            step.ok_or_else(|| ClawError::Execution("graph terminal step is missing".to_string()))?;
        if [*action_id_len, *action_len, step_len]
            .into_iter()
            .any(|length| !(0..=262_144).contains(&length))
        {
            return Err(ClawError::ResourceLimit(
                "graph action or step exceeds 256 KiB".to_string(),
            ));
        }
        let bytes = usize::try_from(*action_id_len + *action_len + step_len)
            .map_err(|_| ClawError::Serialization("invalid graph action size".to_string()))?;
        if !budget.consume_bytes(bytes) {
            return Err(ClawError::ResourceLimit(
                "owned graph actions exceed the bounded check".to_string(),
            ));
        }
        let (action_id, action_data): (String, Vec<u8>) =
            sqlx::query_as("SELECT action_id, data FROM tool_actions WHERE run_id = ? LIMIT 1")
                .bind(run_id)
                .fetch_one(&mut *connection)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let (step_data,): (Vec<u8>,) =
            sqlx::query_as("SELECT data FROM graph_steps WHERE run_id = ? AND sequence = ?")
                .bind(run_id)
                .bind(sequence)
                .fetch_one(&mut *connection)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let action: ToolActionRecord = serde_json::from_slice(&action_data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let step: GraphStep = serde_json::from_slice(&step_data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if action_id != graph.state.action.id
            || action.run_id != run_id
            || action.action_id != action_id
            || !graph_action_is_settled(graph.status, &action)
            || i64::try_from(graph.sequence).ok() != Some(sequence)
            || step.run_id != run_id
            || step.sequence != graph.sequence
            || step.action_id != action_id
            || step.node != NodeId::Complete
            || step.status != graph.status
            || !step.committed
        {
            return Err(ClawError::Execution(
                "graph action or terminal step requires recovery".to_string(),
            ));
        }
        Ok(())
    }

    async fn open_with_options(
        mut options: SqliteConnectOptions,
        database_path: Option<PathBuf>,
        max_bytes: Option<u64>,
        managed: Option<ManagedCheckpointStartup>,
    ) -> Result<Self, ClawError> {
        let (managed, mut startup) = match managed {
            Some(ManagedCheckpointStartup { schema, startup }) => (Some(schema), Some(startup)),
            None => (None, None),
        };
        let operation_lock = database_path
            .as_ref()
            .map(|path| FileLock::for_database(path, LockKind::Operations))
            .transpose()?;
        let lifecycle_guard = match &database_path {
            Some(path) => Some(Arc::new(
                FileLock::for_database(path, LockKind::Lifecycle)?
                    .shared()
                    .await?,
            )),
            None => None,
        };
        if let Some(guard) = &lifecycle_guard {
            options = claw_memory::sqlite::with_sqlite_lifetime_guard(
                options,
                "__claw_database_lifetime",
                Arc::clone(guard),
            );
        }
        let mut pool_options = SqlitePoolOptions::new().max_connections(2);
        if let Some(max_bytes) = max_bytes {
            pool_options = pool_options.after_connect(move |connection, _| {
                Box::pin(claw_memory::sqlite::enforce_database_page_limit(
                    connection, max_bytes,
                ))
            });
        }
        let pool = pool_options
            .connect_with(options)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        let startup_result: Result<(), ClawError> = async {
            if let Some(managed) = managed.as_ref() {
                claw_memory::sqlite::set_managed_journal_mode(
                    pool.clone(),
                    managed.wal_vfs.clone(),
                    Arc::clone(&managed.limiter),
                    claw_api::storage_budget::WalDatabase::Graph,
                    managed.transaction_growth_bytes,
                )
                .await?;
                let reservation = startup.as_mut().ok_or_else(|| {
                    ClawError::Execution(
                        "checkpoint startup reservation is unavailable".to_string(),
                    )
                })?;
                claw_api::storage_budget::commit_storage_reservation(reservation.as_mut()).await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = startup_result {
            pool.close().await;
            return Err(error);
        }
        drop(startup);

        let initialization: Result<(), ClawError> = async {
            for pragma in [
                "PRAGMA journal_mode=WAL",
                "PRAGMA synchronous=FULL",
                "PRAGMA busy_timeout=5000",
                "PRAGMA foreign_keys=ON",
            ] {
                if managed.is_some() && pragma == "PRAGMA journal_mode=WAL" {
                    continue;
                }
                sqlx::query(pragma)
                    .execute(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            }

            checkpoint_schema_statement(
                &pool,
                managed.as_ref(),
                r"
            CREATE TABLE IF NOT EXISTS checkpoints (
                trace_id TEXT PRIMARY KEY,
                data BLOB NOT NULL,
                phase TEXT,
                user_message_hash TEXT,
                updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
            )
            ",
            )
            .await?;

            // Existing v1/v2/v3 databases predate the indexed recovery metadata.
            // Keep the JSON blob authoritative while adding nullable columns so
            // the migration is crash-safe and does not rewrite user content.
            let columns: Vec<(String,)> =
                sqlx::query_as("SELECT name FROM pragma_table_info('checkpoints')")
                    .fetch_all(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            if !columns.iter().any(|(name,)| name == "phase") {
                checkpoint_schema_statement(
                    &pool,
                    managed.as_ref(),
                    "ALTER TABLE checkpoints ADD COLUMN phase TEXT",
                )
                .await?;
            }
            if !columns
                .iter()
                .any(|(name,)| name == "user_message_hash")
            {
                checkpoint_schema_statement(
                    &pool,
                    managed.as_ref(),
                    "ALTER TABLE checkpoints ADD COLUMN user_message_hash TEXT",
                )
                .await?;
            }
            for statement in [
                "CREATE INDEX IF NOT EXISTS idx_checkpoints_recovery ON checkpoints(user_message_hash, updated_at DESC)",
                "CREATE INDEX IF NOT EXISTS idx_checkpoints_phase_updated ON checkpoints(phase, updated_at DESC)",
                "CREATE INDEX IF NOT EXISTS idx_checkpoints_legacy_order ON checkpoints(COALESCE(updated_at, '') DESC, trace_id ASC) WHERE phase IS NULL OR user_message_hash IS NULL",
            ] {
                checkpoint_schema_statement(&pool, managed.as_ref(), statement).await?;
            }

            Ok(())
        }
        .await;

        if let Err(error) = initialization {
            // Recovery may replace this file immediately. Explicitly drain the
            // pool instead of relying on asynchronous Drop semantics.
            pool.close().await;
            return Err(error);
        }

        let (storage_limiter, wal_vfs) = match managed {
            Some(managed) => (
                OnceLock::from(managed.limiter),
                OnceLock::from(managed.wal_vfs),
            ),
            None => (OnceLock::new(), OnceLock::new()),
        };
        info!("Checkpoint manager initialized (WAL mode)");
        Ok(Self {
            pool,
            lifecycle_guard: Mutex::new(lifecycle_guard),
            operation_lock,
            #[cfg(windows)]
            database_path,
            write_gate: Arc::new(Mutex::new(())),
            storage_limiter,
            wal_vfs,
            #[cfg(test)]
            completed_lock_contention: tokio::sync::Notify::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn bind_storage_limiter(
        &self,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    ) -> Result<(), ClawError> {
        self.storage_limiter.set(limiter).map_err(|_| {
            ClawError::Execution("checkpoint storage limiter is already bound".to_string())
        })
    }

    /// Run SQLite's bounded integrity check.
    pub async fn quick_check(&self) -> Result<(), ClawError> {
        let rows: Vec<(String,)> = sqlx::query_as("PRAGMA quick_check")
            .fetch_all(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if rows.len() == 1 && rows[0].0.eq_ignore_ascii_case("ok") {
            Ok(())
        } else {
            Err(ClawError::Database(format!(
                "SQLite quick_check failed: {}",
                rows.into_iter()
                    .map(|row| row.0)
                    .collect::<Vec<_>>()
                    .join("; ")
            )))
        }
    }

    /// Create a transactionally consistent standalone SQLite image.
    pub async fn consistent_copy(&self, destination: &std::path::Path) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed standalone checkpoint copy is unavailable; use the controlled paired backup".to_string(),
            ));
        }
        let _write_gate = self.write_gate.lock().await;
        if destination.exists() {
            return Err(ClawError::Io(format!(
                "backup destination already exists: {}",
                destination.display()
            )));
        }
        let destination = destination.to_string_lossy().replace('\\', "/");
        let result = sqlx::query("VACUUM INTO ?")
            .bind(&destination)
            .execute(&self.pool)
            .await;
        if let Err(error) = result {
            let _ = std::fs::remove_file(&destination);
            return Err(ClawError::Database(format!(
                "create consistent SQLite backup: {error}"
            )));
        }
        Ok(())
    }

    pub async fn close(&self) {
        let _write_gate = self.write_gate.lock().await;
        self.pool.close().await;
        // A closed pool retains its connect options, including the lifecycle
        // guard. Actual SQLite connections keep their own guard until close.
        self.pool.set_connect_options(SqliteConnectOptions::new());
        self.lifecycle_guard.lock().await.take();
        #[cfg(windows)]
        if let Some(path) = &self.database_path {
            wait_for_windows_file_release(path).await;
        }
    }

    /// Save a checkpoint. Overwrites any existing checkpoint for this trace_id.
    ///
    /// Uses `INSERT OR REPLACE` for atomic upsert — the old checkpoint is
    /// visible until the new one is fully committed (crash-safe).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Serialization` or `ClawError::Database` on failure.
    pub async fn save(&self, checkpoint: &AgentCheckpoint) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed checkpoint write without request work is unavailable".to_string(),
            ));
        }
        self.save_with_operation(checkpoint, None, None).await
    }

    pub(crate) async fn save_for_request(
        &self,
        checkpoint: &AgentCheckpoint,
        budget: &claw_api::TaskBudget,
        mut cancellation: Option<watch::Receiver<bool>>,
    ) -> Result<(), ClawError> {
        let Some(vfs) = self.wal_vfs.get().cloned() else {
            return if checkpoint.phase == AgentCheckpointPhase::Completed {
                self.save_completed_with_budget(checkpoint, budget, cancellation)
                    .await
            } else {
                self.save(checkpoint).await
            };
        };
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ClawError::Execution("managed checkpoint accounting is unavailable".to_string())
        })?;
        let completed = checkpoint.phase == AgentCheckpointPhase::Completed;
        let phase = if completed {
            claw_api::BudgetPhase::Recovery
        } else {
            claw_api::BudgetPhase::Ordinary
        };
        request_checkpoint_ready(budget, cancellation.as_ref(), completed)?;
        let work = budget.try_begin_work(phase).map_err(|error| match error {
            claw_api::budget::BudgetError::Exceeded(error) => ClawError::RunBudgetExceeded(error),
            claw_api::budget::BudgetError::Cancelled => {
                ClawError::Agent("run cancelled".to_string())
            }
            other => ClawError::ResourceLimit(other.to_string()),
        })?;
        let operation = if completed {
            let operation = self
                .wait_for_completed_operation(budget, &mut cancellation)
                .await?;
            request_checkpoint_ready(budget, cancellation.as_ref(), true)?;
            operation
        } else {
            None
        };
        let size = serde_json::to_vec(checkpoint)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let pool = self.pool.clone();
        let operation_lock = self.operation_lock.clone();
        let gate = Arc::clone(&self.write_gate);
        let checkpoint = checkpoint.clone();
        let budget = budget.clone();
        let mut waiting = CheckpointWaitGuard {
            work: work.clone(),
            finished: false,
        };
        let worker = tokio::spawn(async move {
            use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};
            let _work = work;
            let mut reservation = reserve_managed_graph_request(
                limiter.as_ref(),
                &checkpoint.trace_id,
                size,
                completed,
                true,
                false,
            )
            .await?;
            let prepared: Result<_, ClawError> = async {
                let operation = match operation {
                    Some(operation) => Some(operation),
                    None => match operation_lock {
                        Some(lock) => Some(lock.shared().await?),
                        None => None,
                    },
                };
                request_checkpoint_ready(&budget, cancellation.as_ref(), completed)?;
                let gate = gate.lock_owned().await;
                let data = serde_json::to_vec(&checkpoint)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if data.len() > 256 * 1024 || checkpoint.trace_id.len() > 256 * 1024 {
                    return Err(ClawError::ResourceLimit(
                        "agent checkpoint field exceeds 256 KiB".to_string(),
                    ));
                }
                request_checkpoint_ready(&budget, cancellation.as_ref(), completed)?;
                Ok((operation, gate, data))
            }
            .await;
            let (_operation, _gate, data) = match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    reservation.finish_unbound()?;
                    reservation.settle(ManagedWalOutcome::RolledBack).await?;
                    return Err(error);
                }
            };
            let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let result = match connection.parts() {
                Ok((connection, _)) => sqlx::query("INSERT INTO checkpoints (trace_id, data, phase, user_message_hash, updated_at) VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP) ON CONFLICT(trace_id) DO UPDATE SET data = excluded.data, phase = excluded.phase, user_message_hash = excluded.user_message_hash, updated_at = CURRENT_TIMESTAMP")
                    .bind(&checkpoint.trace_id)
                    .bind(&data)
                    .bind(checkpoint.phase.storage_name())
                    .bind(user_message_hash(&checkpoint.user_message))
                    .execute(connection)
                    .await
                    .map(|_| ())
                    .map_err(|error| ClawError::Database(error.to_string())),
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => connection.finish(ManagedWalOutcome::Committed).await,
                Err(error) => Err(connection.discard(error).await),
            }
        });
        let result = worker.await;
        waiting.finished = true;
        result.map_err(|error| {
            ClawError::Execution(format!("checkpoint write worker failed: {error}"))
        })?
    }

    /// Save a completed checkpoint after bounded operation-lock waiting.
    pub(crate) async fn save_completed_with_budget(
        &self,
        checkpoint: &AgentCheckpoint,
        budget: &claw_api::TaskBudget,
        mut cancellation: Option<watch::Receiver<bool>>,
    ) -> Result<(), ClawError> {
        if checkpoint.phase != AgentCheckpointPhase::Completed {
            return Err(ClawError::Agent(
                "completed checkpoint required".to_string(),
            ));
        }
        let operation = self
            .wait_for_completed_operation(budget, &mut cancellation)
            .await?;
        completed_lock_remaining(budget, cancellation.as_ref())?;
        self.save_with_operation(checkpoint, operation, Some((budget, cancellation.as_ref())))
            .await
    }

    async fn wait_for_completed_operation(
        &self,
        budget: &claw_api::TaskBudget,
        cancellation: &mut Option<watch::Receiver<bool>>,
    ) -> Result<Option<File>, ClawError> {
        const CHECK_INTERVAL: Duration = Duration::from_millis(10);
        completed_lock_remaining(budget, cancellation.as_ref())?;
        let Some(lock) = &self.operation_lock else {
            return Ok(None);
        };
        loop {
            let attempt = lock.shared();
            tokio::pin!(attempt);
            let result = loop {
                let remaining = completed_lock_remaining(budget, cancellation.as_ref())?;
                tokio::select! {
                    biased;
                    () = wait_completed_cancellation(cancellation) => {
                        return Err(ClawError::Agent("run cancelled".to_string()));
                    }
                    result = &mut attempt => break result,
                    () = tokio::time::sleep(remaining.min(CHECK_INTERVAL)) => {}
                }
            };
            match result {
                Ok(operation) => {
                    completed_lock_remaining(budget, cancellation.as_ref())?;
                    return Ok(Some(operation));
                }
                Err(ClawError::Busy { ref scope, .. }) if scope == "database_lock" => {
                    #[cfg(test)]
                    self.completed_lock_contention.notify_one();
                }
                Err(error) => return Err(error),
            }
            let remaining = completed_lock_remaining(budget, cancellation.as_ref())?;
            tokio::select! {
                biased;
                () = wait_completed_cancellation(cancellation) => {
                    return Err(ClawError::Agent("run cancelled".to_string()));
                }
                () = tokio::time::sleep(remaining.min(CHECK_INTERVAL)) => {}
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_completed_lock_contention(&self) {
        self.completed_lock_contention.notified().await;
    }

    async fn save_with_operation(
        &self,
        checkpoint: &AgentCheckpoint,
        operation: Option<File>,
        control: Option<(&claw_api::TaskBudget, Option<&watch::Receiver<bool>>)>,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed checkpoint write without request work is unavailable".to_string(),
            ));
        }
        let size = serde_json::to_vec(checkpoint)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let demands = graph_storage_demands(
            size,
            checkpoint.phase == AgentCheckpointPhase::Completed,
            true,
        );
        claw_api::storage_budget::with_storage_reservation_outcome(
            self.storage_limiter.get().map(AsRef::as_ref),
            &demands,
            async {
                use claw_api::storage_budget::StorageWriteOutcome;
                match self.save_inner(checkpoint, operation, control).await {
                    Ok(()) => StorageWriteOutcome::Committed(()),
                    Err(CheckpointWriteFailure::NotStarted(error)) => {
                        StorageWriteOutcome::RolledBack(error)
                    }
                    Err(CheckpointWriteFailure::Unknown(error)) => {
                        StorageWriteOutcome::Uncertain(error)
                    }
                }
            },
        )
        .await
    }

    async fn save_inner(
        &self,
        checkpoint: &AgentCheckpoint,
        operation: Option<File>,
        control: Option<(&claw_api::TaskBudget, Option<&watch::Receiver<bool>>)>,
    ) -> Result<(), CheckpointWriteFailure> {
        let _operation = match operation {
            Some(operation) => Some(operation),
            None => match &self.operation_lock {
                Some(lock) => Some(
                    lock.shared()
                        .await
                        .map_err(CheckpointWriteFailure::NotStarted)?,
                ),
                None => None,
            },
        };
        if let Some((budget, cancellation)) = control {
            completed_lock_remaining(budget, cancellation)
                .map_err(CheckpointWriteFailure::NotStarted)?;
        }
        let _write_gate = self.write_gate.lock().await;
        let data = serde_json::to_vec(checkpoint).map_err(|error| {
            CheckpointWriteFailure::NotStarted(ClawError::Serialization(error.to_string()))
        })?;
        if data.len() > 256 * 1024 || checkpoint.trace_id.len() > 256 * 1024 {
            return Err(CheckpointWriteFailure::NotStarted(
                ClawError::ResourceLimit("agent checkpoint field exceeds 256 KiB".to_string()),
            ));
        }
        if let Some((budget, cancellation)) = control {
            completed_lock_remaining(budget, cancellation)
                .map_err(CheckpointWriteFailure::NotStarted)?;
        }

        sqlx::query("INSERT INTO checkpoints (trace_id, data, phase, user_message_hash, updated_at) VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP) ON CONFLICT(trace_id) DO UPDATE SET data = excluded.data, phase = excluded.phase, user_message_hash = excluded.user_message_hash, updated_at = CURRENT_TIMESTAMP")
            .bind(&checkpoint.trace_id)
            .bind(&data)
            .bind(checkpoint.phase.storage_name())
            .bind(user_message_hash(&checkpoint.user_message))
            .execute(&self.pool)
            .await
            .map_err(|e| CheckpointWriteFailure::Unknown(ClawError::Database(e.to_string())))?;

        debug!(
            trace_id = %checkpoint.trace_id,
            iteration = checkpoint.iteration,
            messages = checkpoint.messages.len(),
            "Checkpoint saved"
        );
        Ok(())
    }

    /// Save an incremental delta — only the new messages since last save.
    ///
    /// This is significantly faster than `save()` for long conversations because
    /// it only serializes the delta (typically 1-3 messages) rather than the
    /// entire message history. On resume, `load()` returns the full checkpoint
    /// (deltas are merged internally).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Serialization` or `ClawError::Database` on failure.
    pub async fn save_incremental(
        &self,
        existing: &AgentCheckpoint,
        delta: &CheckpointDelta,
    ) -> Result<(), ClawError> {
        // Merge: append delta messages to existing checkpoint
        let mut merged = existing.clone();
        merged.messages.extend(delta.new_messages.iter().cloned());
        merged.iteration = delta.iteration;
        merged.tool_calls_received = delta.tool_calls_received;
        merged.estimated_tokens = delta.estimated_tokens;
        merged.saved_at = delta.saved_at.clone();

        self.save(&merged).await
    }

    /// Load a checkpoint by trace_id.
    ///
    /// Returns `Ok(None)` if no checkpoint exists (normal startup).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Serialization` or `ClawError::Database` on failure.
    pub async fn load(&self, trace_id: &str) -> Result<Option<AgentCheckpoint>, ClawError> {
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("SELECT data FROM checkpoints WHERE trace_id = ?")
                .bind(trace_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;

        match row {
            Some((data,)) => {
                let checkpoint: AgentCheckpoint = serde_json::from_slice(&data)
                    .map_err(|e| ClawError::Serialization(e.to_string()))?;
                info!(
                    trace_id = %trace_id,
                    iteration = checkpoint.iteration,
                    messages = checkpoint.messages.len(),
                    "Checkpoint loaded"
                );
                Ok(Some(checkpoint))
            }
            None => Ok(None),
        }
    }

    /// Check if a checkpoint exists for the given trace_id.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` on failure.
    #[must_use = "check result before proceeding"]
    pub async fn has_checkpoint(&self, trace_id: &str) -> Result<bool, ClawError> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT trace_id FROM checkpoints WHERE trace_id = ?")
                .bind(trace_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;

        Ok(row.is_some())
    }

    /// Delete a checkpoint for explicit cancellation or non-terminal cleanup.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` on failure.
    pub async fn clear(&self, trace_id: &str) -> Result<(), ClawError> {
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed checkpoint accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let operation_lock = self.operation_lock.clone();
            let gate = Arc::clone(&self.write_gate);
            let trace_id = trace_id.to_string();
            return tokio::spawn(async move {
                use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};
                let mut reservation = reserve_managed_graph_request(
                    limiter.as_ref(),
                    &trace_id,
                    trace_id.len(),
                    true,
                    false,
                    false,
                )
                .await?;
                let (_operation, _gate) =
                    lock_managed_checkpoint(operation_lock, gate, &mut reservation).await?;
                let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
                let result = match connection.parts() {
                    Ok((connection, _)) => {
                        sqlx::query("DELETE FROM checkpoints WHERE trace_id = ?")
                            .bind(&trace_id)
                            .execute(connection)
                            .await
                            .map(|_| ())
                            .map_err(|error| ClawError::Database(error.to_string()))
                    }
                    Err(error) => Err(error),
                };
                match result {
                    Ok(()) => connection.finish(ManagedWalOutcome::Committed).await,
                    Err(error) => Err(connection.discard(error).await),
                }
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("checkpoint clear worker failed: {error}"))
            })?;
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            trace_id.len(),
            true,
            false,
            self.clear_inner(trace_id),
        )
        .await
    }

    async fn clear_inner(&self, trace_id: &str) -> Result<(), ClawError> {
        let _operation = match &self.operation_lock {
            Some(lock) => Some(lock.shared().await?),
            None => None,
        };
        let _write_gate = self.write_gate.lock().await;
        sqlx::query("DELETE FROM checkpoints WHERE trace_id = ?")
            .bind(trace_id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        debug!(trace_id = %trace_id, "Checkpoint cleared");
        Ok(())
    }

    /// Atomically acknowledge and remove a terminal response receipt.
    ///
    /// A pending or uncertain checkpoint is never deleted by this operation.
    /// `Ok(false)` means the receipt was already acknowledged or never existed.
    pub async fn acknowledge_completed(&self, trace_id: &str) -> Result<bool, ClawError> {
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed checkpoint accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let operation_lock = self.operation_lock.clone();
            let gate = Arc::clone(&self.write_gate);
            let trace_id = trace_id.to_string();
            return tokio::spawn(async move {
                let mut reservation = reserve_managed_graph_request(
                    limiter.as_ref(),
                    &trace_id,
                    trace_id.len(),
                    true,
                    false,
                    false,
                )
                .await?;
                let (_operation, _gate) =
                    lock_managed_checkpoint(operation_lock, gate, &mut reservation).await?;
                let mut connection =
                    claw_memory::sqlite::ManagedWalConnection::bind(pool, vfs, reservation).await?;
                let outcome = match connection.parts() {
                    Ok((connection, _)) => {
                        Self::acknowledge_completed_transaction(connection, &trace_id).await
                    }
                    Err(error) => GraphTransactionOutcome::Uncertain(error),
                };
                settle_graph_transaction(connection, outcome).await
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("checkpoint ACK worker failed: {error}"))
            })?;
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            trace_id.len(),
            true,
            false,
            self.acknowledge_completed_inner(trace_id),
        )
        .await
    }

    async fn acknowledge_completed_inner(&self, trace_id: &str) -> Result<bool, ClawError> {
        let _operation = match &self.operation_lock {
            Some(lock) => Some(lock.shared().await?),
            None => None,
        };
        let _write_gate = self.write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::acknowledge_completed_transaction(&mut connection, trace_id)
            .await
            .into_result()
    }

    async fn acknowledge_completed_transaction(
        connection: &mut sqlx::SqliteConnection,
        trace_id: &str,
    ) -> GraphTransactionOutcome<bool> {
        let mut transaction = match connection.begin().await {
            Ok(transaction) => transaction,
            Err(error) => {
                return GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()));
            }
        };
        let result: Result<bool, ClawError> = async {
            let row: Option<(Vec<u8>,)> =
                sqlx::query_as("SELECT data FROM checkpoints WHERE trace_id = ?")
                    .bind(trace_id)
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((data,)) = row else {
                return Ok(false);
            };
            let checkpoint: AgentCheckpoint = serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if checkpoint.trace_id != trace_id {
                return Err(ClawError::Serialization(
                    "checkpoint trace identity mismatch".to_string(),
                ));
            }
            if checkpoint.phase != AgentCheckpointPhase::Completed {
                return Err(ClawError::Agent(format!(
                    "refusing to acknowledge non-terminal checkpoint {trace_id}"
                )));
            }
            sqlx::query("DELETE FROM checkpoints WHERE trace_id = ?")
                .bind(trace_id)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            Ok(true)
        }
        .await;
        let outcome = finish_graph_transaction(transaction, result).await;
        if matches!(&outcome, GraphTransactionOutcome::Committed(true)) {
            debug!(trace_id = %trace_id, "Completed checkpoint acknowledged");
        }
        outcome
    }

    /// Delete all checkpoints (for cleanup/testing).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` on failure.
    pub async fn clear_all(&self) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "clearing all managed checkpoints is unavailable".to_string(),
            ));
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            1024 * 1024,
            true,
            false,
            self.clear_all_inner(),
        )
        .await
    }

    async fn clear_all_inner(&self) -> Result<(), ClawError> {
        let _operation = match &self.operation_lock {
            Some(lock) => Some(lock.shared().await?),
            None => None,
        };
        let _write_gate = self.write_gate.lock().await;
        sqlx::query("DELETE FROM checkpoints")
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        info!("All checkpoints cleared");
        Ok(())
    }

    /// List all checkpoint trace_ids (for monitoring/debugging).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` on failure.
    pub async fn list(&self) -> Result<Vec<String>, ClawError> {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT trace_id FROM checkpoints ORDER BY updated_at DESC")
                .fetch_all(&self.pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;

        Ok(rows.into_iter().map(|(id,)| id).collect())
    }

    /// Load pending checkpoints newest-first for host-level recovery discovery.
    ///
    /// Hosts should filter by their trace namespace before presenting or
    /// resuming work; a checkpoint is never resumed merely because it exists.
    pub async fn list_pending(&self) -> Result<Vec<AgentCheckpoint>, ClawError> {
        let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT trace_id, data FROM checkpoints WHERE phase IS NULL OR phase != 'completed' ORDER BY updated_at DESC, rowid DESC LIMIT ?",
        )
        .bind(RECOVERY_DISCOVERY_LIMIT)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut checkpoints = Vec::with_capacity(rows.len());
        for (trace_id, data) in rows {
            match serde_json::from_slice::<AgentCheckpoint>(&data) {
                Ok(checkpoint) if checkpoint.phase != AgentCheckpointPhase::Completed => {
                    checkpoints.push(checkpoint);
                }
                Ok(_) => {}
                Err(error) => {
                    // Discovery remains available for unrelated requests. An
                    // explicit load of this trace still fails closed.
                    warn!(trace_id = %trace_id, "Skipping corrupt checkpoint during discovery: {error}");
                }
            }
        }
        Ok(checkpoints)
    }

    /// Find the newest recoverable request for an exact namespace/message pair.
    ///
    /// New rows use indexed message hashes. The bounded legacy fallback stops
    /// explicitly when it cannot prove whether an old request matches.
    pub(crate) async fn find_recovery_candidate(
        &self,
        trace_prefix: &str,
        user_message: &str,
    ) -> Result<Option<AgentCheckpoint>, ClawError> {
        let pattern = format!("{trace_prefix}*");
        let message_hash = user_message_hash(user_message);
        if let Some(checkpoint) = self
            .indexed_recovery_candidate(&pattern, &message_hash, user_message)
            .await?
        {
            return Ok(Some(checkpoint));
        }

        let (has_legacy,): (i64,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM checkpoints WHERE trace_id GLOB ? AND (phase IS NULL OR user_message_hash IS NULL))",
        ).bind(&pattern).fetch_one(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if has_legacy == 0 {
            return Ok(None);
        }
        // Prevent cooperative writers and collection from changing the legacy
        // set while a bounded page is inspected. Normal indexed requests do
        // not take this exclusive lock.
        let operation = match &self.operation_lock {
            Some(lock) => Some(Arc::new(lock.try_exclusive().await?.ok_or_else(|| {
                ClawError::Busy {
                    scope: "checkpoint_recovery".to_string(),
                    limit: 1,
                    active: 1,
                }
            })?)),
            None => None,
        };
        if let Some(checkpoint) = self
            .indexed_recovery_candidate(&pattern, &message_hash, user_message)
            .await?
        {
            return Ok(Some(checkpoint));
        }
        let mut cursor: Option<(String, String)> = None;
        let mut used = 0_usize;
        for index in 0..=16 {
            let metadata: Option<(i64, i64, i64, i64)> = if let Some((updated, trace)) = &cursor {
                sqlx::query_as("SELECT rowid, length(data), length(CAST(trace_id AS BLOB)), length(CAST(COALESCE(updated_at, '') AS BLOB)) FROM checkpoints WHERE trace_id GLOB ? AND (phase IS NULL OR user_message_hash IS NULL) AND (COALESCE(updated_at, '') < ? OR (COALESCE(updated_at, '') = ? AND trace_id > ?)) ORDER BY COALESCE(updated_at, '') DESC, trace_id ASC LIMIT 1")
                    .bind(&pattern).bind(updated).bind(updated).bind(trace).fetch_optional(&self.pool).await
            } else {
                sqlx::query_as("SELECT rowid, length(data), length(CAST(trace_id AS BLOB)), length(CAST(COALESCE(updated_at, '') AS BLOB)) FROM checkpoints WHERE trace_id GLOB ? AND (phase IS NULL OR user_message_hash IS NULL) ORDER BY COALESCE(updated_at, '') DESC, trace_id ASC LIMIT 1")
                    .bind(&pattern).fetch_optional(&self.pool).await
            }.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((rowid, data_len, trace_len, updated_len)) = metadata else {
                return Ok(None);
            };
            if index == 16 {
                return Err(ClawError::ResourceLimit(
                    "legacy checkpoint search exceeds 16 rows".to_string(),
                ));
            }
            if [data_len, trace_len, updated_len]
                .into_iter()
                .any(|length| !(0..=262_144).contains(&length))
            {
                return Err(ClawError::ResourceLimit(
                    "legacy checkpoint field exceeds 256 KiB".to_string(),
                ));
            }
            let size = usize::try_from(data_len + trace_len + updated_len).map_err(|_| {
                ClawError::Serialization("invalid legacy checkpoint size".to_string())
            })?;
            if size > (1024 * 1024_usize).saturating_sub(used) {
                return Err(ClawError::ResourceLimit(
                    "legacy checkpoint search exceeds 1 MiB".to_string(),
                ));
            }
            let (trace_id, data, updated_at): (String, Vec<u8>, String) = sqlx::query_as(
                "SELECT trace_id, data, COALESCE(updated_at, '') FROM checkpoints WHERE rowid = ?",
            )
            .bind(rowid)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            if data.len() != usize::try_from(data_len).unwrap_or(usize::MAX)
                || trace_id.len() != usize::try_from(trace_len).unwrap_or(usize::MAX)
                || updated_at.len() != usize::try_from(updated_len).unwrap_or(usize::MAX)
            {
                return Err(ClawError::Execution(
                    "legacy checkpoint changed during recovery lookup".to_string(),
                ));
            }
            let checkpoint: AgentCheckpoint = serde_json::from_slice(&data).map_err(|error| {
                ClawError::Serialization(format!(
                    "legacy checkpoint {trace_id} cannot be decoded: {error}"
                ))
            })?;
            if checkpoint.trace_id != trace_id {
                return Err(ClawError::Serialization(
                    "legacy checkpoint identity mismatch".to_string(),
                ));
            }
            let backfill = self
                .backfill_legacy_metadata(
                    &trace_id,
                    checkpoint.phase,
                    user_message_hash(&checkpoint.user_message),
                    operation.clone(),
                )
                .await;
            if let Err(error) = backfill {
                warn!(trace_id = %trace_id, "Could not index legacy checkpoint metadata: {error}");
            }
            if checkpoint.user_message == user_message {
                return Ok(Some(checkpoint));
            }
            used += size;
            cursor = Some((updated_at, trace_id));
        }
        Err(ClawError::ResourceLimit(
            "legacy checkpoint search exhausted".to_string(),
        ))
    }

    async fn backfill_legacy_metadata(
        &self,
        trace_id: &str,
        phase: AgentCheckpointPhase,
        message_hash: String,
        operation: Option<Arc<File>>,
    ) -> Result<(), ClawError> {
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let operation = operation.ok_or_else(|| {
                ClawError::Execution("managed checkpoint recovery lock is unavailable".to_string())
            })?;
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed checkpoint accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let gate = Arc::clone(&self.write_gate);
            let trace_id = trace_id.to_string();
            return tokio::spawn(async move {
                use claw_api::storage_budget::WalDatabase;
                use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};
                let _operation = operation;
                let demands = graph_storage_demands(trace_id.len().saturating_add(128), true, true);
                let storage = limiter.reserve_wal_write(WalWriteScope::Independent, &demands).await?;
                let reservation = ManagedWalReservation::new(storage, WalDatabase::Graph, None).await?;
                let _gate = gate.lock_owned().await;
                let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
                let result = match connection.parts() {
                    Ok((connection, _)) => sqlx::query("UPDATE checkpoints SET phase = ?, user_message_hash = ? WHERE trace_id = ? AND (phase IS NULL OR user_message_hash IS NULL)")
                        .bind(phase.storage_name()).bind(&message_hash).bind(&trace_id)
                        .execute(connection).await.map(|_| ()).map_err(|error| ClawError::Database(error.to_string())),
                    Err(error) => Err(error),
                };
                match result {
                    Ok(()) => connection.finish(ManagedWalOutcome::Committed).await,
                    Err(error) => Err(connection.discard(error).await),
                }
            }).await.map_err(|error| ClawError::Execution(format!("checkpoint backfill worker failed: {error}")))?;
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref), trace_id.len().saturating_add(128), true, true,
            async {
                sqlx::query("UPDATE checkpoints SET phase = ?, user_message_hash = ? WHERE trace_id = ? AND (phase IS NULL OR user_message_hash IS NULL)")
                    .bind(phase.storage_name()).bind(message_hash).bind(trace_id)
                    .execute(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
                Ok(())
            },
        ).await
    }

    async fn indexed_recovery_candidate(
        &self,
        pattern: &str,
        message_hash: &str,
        user_message: &str,
    ) -> Result<Option<AgentCheckpoint>, ClawError> {
        let metadata: Option<(i64, i64)> = sqlx::query_as(
            "SELECT rowid, length(data) FROM checkpoints WHERE trace_id GLOB ? AND user_message_hash = ? ORDER BY updated_at DESC, rowid DESC LIMIT 1",
        ).bind(pattern).bind(message_hash).fetch_optional(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((rowid, length)) = metadata else {
            return Ok(None);
        };
        if !(0..=262_144).contains(&length) {
            return Err(ClawError::ResourceLimit(
                "indexed checkpoint exceeds 256 KiB".to_string(),
            ));
        }
        let (data,): (Vec<u8>,) = sqlx::query_as("SELECT data FROM checkpoints WHERE rowid = ?")
            .bind(rowid)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if data.len() != usize::try_from(length).unwrap_or(usize::MAX) {
            return Err(ClawError::Execution(
                "indexed checkpoint changed during recovery lookup".to_string(),
            ));
        }
        let checkpoint: AgentCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if checkpoint.user_message != user_message {
            return Err(ClawError::Agent(
                "checkpoint message hash collision detected".to_string(),
            ));
        }
        Ok(Some(checkpoint))
    }

    /// Get the number of stored checkpoints.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` on failure.
    pub async fn count(&self) -> Result<usize, ClawError> {
        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM checkpoints")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        usize::try_from(row.0).map_err(|_| ClawError::Database("invalid count".to_string()))
    }
}

pub(crate) fn database_path_from_url(database_url: &str) -> Option<PathBuf> {
    if !database_url.starts_with("sqlite:") {
        return None;
    }
    let options = SqliteConnectOptions::from_str(database_url).ok()?;
    let database = database_url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    if database.split('?').next() == Some(":memory:")
        || database.split_once('?').is_some_and(|(_, query)| {
            query.split('&').any(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                ascii_url_value_is(key, b"mode") && ascii_url_value_is(value, b"memory")
            })
        })
    {
        return None;
    }
    let path = options.get_filename();
    (!path.as_os_str().is_empty()).then(|| path.to_path_buf())
}

fn ascii_url_value_is(encoded: &str, expected: &[u8]) -> bool {
    let mut bytes = encoded.bytes();
    for expected in expected {
        let Some(byte) = bytes.next() else {
            return false;
        };
        let byte = if byte == b'%' {
            let Some(high) = bytes.next().and_then(|byte| (byte as char).to_digit(16)) else {
                return false;
            };
            let Some(low) = bytes.next().and_then(|byte| (byte as char).to_digit(16)) else {
                return false;
            };
            ((high << 4) | low) as u8
        } else if byte == b'+' {
            b' '
        } else {
            byte
        };
        if byte != *expected {
            return false;
        }
    }
    bytes.next().is_none()
}

#[cfg(windows)]
async fn wait_for_windows_file_release(path: &Path) {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;

    const ATTEMPTS: usize = 100;
    for attempt in 0..ATTEMPTS {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
        {
            Ok(file) => {
                drop(file);
                return;
            }
            Err(_) if attempt + 1 < ATTEMPTS => {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Err(error) => {
                warn!(
                    path = %path.display(),
                    %error,
                    "checkpoint pool did not release the database before the close deadline"
                );
            }
        }
    }
}

/// SQLite implementation for node-level durable graph execution.
///
/// It intentionally uses a two-connection pool and bounded per-run history so
/// it remains appropriate for flash-backed embedded devices.
pub struct SqliteCheckpointStore {
    pool: SqlitePool,
    max_steps: u64,
    write_gate: Arc<Mutex<()>>,
    operation_lock: Option<FileLock>,
    execution_lock: Option<FileLock>,
    lifecycle_guard: Mutex<Option<Arc<File>>>,
    database_identity: Option<String>,
    storage_limiter: OnceLock<Arc<dyn claw_api::storage_budget::StorageLimiter>>,
    wal_vfs: OnceLock<claw_memory::sqlite_vfs::WalVfsDatabase>,
    managed_wal_transaction_growth_bytes: Option<u64>,
}

/// A bounded page of graph identities belonging to one durable request.
pub(crate) struct OwnedGraphPage {
    pub checkpoints: Vec<GraphCheckpoint>,
    pub next_run_id: Option<String>,
}

type ManagedGraphInitialization<'vfs, 'limiter> = (
    &'vfs claw_memory::sqlite_vfs::WalVfsDatabase,
    &'limiter Arc<dyn claw_api::storage_budget::StorageLimiter>,
    u64,
);

impl SqliteCheckpointStore {
    pub(crate) async fn owned_graph_page(
        &self,
        owner: &GraphOwner,
        cursor: Option<&str>,
        max_bytes: usize,
    ) -> Result<OwnedGraphPage, ClawError> {
        let cursor = cursor.unwrap_or_default();
        if cursor.len() > 256 || max_bytes == 0 || max_bytes > 256 * 1024 {
            return Err(ClawError::Config(
                "invalid graph diagnostic page limits".into(),
            ));
        }
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut transaction = connection
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let rows: Vec<(String, i64)> = sqlx::query_as("SELECT run_id, length(data) FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ? AND run_id > ? ORDER BY run_id LIMIT 33")
            .bind(&owner.namespace).bind(&owner.trace_id).bind(cursor).fetch_all(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
        let mut checkpoints = Vec::new();
        let mut bytes = 0;
        let mut next_run_id = None;
        for (run_id, length) in rows {
            let length = usize::try_from(length)
                .map_err(|_| ClawError::Serialization("invalid graph diagnostic length".into()))?;
            if length > 256 * 1024 {
                return Err(ClawError::ResourceLimit(
                    "graph diagnostic item exceeds its byte limit".into(),
                ));
            }
            if checkpoints.len() == 32 || length > max_bytes.saturating_sub(bytes) {
                if checkpoints.is_empty() {
                    return Err(ClawError::ResourceLimit(
                        "graph diagnostic item does not fit its page".into(),
                    ));
                }
                next_run_id = checkpoints
                    .last()
                    .map(|checkpoint: &GraphCheckpoint| checkpoint.run_id.clone());
                break;
            }
            let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
                .bind(&run_id)
                .fetch_one(&mut *transaction)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            let checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if checkpoint.owner.as_ref() != Some(owner) || checkpoint.run_id != run_id {
                return Err(ClawError::PermissionDenied(
                    "graph diagnostic owner mismatch".into(),
                ));
            }
            bytes += data.len();
            checkpoints.push(checkpoint);
        }
        transaction
            .commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(OwnedGraphPage {
            checkpoints,
            next_run_id,
        })
    }
    pub async fn new(database_url: &str) -> Result<Self, ClawError> {
        let database_path = database_path_from_url(database_url);
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::open_with_options(options, database_path, None).await
    }

    async fn open_with_options(
        mut options: SqliteConnectOptions,
        database_path: Option<PathBuf>,
        max_bytes: Option<u64>,
    ) -> Result<Self, ClawError> {
        let operation_lock = database_path
            .as_ref()
            .map(|path| FileLock::for_database(path, LockKind::Operations))
            .transpose()?;
        let lifecycle_guard = match &database_path {
            Some(path) => Some(Arc::new(
                FileLock::for_database(path, LockKind::Lifecycle)?
                    .shared()
                    .await?,
            )),
            None => None,
        };
        if let Some(guard) = &lifecycle_guard {
            options = claw_memory::sqlite::with_sqlite_lifetime_guard(
                options,
                "__claw_database_lifetime",
                Arc::clone(guard),
            );
        }
        let mut pool_options = SqlitePoolOptions::new().max_connections(2);
        if let Some(max_bytes) = max_bytes {
            pool_options = pool_options.after_connect(move |connection, _| {
                Box::pin(claw_memory::sqlite::enforce_database_page_limit(
                    connection, max_bytes,
                ))
            });
        }
        let pool = pool_options
            .connect_with(options)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::initialize(pool, database_path, operation_lock, lifecycle_guard, None).await
    }

    /// Attach the graph store to the checkpoint manager's bounded pool.
    pub(crate) async fn from_shared_pool(
        pool: SqlitePool,
        graph_path: &std::path::Path,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        wal_vfs: Option<claw_memory::sqlite_vfs::WalVfsDatabase>,
    ) -> Result<Self, ClawError> {
        use claw_api::storage_budget::{StorageClass, StorageDemand};
        limits.validate().map_err(ClawError::Config)?;
        if pool.options().get_max_connections() > 2 {
            return Err(ClawError::Config(
                "shared graph pool must have at most two connections".to_string(),
            ));
        }
        let actual = std::fs::canonicalize(pool.connect_options().get_filename())
            .map_err(|error| ClawError::Io(format!("resolve shared graph database: {error}")))?;
        let expected = std::fs::canonicalize(graph_path)
            .map_err(|error| ClawError::Io(format!("resolve graph database: {error}")))?;
        if actual != expected {
            return Err(ClawError::Config(
                "shared graph pool points to a different database".to_string(),
            ));
        }
        let mut reservation = if wal_vfs.is_none() {
            Some(
                limiter
                    .reserve(&[
                        StorageDemand {
                            class: StorageClass::GraphDatabase,
                            bytes: 1024 * 1024,
                        },
                        StorageDemand {
                            class: StorageClass::GraphWal,
                            bytes: 1024 * 1024,
                        },
                    ])
                    .await?,
            )
        } else {
            None
        };
        let mut connection = pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        claw_memory::sqlite::enforce_database_page_limit(&mut connection, limits.graph_db_bytes)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        drop(connection);
        let operation_lock = Some(FileLock::for_database(graph_path, LockKind::Operations)?);
        match Self::initialize(
            pool,
            Some(graph_path.to_path_buf()),
            operation_lock,
            None,
            wal_vfs
                .as_ref()
                .map(|vfs| (vfs, &limiter, limits.wal_transaction_growth_bytes)),
        )
        .await
        {
            Ok(store) => {
                store.bind_storage_limiter(limiter)?;
                if let Some(wal_vfs) = wal_vfs {
                    store.wal_vfs.set(wal_vfs).map_err(|_| {
                        ClawError::Execution("graph WAL VFS is already bound".to_string())
                    })?;
                }
                if let Some(reservation) = reservation.as_mut()
                    && let Err(error) =
                        claw_api::storage_budget::commit_storage_reservation(reservation.as_mut())
                            .await
                {
                    store.close().await;
                    return Err(error);
                }
                Ok(store)
            }
            Err(error) => {
                if let Some(reservation) = reservation.as_mut() {
                    reservation.release().await?;
                }
                Err(error)
            }
        }
    }

    async fn initialize(
        pool: SqlitePool,
        database_path: Option<PathBuf>,
        operation_lock: Option<FileLock>,
        lifecycle_guard: Option<Arc<File>>,
        managed: Option<ManagedGraphInitialization<'_, '_>>,
    ) -> Result<Self, ClawError> {
        let database_identity = database_path
            .as_ref()
            .map(|path| {
                let canonical = std::fs::canonicalize(path).map_err(|error| {
                    ClawError::Io(format!(
                        "resolve graph database {}: {error}",
                        path.display()
                    ))
                })?;
                canonical
                    .to_str()
                    .map(str::to_string)
                    .ok_or_else(|| ClawError::Io("graph database path is not UTF-8".to_string()))
            })
            .transpose();
        let database_identity = match database_identity {
            Ok(identity) => identity,
            Err(error) => {
                pool.close().await;
                return Err(error);
            }
        };
        let initialization: Result<(), ClawError> = async {
            for statement in [
                "PRAGMA journal_mode=WAL",
                "PRAGMA synchronous=FULL",
                "PRAGMA busy_timeout=5000",
                "PRAGMA foreign_keys=ON",
            ] {
                sqlx::query(sqlx::AssertSqlSafe(statement))
                    .execute(&pool)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
            for statement in [
                "CREATE TABLE IF NOT EXISTS graph_runs (run_id TEXT PRIMARY KEY, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)",
                "CREATE TABLE IF NOT EXISTS graph_steps (run_id TEXT NOT NULL, sequence INTEGER NOT NULL, data BLOB NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (run_id, sequence))",
                "CREATE TABLE IF NOT EXISTS tool_actions (run_id TEXT NOT NULL, action_id TEXT NOT NULL, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (run_id, action_id))",
            ] {
                if let Some((vfs, limiter, transaction_growth_bytes)) = managed {
                    claw_memory::sqlite::execute_managed_schema_statement(
                        pool.clone(), vfs.clone(), Arc::clone(limiter),
                        claw_api::storage_budget::WalDatabase::Graph, transaction_growth_bytes, statement,
                    ).await?;
                } else {
                    sqlx::query(sqlx::AssertSqlSafe(statement))
                        .execute(&pool)
                        .await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                }
            }
            if let Some((vfs, limiter, transaction_growth_bytes)) = managed {
                use claw_memory::sqlite::{ManagedSchemaBegin, ManagedSchemaStep};
                claw_memory::sqlite::execute_managed_schema_transaction(
                    pool.clone(), vfs.clone(), Arc::clone(limiter),
                    claw_api::storage_budget::WalDatabase::Graph, transaction_growth_bytes,
                    ManagedSchemaBegin::Immediate,
                    vec![
                        ManagedSchemaStep::AddColumnIfMissing {
                            table: "graph_runs", column: "owner_namespace",
                            statement: "ALTER TABLE graph_runs ADD COLUMN owner_namespace TEXT",
                        },
                        ManagedSchemaStep::AddColumnIfMissing {
                            table: "graph_runs", column: "owner_trace_id",
                            statement: "ALTER TABLE graph_runs ADD COLUMN owner_trace_id TEXT",
                        },
                        ManagedSchemaStep::Statement("CREATE INDEX IF NOT EXISTS idx_graph_runs_owner ON graph_runs(owner_namespace, owner_trace_id)"),
                    ],
                ).await?;
            } else {
                let mut connection = pool.acquire().await.map_err(|error| ClawError::Database(error.to_string()))?;
                let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.map_err(|error| ClawError::Database(error.to_string()))?;
                let columns: Vec<(String,)> = sqlx::query_as("SELECT name FROM pragma_table_info('graph_runs')")
                    .fetch_all(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                if !columns.iter().any(|(name,)| name == "owner_namespace") {
                    sqlx::query("ALTER TABLE graph_runs ADD COLUMN owner_namespace TEXT")
                        .execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                }
                if !columns.iter().any(|(name,)| name == "owner_trace_id") {
                    sqlx::query("ALTER TABLE graph_runs ADD COLUMN owner_trace_id TEXT")
                        .execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                }
                sqlx::query("CREATE INDEX IF NOT EXISTS idx_graph_runs_owner ON graph_runs(owner_namespace, owner_trace_id)")
                    .execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                transaction.commit().await.map_err(|error| ClawError::Database(error.to_string()))?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = initialization {
            pool.close().await;
            return Err(error);
        }
        let execution_lock = database_path
            .as_ref()
            .map(|path| FileLock::for_database(path, LockKind::Execution))
            .transpose();
        let execution_lock = match execution_lock {
            Ok(lock) => lock,
            Err(error) => {
                pool.close().await;
                return Err(error);
            }
        };
        Ok(Self {
            pool,
            max_steps: 64,
            write_gate: Arc::new(Mutex::new(())),
            operation_lock,
            execution_lock,
            lifecycle_guard: Mutex::new(lifecycle_guard),
            database_identity,
            storage_limiter: OnceLock::new(),
            wal_vfs: OnceLock::new(),
            managed_wal_transaction_growth_bytes: managed.map(|(_, _, bytes)| bytes),
        })
    }

    pub(crate) fn bind_storage_limiter(
        &self,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    ) -> Result<(), ClawError> {
        self.storage_limiter
            .set(limiter)
            .map_err(|_| ClawError::Execution("graph storage limiter is already bound".to_string()))
    }

    #[must_use]
    pub fn with_max_steps(mut self, max_steps: u64) -> Self {
        self.max_steps = max_steps.max(1);
        self
    }

    /// Close every graph-store connection before replacing its database.
    pub async fn close(&self) {
        let _write_gate = self.write_gate.lock().await;
        self.pool.close().await;
        self.pool.set_connect_options(SqliteConnectOptions::new());
        self.lifecycle_guard.lock().await.take();
    }

    pub(crate) async fn try_collection_lock(&self) -> Result<Option<File>, ClawError> {
        match &self.operation_lock {
            Some(lock) => lock.try_exclusive().await,
            None => Err(ClawError::Execution(
                "graph collection requires a file-backed operation lock".to_string(),
            )),
        }
    }

    /// Scan at most one bounded page of durable actions. The caller must hold
    /// the cross-process operation lock until startup quarantine is installed.
    pub(crate) async fn pending_action_page(
        &self,
        after: Option<(&str, &str)>,
        max_rows: usize,
        max_bytes: usize,
    ) -> Result<PendingActionPage, ClawError> {
        let max_rows = max_rows.min(16);
        let max_bytes = max_bytes.min(1024 * 1024);
        if max_rows == 0 || max_bytes == 0 {
            return Err(ClawError::Config(
                "pending action page limits must be positive".to_string(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut cursor =
            after.map(|(run_id, action_id)| (run_id.to_string(), action_id.to_string()));
        let mut records = Vec::new();
        let mut bytes = 0_usize;
        let mut scanned = 0_usize;
        let mut has_more = false;
        while scanned < max_rows {
            let metadata: Option<(i64, i64, i64)> = if let Some((run_id, action_id)) = &cursor {
                sqlx::query_as("SELECT length(CAST(run_id AS BLOB)), length(CAST(action_id AS BLOB)), length(data) FROM tool_actions WHERE (run_id, action_id) > (?, ?) ORDER BY run_id, action_id LIMIT 1")
                    .bind(run_id).bind(action_id).fetch_optional(&mut *tx).await
            } else {
                sqlx::query_as("SELECT length(CAST(run_id AS BLOB)), length(CAST(action_id AS BLOB)), length(data) FROM tool_actions ORDER BY run_id, action_id LIMIT 1")
                    .fetch_optional(&mut *tx).await
            }.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((run_len, action_len, data_len)) = metadata else {
                break;
            };
            if [run_len, action_len, data_len]
                .into_iter()
                .any(|length| !(0..=262_144).contains(&length))
            {
                return Err(ClawError::ResourceLimit(
                    "pending action contains a field over 256 KiB".to_string(),
                ));
            }
            let action_bytes = usize::try_from(run_len + action_len + data_len)
                .map_err(|_| ClawError::Serialization("invalid pending action size".to_string()))?;
            if action_bytes > max_bytes.saturating_sub(bytes) {
                if scanned == 0 {
                    return Err(ClawError::ResourceLimit(
                        "pending action exceeds page byte limit".to_string(),
                    ));
                }
                has_more = true;
                break;
            }
            let (run_id, action_id, data): (String, String, Vec<u8>) = if let Some((run_id, action_id)) = &cursor {
                sqlx::query_as("SELECT run_id, action_id, data FROM tool_actions WHERE (run_id, action_id) > (?, ?) ORDER BY run_id, action_id LIMIT 1")
                    .bind(run_id).bind(action_id).fetch_one(&mut *tx).await
            } else {
                sqlx::query_as("SELECT run_id, action_id, data FROM tool_actions ORDER BY run_id, action_id LIMIT 1")
                    .fetch_one(&mut *tx).await
            }.map_err(|error| ClawError::Database(error.to_string()))?;
            let graph_length: Option<(i64,)> =
                sqlx::query_as("SELECT length(data) FROM graph_runs WHERE run_id = ?")
                    .bind(&run_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let (graph_length,) = graph_length.ok_or_else(|| {
                ClawError::Execution(format!("action graph '{run_id}' is missing"))
            })?;
            let graph_length = usize::try_from(graph_length)
                .map_err(|_| ClawError::Serialization("invalid graph size".to_string()))?;
            if graph_length > 256 * 1024 {
                return Err(ClawError::ResourceLimit(
                    "pending action graph exceeds 256 KiB".to_string(),
                ));
            }
            let item_bytes = action_bytes.saturating_add(graph_length);
            if item_bytes > max_bytes.saturating_sub(bytes) {
                if scanned == 0 {
                    return Err(ClawError::ResourceLimit(
                        "pending action and graph exceed page byte limit".to_string(),
                    ));
                }
                has_more = true;
                break;
            }
            let (graph_data,): (Vec<u8>,) =
                sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
                    .bind(&run_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let graph: GraphCheckpoint = serde_json::from_slice(&graph_data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            let action: ToolActionRecord = serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if graph.run_id != run_id
                || action.run_id != run_id
                || action.action_id != action_id
                || graph.state.action.id != action_id
            {
                return Err(ClawError::Serialization(
                    "pending action identity does not match its graph".to_string(),
                ));
            }
            if matches!(
                action.phase,
                ToolActionPhase::Prepared | ToolActionPhase::Uncertain
            ) || !graph.status.is_terminal()
            {
                records.push((graph, action));
            }
            bytes += item_bytes;
            scanned += 1;
            cursor = Some((run_id, action_id));
        }
        if scanned == max_rows
            && !has_more
            && let Some((run_id, action_id)) = &cursor
        {
            let (more,): (i64,) = sqlx::query_as(
                "SELECT EXISTS(SELECT 1 FROM tool_actions WHERE (run_id, action_id) > (?, ?))",
            )
            .bind(run_id)
            .bind(action_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            has_more = more != 0;
        }
        tx.commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(PendingActionPage {
            records,
            next_cursor: cursor,
            has_more,
        })
    }

    pub(crate) fn database_identity(&self) -> Result<&str, ClawError> {
        self.database_identity.as_deref().ok_or_else(|| {
            ClawError::Execution("runtime retention requires a file-backed graph store".to_string())
        })
    }

    pub(crate) async fn has_pending_agent_checkpoint(
        &self,
        trace_id: &str,
        budget: &mut CollectionBudget,
    ) -> Result<bool, ClawError> {
        let length: Option<(i64,)> =
            sqlx::query_as("SELECT length(data) FROM checkpoints WHERE trace_id = ?")
                .bind(trace_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((length,)) = length else {
            return Ok(false);
        };
        let length = usize::try_from(length)
            .map_err(|_| ClawError::Serialization("invalid agent checkpoint size".to_string()))?;
        if length > 256 * 1024 || !budget.consume_bytes(length) {
            tracing::warn!(trace_id, "retaining oversized or deferred agent checkpoint");
            return Ok(true);
        }
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("SELECT data FROM checkpoints WHERE trace_id = ?")
                .bind(trace_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((data,)) = row else {
            return Err(ClawError::Execution(
                "agent checkpoint changed during collection".to_string(),
            ));
        };
        let checkpoint: AgentCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if checkpoint.trace_id != trace_id {
            return Err(ClawError::Execution(
                "agent checkpoint trace mismatch".to_string(),
            ));
        }
        Ok(checkpoint.phase != AgentCheckpointPhase::Completed)
    }

    /// Return one indexed owned graph without loading an unbounded ID or blob.
    pub(crate) async fn next_owned_run(
        &self,
        owner: &GraphOwner,
        budget: &mut CollectionBudget,
    ) -> Result<Option<String>, ClawError> {
        let lengths: Option<(i64, i64)> = sqlx::query_as("SELECT length(CAST(run_id AS BLOB)), length(data) FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ? ORDER BY run_id LIMIT 1")
            .bind(&owner.namespace).bind(&owner.trace_id).fetch_optional(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((id_length, data_length)) = lengths else {
            return Ok(None);
        };
        if !(0..=262_144).contains(&id_length) || !(0..=262_144).contains(&data_length) {
            return Err(ClawError::ResourceLimit(
                "owned graph contains a field over 256 KiB".to_string(),
            ));
        }
        let bytes = usize::try_from(id_length + data_length)
            .map_err(|_| ClawError::Serialization("invalid owned graph size".to_string()))?;
        if !budget.consume_bytes(bytes) {
            return Err(ClawError::ResourceLimit(
                "graph collection batch byte limit reached".to_string(),
            ));
        }
        let (run_id, data): (String, Vec<u8>) = sqlx::query_as("SELECT run_id, data FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ? ORDER BY run_id LIMIT 1")
            .bind(&owner.namespace).bind(&owner.trace_id).fetch_one(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if checkpoint.run_id != run_id
            || checkpoint.owner.as_ref() != Some(owner)
            || checkpoint.collected
        {
            return Err(ClawError::Execution(format!(
                "graph '{run_id}' has invalid ownership or an unexpected collection marker"
            )));
        }
        Ok(Some(run_id))
    }

    pub(crate) async fn has_owned_runs(&self, owner: &GraphOwner) -> Result<bool, ClawError> {
        let (exists,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ?)")
            .bind(&owner.namespace).bind(&owner.trace_id).fetch_one(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(exists != 0)
    }

    pub(crate) async fn verify_owned_runs_exact(
        &self,
        owner: &GraphOwner,
        run_ids: &[String],
    ) -> Result<(), ClawError> {
        if run_ids.len() > 16 || run_ids.iter().any(|id| id.len() > 262_144) {
            return Err(ClawError::ResourceLimit(
                "legacy prepared graph list exceeds the collection limit".to_string(),
            ));
        }
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM (SELECT 1 FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ? LIMIT 17)")
            .bind(&owner.namespace).bind(&owner.trace_id).fetch_one(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if usize::try_from(count).ok() != Some(run_ids.len()) {
            return Err(ClawError::Execution(
                "prepared graph list no longer matches the owned runs".to_string(),
            ));
        }
        for id in run_ids {
            let (exists,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM graph_runs WHERE run_id = ? AND owner_namespace = ? AND owner_trace_id = ?)")
                .bind(id).bind(&owner.namespace).bind(&owner.trace_id).fetch_one(&self.pool).await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            if exists == 0 {
                return Err(ClawError::Execution(format!(
                    "prepared graph '{id}' is missing or has mismatched ownership"
                )));
            }
        }
        Ok(())
    }

    /// Validate one graph, then remove at most the remaining batch allowance.
    /// The collected marker and each deletion commit together, so a restart can
    /// continue from the records that still exist.
    pub(crate) async fn collect_owned_run_bounded(
        &self,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
    ) -> Result<bool, ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed graph collection without its locks is unavailable".to_string(),
            ));
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            1024 * 1024,
            true,
            false,
            self.collect_owned_run_bounded_inner(owner, run_id, budget),
        )
        .await
    }

    pub(crate) async fn collect_owned_run_bounded_guarded(
        &self,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
        guards: Arc<GraphCollectionGuards>,
    ) -> Result<bool, ClawError> {
        let Some(vfs) = self.wal_vfs.get().cloned() else {
            return self.collect_owned_run_bounded(owner, run_id, budget).await;
        };
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ClawError::Execution("managed graph collection accounting is unavailable".to_string())
        })?;
        let pool = self.pool.clone();
        let gate = Arc::clone(&self.write_gate);
        let transaction_growth_bytes = self.managed_wal_transaction_growth_bytes;
        let owner = owner.clone();
        let run_id = run_id.to_string();
        let mut worker_budget = *budget;
        let worker = tokio::spawn(async move {
            let _guards = guards;
            let result = async {
                if worker_budget.graphs == 0 {
                    return Ok(false);
                }
                let demand = managed_graph_collection_demands(transaction_growth_bytes)?;
                let guard = limiter
                    .reserve_wal_write(WalWriteScope::Independent, &demand)
                    .await?;
                let reservation = claw_memory::sqlite::ManagedWalReservation::new(
                    guard,
                    claw_api::storage_budget::WalDatabase::Graph,
                    None,
                )
                .await?;
                worker_budget.graphs -= 1;
                let _gate = gate.lock_owned().await;
                let mut connection =
                    claw_memory::sqlite::ManagedWalConnection::bind(pool, vfs, reservation).await?;
                let outcome = match connection.parts() {
                    Ok((connection, _)) => {
                        Self::collect_owned_run_transaction(
                            connection,
                            &owner,
                            &run_id,
                            &mut worker_budget,
                        )
                        .await
                    }
                    Err(error) => GraphTransactionOutcome::Uncertain(error),
                };
                match outcome {
                    GraphTransactionOutcome::Committed(value) => {
                        connection
                            .finish(claw_memory::sqlite::ManagedWalOutcome::Committed)
                            .await?;
                        Ok(value)
                    }
                    GraphTransactionOutcome::RolledBack(result) => {
                        connection
                            .finish(claw_memory::sqlite::ManagedWalOutcome::RolledBack)
                            .await?;
                        result
                    }
                    GraphTransactionOutcome::Uncertain(error) => {
                        Err(connection.discard(error).await)
                    }
                }
            }
            .await;
            (worker_budget, result)
        });
        let (finished_budget, result) = worker.await.map_err(|error| {
            ClawError::Execution(format!("graph collection worker failed: {error}"))
        })?;
        *budget = finished_budget;
        result
    }

    async fn collect_owned_run_bounded_inner(
        &self,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
    ) -> Result<bool, ClawError> {
        if budget.graphs == 0 {
            return Ok(false);
        }
        budget.graphs -= 1;
        let _write_gate = self.write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::collect_owned_run_transaction(&mut connection, owner, run_id, budget)
            .await
            .into_result()
    }

    async fn collect_owned_run_transaction(
        connection: &mut sqlx::SqliteConnection,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
    ) -> GraphTransactionOutcome<bool> {
        let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()));
            }
        };
        let result: Result<(bool, bool), ClawError> = async {
        let length: Option<(i64,)> = sqlx::query_as("SELECT length(data) FROM graph_runs WHERE run_id = ? AND owner_namespace = ? AND owner_trace_id = ?")
            .bind(run_id).bind(&owner.namespace).bind(&owner.trace_id).fetch_optional(&mut *tx).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let (length,) = length.ok_or_else(|| {
            ClawError::Execution(format!(
                "prepared graph '{run_id}' is missing or has mismatched ownership"
            ))
        })?;
        let length = usize::try_from(length)
            .map_err(|_| ClawError::Serialization("invalid graph size".to_string()))?;
        if length > 262_144 {
            return Err(ClawError::ResourceLimit(
                "graph checkpoint exceeds 256 KiB".to_string(),
            ));
        }
        if !budget.consume_bytes(length) {
            return Ok((false, false));
        }
        let (data,): (Vec<u8>,) = sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
            .bind(run_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if checkpoint.run_id != run_id
            || checkpoint.owner.as_ref() != Some(owner)
            || !matches!(checkpoint.status, RunStatus::Completed | RunStatus::Failed)
            || checkpoint.current_node != NodeId::Complete
            || checkpoint.interrupt.is_some()
        {
            return Err(ClawError::Execution(format!(
                "graph '{run_id}' is not a settled owned run"
            )));
        }
        if !checkpoint.collected {
            let actions: Vec<(i64, i64)> = sqlx::query_as("SELECT length(CAST(action_id AS BLOB)), length(data) FROM tool_actions WHERE run_id = ? LIMIT 2")
                .bind(run_id).fetch_all(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let [(action_id_length, action_length)] = actions.as_slice() else {
                return Err(ClawError::Execution(format!(
                    "graph '{run_id}' does not have exactly one action"
                )));
            };
            let step: Option<(i64, i64)> = sqlx::query_as("SELECT sequence, length(data) FROM graph_steps WHERE run_id = ? ORDER BY sequence DESC LIMIT 1")
                .bind(run_id).fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let (sequence, step_length) = step.ok_or_else(|| {
                ClawError::Execution(format!("graph '{run_id}' has no terminal step"))
            })?;
            if ![action_id_length, action_length, &step_length]
                .into_iter()
                .all(|length| (0..=262_144).contains(length))
            {
                return Err(ClawError::ResourceLimit(
                    "graph action or step field exceeds 256 KiB".to_string(),
                ));
            }
            let read_bytes = usize::try_from(*action_id_length + *action_length + step_length)
                .map_err(|_| ClawError::Serialization("invalid graph action size".to_string()))?;
            if !budget.consume_bytes(read_bytes) {
                return Ok((false, false));
            }
            let (action_id, action_data): (String, Vec<u8>) =
                sqlx::query_as("SELECT action_id, data FROM tool_actions WHERE run_id = ? LIMIT 1")
                    .bind(run_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let (step_data,): (Vec<u8>,) =
                sqlx::query_as("SELECT data FROM graph_steps WHERE run_id = ? AND sequence = ?")
                    .bind(run_id)
                    .bind(sequence)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let action: ToolActionRecord = serde_json::from_slice(&action_data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            let step: GraphStep = serde_json::from_slice(&step_data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if action_id != checkpoint.state.action.id
                || action.run_id != run_id
                || action.action_id != action_id
                || !graph_action_is_settled(checkpoint.status, &action)
                || sequence != i64::try_from(checkpoint.sequence).unwrap_or(i64::MAX)
                || step.run_id != run_id
                || step.sequence != checkpoint.sequence
                || step.action_id != action_id
                || step.node != NodeId::Complete
                || step.status != checkpoint.status
                || !step.committed
            {
                return Err(ClawError::Execution(format!(
                    "graph '{run_id}' has an incomplete or uncertain action"
                )));
            }
            checkpoint.collected = true;
            let marked = serde_json::to_vec(&checkpoint)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if marked.len() > 262_144 || !budget.consume_bytes(marked.len()) {
                return Ok((false, false));
            }
            sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
                .bind(marked)
                .bind(run_id)
                .execute(&mut *tx)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }

        loop {
            let step: Option<(i64, i64)> = sqlx::query_as("SELECT sequence, length(data) FROM graph_steps WHERE run_id = ? ORDER BY sequence LIMIT 1")
                .bind(run_id).fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((sequence, length)) = step else {
                break;
            };
            let length = usize::try_from(length)
                .map_err(|_| ClawError::Serialization("invalid graph step size".to_string()))?;
            if length > 262_144 {
                return Err(ClawError::ResourceLimit(
                    "graph step exceeds 256 KiB".to_string(),
                ));
            }
            if budget.steps == 0 || !budget.consume_bytes(length) {
                break;
            }
            budget.steps -= 1;
            sqlx::query("DELETE FROM graph_steps WHERE run_id = ? AND sequence = ?")
                .bind(run_id)
                .bind(sequence)
                .execute(&mut *tx)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
        let (steps_left,): (i64,) =
            sqlx::query_as("SELECT EXISTS(SELECT 1 FROM graph_steps WHERE run_id = ?)")
                .bind(run_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        if steps_left == 0 {
            let actions: Vec<(i64, i64)> = sqlx::query_as("SELECT length(CAST(action_id AS BLOB)), length(data) FROM tool_actions WHERE run_id = ? LIMIT 2")
                .bind(run_id).fetch_all(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if actions.len() > 1 {
                return Err(ClawError::Execution(format!(
                    "graph '{run_id}' has multiple actions"
                )));
            }
            if let Some((id_length, length)) = actions.first() {
                if !(0..=262_144).contains(id_length) || !(0..=262_144).contains(length) {
                    return Err(ClawError::ResourceLimit(
                        "graph action exceeds 256 KiB".to_string(),
                    ));
                }
                let length = usize::try_from(*id_length + *length)
                    .map_err(|_| ClawError::Serialization("invalid action size".to_string()))?;
                if budget.actions != 0 && budget.consume_bytes(length.saturating_mul(2)) {
                    let (action_id, data): (String, Vec<u8>) = sqlx::query_as(
                        "SELECT action_id, data FROM tool_actions WHERE run_id = ? LIMIT 1",
                    )
                    .bind(run_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                    let action: ToolActionRecord = serde_json::from_slice(&data)
                        .map_err(|error| ClawError::Serialization(error.to_string()))?;
                    if action.run_id != run_id
                        || action.action_id != checkpoint.state.action.id
                        || action_id != action.action_id
                        || !graph_action_is_settled(checkpoint.status, &action)
                    {
                        return Err(ClawError::Execution(format!(
                            "graph '{run_id}' has an incomplete or uncertain action"
                        )));
                    }
                    budget.actions -= 1;
                    sqlx::query("DELETE FROM tool_actions WHERE run_id = ? AND action_id = ?")
                        .bind(run_id)
                        .bind(action_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                }
            }
        }
        let (remaining,): (i64,) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM graph_steps WHERE run_id = ?) + (SELECT COUNT(*) FROM tool_actions WHERE run_id = ?)")
            .bind(run_id).bind(run_id).fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        Ok((remaining == 0, true))
        }.await;
        finish_collection_transaction(tx, result).await
    }

    /// Remove one already-collected marker. A missing marker is accepted only
    /// after the request ledger durably recorded the collected phase.
    pub(crate) async fn purge_collected_run_bounded(
        &self,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
    ) -> Result<bool, ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed graph collection without its locks is unavailable".to_string(),
            ));
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            256 * 1024,
            true,
            false,
            self.purge_collected_run_bounded_inner(owner, run_id, budget),
        )
        .await
    }

    pub(crate) async fn purge_collected_run_bounded_guarded(
        &self,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
        guards: Arc<GraphCollectionGuards>,
    ) -> Result<bool, ClawError> {
        let Some(vfs) = self.wal_vfs.get().cloned() else {
            return self
                .purge_collected_run_bounded(owner, run_id, budget)
                .await;
        };
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ClawError::Execution("managed graph collection accounting is unavailable".to_string())
        })?;
        let pool = self.pool.clone();
        let gate = Arc::clone(&self.write_gate);
        let transaction_growth_bytes = self.managed_wal_transaction_growth_bytes;
        let owner = owner.clone();
        let run_id = run_id.to_string();
        let mut worker_budget = *budget;
        let worker = tokio::spawn(async move {
            let _guards = guards;
            let result = async {
                if worker_budget.graphs == 0 {
                    return Ok(false);
                }
                let demand = managed_graph_collection_demands(transaction_growth_bytes)?;
                let guard = limiter
                    .reserve_wal_write(WalWriteScope::Independent, &demand)
                    .await?;
                let reservation = claw_memory::sqlite::ManagedWalReservation::new(
                    guard,
                    claw_api::storage_budget::WalDatabase::Graph,
                    None,
                )
                .await?;
                worker_budget.graphs -= 1;
                let _gate = gate.lock_owned().await;
                let mut connection =
                    claw_memory::sqlite::ManagedWalConnection::bind(pool, vfs, reservation).await?;
                let outcome = match connection.parts() {
                    Ok((connection, _)) => {
                        Self::purge_collected_run_transaction(
                            connection,
                            &owner,
                            &run_id,
                            &mut worker_budget,
                        )
                        .await
                    }
                    Err(error) => GraphTransactionOutcome::Uncertain(error),
                };
                match outcome {
                    GraphTransactionOutcome::Committed(value) => {
                        connection
                            .finish(claw_memory::sqlite::ManagedWalOutcome::Committed)
                            .await?;
                        Ok(value)
                    }
                    GraphTransactionOutcome::RolledBack(result) => {
                        connection
                            .finish(claw_memory::sqlite::ManagedWalOutcome::RolledBack)
                            .await?;
                        result
                    }
                    GraphTransactionOutcome::Uncertain(error) => {
                        Err(connection.discard(error).await)
                    }
                }
            }
            .await;
            (worker_budget, result)
        });
        let (finished_budget, result) = worker.await.map_err(|error| {
            ClawError::Execution(format!("graph collection worker failed: {error}"))
        })?;
        *budget = finished_budget;
        result
    }

    async fn purge_collected_run_bounded_inner(
        &self,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
    ) -> Result<bool, ClawError> {
        if budget.graphs == 0 {
            return Ok(false);
        }
        budget.graphs -= 1;
        let _write_gate = self.write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::purge_collected_run_transaction(&mut connection, owner, run_id, budget)
            .await
            .into_result()
    }

    async fn purge_collected_run_transaction(
        connection: &mut sqlx::SqliteConnection,
        owner: &GraphOwner,
        run_id: &str,
        budget: &mut CollectionBudget,
    ) -> GraphTransactionOutcome<bool> {
        let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()));
            }
        };
        let result: Result<(bool, bool), ClawError> = async {
        let length: Option<(i64,)> =
            sqlx::query_as("SELECT length(data) FROM graph_runs WHERE run_id = ?")
                .bind(run_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((length,)) = length else {
            return Ok((true, true));
        };
        let length = usize::try_from(length)
            .map_err(|_| ClawError::Serialization("invalid collected graph size".to_string()))?;
        if length > 262_144 {
            return Err(ClawError::ResourceLimit(
                "collected graph exceeds 256 KiB".to_string(),
            ));
        }
        if !budget.consume_bytes(length.saturating_mul(2)) {
            return Ok((false, false));
        }
        let (namespace, trace_id, data): (Option<String>, Option<String>, Vec<u8>) =
            sqlx::query_as(
                "SELECT owner_namespace, owner_trace_id, data FROM graph_runs WHERE run_id = ?",
            )
            .bind(run_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if namespace.as_deref() != Some(owner.namespace.as_str())
            || trace_id.as_deref() != Some(owner.trace_id.as_str())
            || checkpoint.run_id != run_id
            || checkpoint.owner.as_ref() != Some(owner)
            || !checkpoint.collected
        {
            return Err(ClawError::Execution(format!(
                "graph '{run_id}' is not the collected owned run"
            )));
        }
        let (remaining,): (i64,) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM graph_steps WHERE run_id = ?) + (SELECT COUNT(*) FROM tool_actions WHERE run_id = ?)")
            .bind(run_id).bind(run_id).fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if remaining != 0 {
            return Err(ClawError::Execution(format!(
                "collected graph '{run_id}' still has action or step records"
            )));
        }
        // Keep the collected owner until every media record has been retired.
        // Legacy graph databases may not have initialized media storage.
        let has_media_table: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'media_objects')")
            .fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if has_media_table {
            let has_media: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM media_objects WHERE run_id = ?)")
                .bind(run_id).fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if has_media {
                return Ok((false, false));
            }
        }
        sqlx::query("DELETE FROM graph_runs WHERE run_id = ?")
            .bind(run_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok((true, true))
        }.await;
        finish_collection_transaction(tx, result).await
    }

    #[cfg(test)]
    pub(crate) async fn collect_owned_runs(
        &self,
        owner: &GraphOwner,
        run_ids: &[String],
    ) -> Result<(), ClawError> {
        let _write_gate = self.write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut transaction = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let indexed: Vec<(String,)> = sqlx::query_as(
            "SELECT run_id FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ? ORDER BY run_id",
        ).bind(&owner.namespace).bind(&owner.trace_id).fetch_all(&mut *transaction).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let indexed: Vec<String> = indexed.into_iter().map(|(id,)| id).collect();
        if indexed != run_ids {
            return Err(ClawError::Execution(
                "prepared graph list no longer matches the owned runs".to_string(),
            ));
        }
        let mut checkpoints = Vec::with_capacity(run_ids.len());
        for run_id in run_ids {
            let row: Option<(Vec<u8>,)> =
                sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
                    .bind(run_id)
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let (data,) = row.ok_or_else(|| {
                ClawError::Execution(format!("prepared graph '{run_id}' is missing"))
            })?;
            let checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if checkpoint.run_id != *run_id
                || checkpoint.owner.as_ref() != Some(owner)
                || !matches!(checkpoint.status, RunStatus::Completed | RunStatus::Failed)
                || checkpoint.current_node != NodeId::Complete
                || checkpoint.interrupt.is_some()
            {
                return Err(ClawError::Execution(format!(
                    "graph '{run_id}' is not a settled owned run"
                )));
            }
            let actions: Vec<(String, Vec<u8>)> =
                sqlx::query_as("SELECT action_id, data FROM tool_actions WHERE run_id = ? LIMIT 2")
                    .bind(run_id)
                    .fetch_all(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            let steps: Vec<(i64, Vec<u8>)> = sqlx::query_as("SELECT sequence, data FROM graph_steps WHERE run_id = ? ORDER BY sequence DESC LIMIT 1")
                .bind(run_id).fetch_all(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if checkpoint.collected {
                if !actions.is_empty() || !steps.is_empty() {
                    return Err(ClawError::Execution(format!(
                        "collected graph '{run_id}' still has action or step records"
                    )));
                }
            } else {
                let [(action_id, data)] = actions.as_slice() else {
                    return Err(ClawError::Execution(format!(
                        "graph '{run_id}' does not have exactly one action"
                    )));
                };
                let action: ToolActionRecord = serde_json::from_slice(data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                let [(sequence, data)] = steps.as_slice() else {
                    return Err(ClawError::Execution(format!(
                        "graph '{run_id}' has no terminal step"
                    )));
                };
                let step: GraphStep = serde_json::from_slice(data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if action_id != &checkpoint.state.action.id
                    || action.run_id != *run_id
                    || action.action_id != *action_id
                    || !graph_action_is_settled(checkpoint.status, &action)
                    || *sequence != i64::try_from(checkpoint.sequence).unwrap_or(i64::MAX)
                    || step.run_id != *run_id
                    || step.sequence != checkpoint.sequence
                    || step.action_id != *action_id
                    || step.node != NodeId::Complete
                    || step.status != checkpoint.status
                    || !step.committed
                {
                    return Err(ClawError::Execution(format!(
                        "graph '{run_id}' has an incomplete or uncertain action"
                    )));
                }
            }
            checkpoints.push(checkpoint);
        }
        if checkpoints.iter().any(|checkpoint| checkpoint.collected)
            && checkpoints.iter().any(|checkpoint| !checkpoint.collected)
        {
            return Err(ClawError::Execution(
                "prepared graphs have inconsistent collection markers".to_string(),
            ));
        }
        for mut checkpoint in checkpoints {
            if !checkpoint.collected {
                checkpoint.collected = true;
                let data = serde_json::to_vec(&checkpoint)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
                    .bind(data)
                    .bind(&checkpoint.run_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                sqlx::query("DELETE FROM graph_steps WHERE run_id = ?")
                    .bind(&checkpoint.run_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                sqlx::query("DELETE FROM tool_actions WHERE run_id = ?")
                    .bind(&checkpoint.run_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
        }
        transaction
            .commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))
    }

    #[cfg(test)]
    pub(crate) async fn purge_collected_runs(
        &self,
        owner: &GraphOwner,
        run_ids: &[String],
    ) -> Result<(), ClawError> {
        let _write_gate = self.write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut transaction = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let indexed: Vec<(String,)> = sqlx::query_as(
            "SELECT run_id FROM graph_runs WHERE owner_namespace = ? AND owner_trace_id = ?",
        )
        .bind(&owner.namespace)
        .bind(&owner.trace_id)
        .fetch_all(&mut *transaction)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        if indexed.iter().any(|(id,)| !run_ids.contains(id)) {
            return Err(ClawError::Execution(
                "owned graph is not in the collected request list".to_string(),
            ));
        }
        for run_id in run_ids {
            let row: Option<(Vec<u8>,)> =
                sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
                    .bind(run_id)
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            if let Some((data,)) = row {
                let checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if checkpoint.run_id != *run_id
                    || checkpoint.owner.as_ref() != Some(owner)
                    || !checkpoint.collected
                {
                    return Err(ClawError::Execution(format!(
                        "graph '{run_id}' is not the collected owned run"
                    )));
                }
                let (remaining,): (i64,) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM graph_steps WHERE run_id = ?) + (SELECT COUNT(*) FROM tool_actions WHERE run_id = ?)")
                    .bind(run_id).bind(run_id).fetch_one(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                if remaining != 0 {
                    return Err(ClawError::Execution(format!(
                        "collected graph '{run_id}' still has action or step records"
                    )));
                }
                sqlx::query("DELETE FROM graph_runs WHERE run_id = ?")
                    .bind(run_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
        }
        transaction
            .commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))
    }

    fn cancel_graph_checkpoint(checkpoint: &mut GraphCheckpoint) -> Option<GraphStep> {
        if matches!(
            checkpoint.status,
            RunStatus::Completed | RunStatus::Cancelled
        ) {
            return None;
        }
        checkpoint.status = RunStatus::Cancelled;
        checkpoint.current_node = NodeId::Complete;
        checkpoint.interrupt = None;
        checkpoint.sequence += 1;
        checkpoint.updated_at = chrono::Utc::now();
        Some(GraphStep {
            run_id: checkpoint.run_id.clone(),
            sequence: checkpoint.sequence,
            node: checkpoint.current_node,
            status: checkpoint.status,
            action_id: checkpoint.state.action.id.clone(),
            idempotency_key: format!("{}:{}", checkpoint.run_id, checkpoint.state.action.id),
            committed: false,
            created_at: checkpoint.updated_at,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_managed_graph(
        pool: SqlitePool,
        vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        max_steps: u64,
        prepared: Option<&ToolActionRecord>,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
        observation: Option<&GraphWriteObservation>,
    ) -> Result<(), ClawError> {
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::LedgerReservation);
        }
        let owner = checkpoint.owner.as_ref().ok_or_else(|| {
            ClawError::Execution("managed graph owner is unavailable".to_string())
        })?;
        let prepared = Self::prepare_prepared_action(checkpoint, prepared)?;
        let previous = Self::prepare_previous_step(checkpoint, step, previous)?;
        let size = serde_json::to_vec(checkpoint)
            .and_then(|checkpoint| {
                serde_json::to_vec(step).map(|step| {
                    checkpoint
                        .len()
                        .saturating_add(step.len())
                        .saturating_add(prepared.as_ref().map_or(0, Vec::len))
                        .saturating_add(previous.as_ref().map_or(0, |(_, data)| data.len()))
                })
            })
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let independent = owner.thread_id == PROTECTIVE_STOP_THREAD_ID;
        let mut reservation = reserve_managed_graph_request(
            limiter.as_ref(),
            &owner.trace_id,
            size,
            checkpoint.status.is_terminal(),
            true,
            independent,
        )
        .await?;
        let (checkpoint_data, step_data) = match Self::prepare_graph_write(checkpoint, step) {
            Ok(data) => data,
            Err(error) => {
                reservation.finish_unbound()?;
                reservation.settle(ManagedWalOutcome::RolledBack).await?;
                return Err(error);
            }
        };
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::SqliteConnection);
        }
        let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
        let outcome = match connection.parts() {
            Ok((connection, _)) => {
                Self::save_graph_transaction(
                    connection,
                    checkpoint,
                    step,
                    max_steps,
                    checkpoint_data,
                    step_data,
                    prepared,
                    previous,
                    observation,
                )
                .await
            }
            Err(error) => GraphTransactionOutcome::Uncertain(error),
        };
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::WalSettlement);
        }
        settle_graph_transaction(connection, outcome).await
    }

    async fn save_locked(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        prepared: Option<&ToolActionRecord>,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() && checkpoint.owner.is_none() {
            return Err(ClawError::Execution(
                "managed graph writes without a request owner are unavailable".to_string(),
            ));
        }
        let prepared = Self::prepare_prepared_action(checkpoint, prepared)?;
        let previous = Self::prepare_previous_step(checkpoint, step, previous)?;
        let size = serde_json::to_vec(checkpoint)
            .and_then(|checkpoint| {
                serde_json::to_vec(step).map(|step| {
                    checkpoint
                        .len()
                        .saturating_add(step.len())
                        .saturating_add(prepared.as_ref().map_or(0, Vec::len))
                        .saturating_add(previous.as_ref().map_or(0, |(_, data)| data.len()))
                })
            })
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            size,
            checkpoint.status.is_terminal(),
            true,
            self.save_locked_inner(checkpoint, step, prepared, previous),
        )
        .await
    }

    fn prepare_graph_write(
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
    ) -> Result<(Vec<u8>, Vec<u8>), ClawError> {
        let checkpoint_data = serde_json::to_vec(checkpoint)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let step_data = serde_json::to_vec(step)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if checkpoint_data.len() > 256 * 1024
            || step_data.len() > 256 * 1024
            || checkpoint.run_id.len() > 256 * 1024
            || step.run_id.len() > 256 * 1024
        {
            return Err(ClawError::ResourceLimit(
                "graph storage field exceeds 256 KiB".to_string(),
            ));
        }
        if checkpoint.run_id != step.run_id {
            return Err(ClawError::Execution(
                "graph step run identity mismatch".to_string(),
            ));
        }
        if let Some(owner) = &checkpoint.owner {
            if owner.namespace.is_empty()
                || owner.thread_id.is_empty()
                || owner.request_id.is_empty()
                || owner.trace_id.is_empty()
            {
                return Err(ClawError::Execution(
                    "invalid graph request ownership".to_string(),
                ));
            }
            // Agent-owned runs carry the `agent:{trace}:tool:{action}` run identity and
            // tie the checkpoint thread to the owner trace. A runtime-initiated safety
            // action is independent of any session request; it keeps its own dispatcher
            // identity but is not subject to the agent run-owner format.
            let independent_safety = owner.thread_id == PROTECTIVE_STOP_THREAD_ID;
            if !independent_safety
                && (checkpoint.thread_id != owner.trace_id
                    || checkpoint.run_id
                        != format!(
                            "agent:{}:tool:{}",
                            owner.trace_id, checkpoint.state.action.id
                        ))
            {
                return Err(ClawError::Execution(
                    "invalid graph request ownership".to_string(),
                ));
            }
        }
        Ok((checkpoint_data, step_data))
    }

    fn prepare_prepared_action(
        checkpoint: &GraphCheckpoint,
        action: Option<&ToolActionRecord>,
    ) -> Result<Option<Vec<u8>>, ClawError> {
        let Some(action) = action else {
            return Ok(None);
        };
        if action.phase != ToolActionPhase::Prepared
            || action.output.is_some()
            || action.error.is_some()
            || action.result_metadata.is_some()
            || action.run_id != checkpoint.run_id
            || action.action_id != checkpoint.state.action.id
            || action.tool_name != checkpoint.state.action.name
            || checkpoint.collected
        {
            return Err(ClawError::Execution(
                "Prepared action does not match its original checkpoint".into(),
            ));
        }
        let data = serde_json::to_vec(action)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if data.len() > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "graph action field exceeds 256 KiB".into(),
            ));
        }
        Ok(Some(data))
    }

    fn prepare_previous_step(
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
    ) -> Result<Option<SerializedGraphStep>, ClawError> {
        let Some((previous, previous_step)) = previous else {
            return Ok(None);
        };
        let (_, data) = Self::prepare_graph_write(previous, previous_step)?;
        if previous.run_id != checkpoint.run_id
            || previous.thread_id != checkpoint.thread_id
            || previous.owner != checkpoint.owner
            || previous.graph_version != checkpoint.graph_version
            || !crate::graph::same_action(&previous.state.action, &checkpoint.state.action)
            || previous.state.goal != checkpoint.state.goal
            || previous.state.snapshot_fingerprint != checkpoint.state.snapshot_fingerprint
            || previous.state.confirmation_granted != checkpoint.state.confirmation_granted
            || previous.collected
            || previous.interrupt.is_some()
            || previous.current_node != NodeId::ExecuteTool
            || checkpoint.current_node != NodeId::ExecuteTool
            || previous.status != RunStatus::Running
            || checkpoint.status != RunStatus::Running
            || previous.sequence.checked_add(1) != Some(checkpoint.sequence)
            || previous_step.sequence != previous.sequence
            || step.sequence != checkpoint.sequence
            || previous_step.node != previous.current_node
            || step.node != checkpoint.current_node
            || previous_step.status != previous.status
            || step.status != checkpoint.status
            || previous_step.action_id != step.action_id
            || previous_step.idempotency_key != step.idempotency_key
            || previous_step.committed
            || step.committed
        {
            return Err(ClawError::Execution(
                "Prepared steps do not share their original execution boundary".into(),
            ));
        }
        Ok(Some((previous_step.clone(), data)))
    }

    async fn save_locked_inner(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        prepared: Option<Vec<u8>>,
        previous: Option<SerializedGraphStep>,
    ) -> Result<(), ClawError> {
        let (checkpoint_data, step_data) = Self::prepare_graph_write(checkpoint, step)?;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::save_graph_transaction(
            &mut connection,
            checkpoint,
            step,
            self.max_steps,
            checkpoint_data,
            step_data,
            prepared,
            previous,
            None,
        )
        .await
        .into_result()
    }

    #[allow(clippy::too_many_arguments)]
    async fn save_graph_transaction(
        connection: &mut sqlx::SqliteConnection,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        max_steps: u64,
        checkpoint_data: Vec<u8>,
        step_data: Vec<u8>,
        prepared: Option<Vec<u8>>,
        previous: Option<SerializedGraphStep>,
        observation: Option<&GraphWriteObservation>,
    ) -> GraphTransactionOutcome<()> {
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::SqliteBegin);
        }
        let mut transaction = match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()));
            }
        };
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::SqliteWrite);
        }
        let result: Result<(), ClawError> = async {
        let existing: Option<StoredGraphRow> = sqlx::query_as(
            "SELECT owner_namespace, owner_trace_id, data FROM graph_runs WHERE run_id = ?",
        )
        .bind(&checkpoint.run_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        if let Some((namespace, trace_id, data)) = existing {
            let stored: GraphCheckpoint = serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if stored.collected
                || stored.owner != checkpoint.owner
                || namespace.as_deref()
                    != stored.owner.as_ref().map(|owner| owner.namespace.as_str())
                || trace_id.as_deref() != stored.owner.as_ref().map(|owner| owner.trace_id.as_str())
            {
                return Err(ClawError::Execution(format!(
                    "graph ownership mismatch for run '{}'",
                    checkpoint.run_id
                )));
            }
        }
        sqlx::query("INSERT INTO graph_runs (run_id, data, owner_namespace, owner_trace_id, updated_at) VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP) ON CONFLICT(run_id) DO UPDATE SET data = excluded.data, updated_at = CURRENT_TIMESTAMP")
            .bind(&checkpoint.run_id)
            .bind(checkpoint_data)
            .bind(checkpoint.owner.as_ref().map(|owner| owner.namespace.as_str()))
            .bind(checkpoint.owner.as_ref().map(|owner| owner.trace_id.as_str()))
            .execute(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if let Some((previous, data)) = previous {
            sqlx::query("INSERT OR REPLACE INTO graph_steps (run_id, sequence, data, created_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
                .bind(&previous.run_id)
                .bind(i64::try_from(previous.sequence).unwrap_or(i64::MAX))
                .bind(data)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
        sqlx::query("INSERT OR REPLACE INTO graph_steps (run_id, sequence, data, created_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
            .bind(&step.run_id)
            .bind(i64::try_from(step.sequence).unwrap_or(i64::MAX))
            .bind(step_data)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        sqlx::query("DELETE FROM graph_steps WHERE run_id = ? AND sequence <= (SELECT COALESCE(MAX(sequence), 0) - ? FROM graph_steps WHERE run_id = ?)")
            .bind(&checkpoint.run_id)
            .bind(i64::try_from(max_steps).unwrap_or(i64::MAX))
            .bind(&checkpoint.run_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if let Some(data) = prepared {
            sqlx::query("INSERT OR REPLACE INTO tool_actions (run_id, action_id, data, updated_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
                .bind(&checkpoint.run_id)
                .bind(&checkpoint.state.action.id)
                .bind(data)
                .execute(&mut *transaction)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
        Ok(())
        }.await;
        if let Some(observation) = observation {
            observation.stage(if result.is_ok() {
                GraphWriteStage::SqliteCommit
            } else {
                GraphWriteStage::SqliteRollback
            });
        }
        finish_graph_transaction(transaction, result).await
    }

    async fn save_owned_action_transaction(
        connection: &mut sqlx::SqliteConnection,
        action: &ToolActionRecord,
        owner: Option<&GraphOwner>,
        data: Vec<u8>,
        observation: Option<&GraphWriteObservation>,
    ) -> GraphTransactionOutcome<()> {
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::SqliteBegin);
        }
        let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return GraphTransactionOutcome::Uncertain(ClawError::Database(error.to_string()));
            }
        };
        if let Some(observation) = observation {
            observation.stage(GraphWriteStage::SqliteWrite);
        }
        let result: Result<(), ClawError> = async {
            let lengths: Option<(Option<i64>, Option<i64>, i64)> = sqlx::query_as(
                "SELECT length(CAST(owner_namespace AS BLOB)), length(CAST(owner_trace_id AS BLOB)), length(CAST(data AS BLOB)) FROM graph_runs WHERE run_id = ?",
            )
            .bind(&action.run_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            let (namespace_len, trace_len, data_len) = lengths.ok_or_else(|| {
                ClawError::Execution("graph request ownership is unavailable".to_string())
            })?;
            if [namespace_len, trace_len, Some(data_len)]
                .into_iter()
                .flatten()
                .any(|length| !(0..=262_144).contains(&length))
            {
                return Err(ClawError::ResourceLimit(
                    "graph request ownership field exceeds 256 KiB".to_string(),
                ));
            }
            let row: Option<StoredGraphRow> = sqlx::query_as(
                "SELECT owner_namespace, owner_trace_id, data FROM graph_runs WHERE run_id = ?",
            )
            .bind(&action.run_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            let (namespace, trace_id, graph_data) = row.ok_or_else(|| {
                ClawError::Execution("graph request ownership is unavailable".to_string())
            })?;
            let graph: GraphCheckpoint = serde_json::from_slice(&graph_data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if graph.owner.as_ref() != owner
                || namespace.as_deref()
                    != graph.owner.as_ref().map(|value| value.namespace.as_str())
                || trace_id.as_deref()
                    != graph.owner.as_ref().map(|value| value.trace_id.as_str())
                || graph.run_id != action.run_id
                || graph.state.action.id != action.action_id
                || graph.collected
            {
                return Err(ClawError::Execution(
                    "graph request ownership does not match the action".to_string(),
                ));
            }
            if let Some(output) = &action.output {
                for content in &output.content {
                    match content {
                        claw_api::ToolContent::Binary { .. } => return Err(ClawError::Serialization(
                            "durable action output must contain host media references".into(),
                        )),
                        claw_api::ToolContent::Media { reference } => {
                            let owner = owner.ok_or_else(|| ClawError::PermissionDenied("media action has no original owner".into()))?;
                            let length = i64::try_from(reference.length).map_err(|_| ClawError::Serialization("invalid media length".into()))?;
                            let exists: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM media_objects WHERE id = ? AND mime_type = ? AND length = ? AND sha256 = ? AND namespace = ? AND thread_id = ? AND trace_id = ? AND pending_delete = 0)")
                                .bind(&reference.id).bind(&reference.mime_type).bind(length).bind(&reference.sha256)
                                .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.trace_id)
                                .fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
                            if exists == 0 { return Err(ClawError::PermissionDenied("action media is missing or does not belong to its original task".into())); }
                        }
                        _ => {}
                    }
                }
            }
            sqlx::query("INSERT OR REPLACE INTO tool_actions (run_id, action_id, data, updated_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
                .bind(&action.run_id)
                .bind(&action.action_id)
                .bind(data)
                .execute(&mut *tx)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            Ok(())
        }
        .await;
        if let Some(observation) = observation {
            observation.stage(if result.is_ok() {
                GraphWriteStage::SqliteCommit
            } else {
                GraphWriteStage::SqliteRollback
            });
        }
        finish_graph_transaction(tx, result).await
    }
    async fn save_with_prepared_action(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        prepared: Option<&ToolActionRecord>,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> Result<(), ClawError> {
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let guard = guard
                .filter(|guard| guard.permits_request_write(&checkpoint.run_id))
                .ok_or_else(|| {
                    ClawError::Execution("managed graph request work is unavailable".to_string())
                })?;
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed graph accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let gate = Arc::clone(&self.write_gate);
            let checkpoint = checkpoint.clone();
            let step = step.clone();
            let prepared = prepared.cloned();
            let previous = previous.map(|(checkpoint, step)| (checkpoint.clone(), step.clone()));
            let max_steps = self.max_steps;
            let operation_lock = self.operation_lock.clone();
            return tokio::spawn(async move {
                let observation = guard
                    .observe_write(Some(&checkpoint.state.action.id), Some(checkpoint.sequence));
                let _guard = guard;
                let _operation = graph_write_operation(operation_lock).await?;
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::GraphWriteLock);
                }
                let _gate = gate.lock_owned().await;
                Self::save_managed_graph(
                    pool,
                    vfs,
                    limiter,
                    &checkpoint,
                    &step,
                    max_steps,
                    prepared.as_ref(),
                    previous
                        .as_ref()
                        .map(|(checkpoint, step)| (checkpoint, step)),
                    observation.as_ref(),
                )
                .await
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("graph write worker failed: {error}"))
            })?;
        }
        let _operation = graph_write_operation(self.operation_lock.clone()).await?;
        let _write_gate = self.write_gate.lock().await;
        self.save_locked(checkpoint, step, prepared, previous).await
    }
}

#[async_trait]
impl CheckpointStore for SqliteCheckpointStore {
    fn is_durable(&self) -> bool {
        true
    }

    async fn lock_operation(&self) -> Result<Option<File>, ClawError> {
        match &self.operation_lock {
            Some(lock) => Ok(Some(lock.shared().await?)),
            None => Ok(None),
        }
    }

    async fn lock_execution(&self) -> Result<Option<File>, ClawError> {
        graph_write_operation(self.execution_lock.clone()).await
    }

    async fn save(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> Result<(), ClawError> {
        self.save_with_prepared_action(checkpoint, step, None, None, guard)
            .await
    }

    async fn save_prepared_action(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
        action: &ToolActionRecord,
        previous: Option<(&GraphCheckpoint, &GraphStep)>,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> Result<(), ClawError> {
        self.save_with_prepared_action(checkpoint, step, Some(action), previous, guard)
            .await
    }

    async fn load(&self, run_id: &str) -> Result<Option<GraphCheckpoint>, ClawError> {
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
                .bind(run_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        row.map(|(data,)| {
            serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))
        })
        .transpose()
    }

    async fn cancel(
        &self,
        run_id: &str,
        _reason: &str,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> Result<Option<GraphCheckpoint>, ClawError> {
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let guard = guard
                .filter(|guard| guard.permits_cancel(run_id))
                .ok_or_else(|| {
                    ClawError::Execution(
                        "managed graph cancellation control is unavailable".to_string(),
                    )
                })?;
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed graph accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let gate = Arc::clone(&self.write_gate);
            let run_id = run_id.to_string();
            let max_steps = self.max_steps;
            let operation_lock = self.operation_lock.clone();
            return tokio::spawn(async move {
                let observation = guard.observe_write(None, None);
                let _guard = guard;
                let _operation = graph_write_operation(operation_lock).await?;
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::GraphWriteLock);
                }
                let _gate = gate.lock_owned().await;
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::SqliteConnection);
                }
                let row: Option<(Vec<u8>,)> =
                    sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
                        .bind(&run_id)
                        .fetch_optional(&pool)
                        .await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                let Some((data,)) = row else {
                    return Ok(None);
                };
                let mut checkpoint: GraphCheckpoint = serde_json::from_slice(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if checkpoint.run_id != run_id {
                    return Err(ClawError::Execution(
                        "graph cancellation run identity mismatch".to_string(),
                    ));
                }
                if let Some(step) = Self::cancel_graph_checkpoint(&mut checkpoint) {
                    if let Some(observation) = &observation {
                        observation.identify(&checkpoint.state.action.id, checkpoint.sequence);
                    }
                    Self::save_managed_graph(
                        pool,
                        vfs,
                        limiter,
                        &checkpoint,
                        &step,
                        max_steps,
                        None,
                        None,
                        observation.as_ref(),
                    )
                    .await?;
                }
                Ok(Some(checkpoint))
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("graph cancellation worker failed: {error}"))
            })?;
        }
        let _operation = graph_write_operation(self.operation_lock.clone()).await?;
        let _write_gate = self.write_gate.lock().await;
        let Some(mut checkpoint) = self.load(run_id).await? else {
            return Ok(None);
        };
        if let Some(step) = Self::cancel_graph_checkpoint(&mut checkpoint) {
            self.save_locked(&checkpoint, &step, None, None).await?;
        }
        Ok(Some(checkpoint))
    }

    async fn save_action(&self, action: &ToolActionRecord) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed action writes without a request owner are unavailable".to_string(),
            ));
        }
        let size = serde_json::to_vec(action)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let recovery = action.phase != ToolActionPhase::Prepared;
        with_graph_reservation(self.storage_limiter.get().map(AsRef::as_ref), size, recovery, true, async {
        let _write_gate = self.write_gate.lock().await;
        let data = serde_json::to_vec(action)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if data.len() > 256 * 1024
            || action.run_id.len() > 256 * 1024
            || action.action_id.len() > 256 * 1024
        {
            return Err(ClawError::ResourceLimit(
                "graph action field exceeds 256 KiB".to_string(),
            ));
        }
        sqlx::query("INSERT OR REPLACE INTO tool_actions (run_id, action_id, data, updated_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
            .bind(&action.run_id)
            .bind(&action.action_id)
            .bind(data)
            .execute(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
        }).await
    }

    async fn save_action_for_owner(
        &self,
        action: &ToolActionRecord,
        owner: Option<&GraphOwner>,
        guard: Option<Arc<GraphWriteGuard>>,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() && owner.is_none() {
            return Err(ClawError::Execution(
                "managed action writes without a request owner are unavailable".to_string(),
            ));
        }
        let data = serde_json::to_vec(action)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if data.len() > 256 * 1024
            || action.run_id.len() > 256 * 1024
            || action.action_id.len() > 256 * 1024
        {
            return Err(ClawError::ResourceLimit(
                "graph action field exceeds 256 KiB".to_string(),
            ));
        }
        let recovery = action.phase != ToolActionPhase::Prepared;
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let guard = guard
                .filter(|guard| guard.permits_request_write(&action.run_id))
                .ok_or_else(|| {
                    ClawError::Execution("managed action request work is unavailable".to_string())
                })?;
            let owner = owner.cloned().ok_or_else(|| {
                ClawError::Execution("managed action request owner is unavailable".to_string())
            })?;
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed graph accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let gate = Arc::clone(&self.write_gate);
            let action = action.clone();
            let operation_lock = self.operation_lock.clone();
            return tokio::spawn(async move {
                let observation = guard.observe_write(Some(&action.action_id), None);
                let _guard = guard;
                let _operation = graph_write_operation(operation_lock).await?;
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::LedgerReservation);
                }
                let reservation = reserve_managed_graph_request(
                    limiter.as_ref(),
                    &owner.trace_id,
                    data.len(),
                    recovery,
                    true,
                    false,
                )
                .await?;
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::GraphWriteLock);
                }
                let _gate = gate.lock_owned().await;
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::SqliteConnection);
                }
                let mut connection =
                    claw_memory::sqlite::ManagedWalConnection::bind(pool, vfs, reservation).await?;
                let outcome = match connection.parts() {
                    Ok((connection, _)) => {
                        Self::save_owned_action_transaction(
                            connection,
                            &action,
                            Some(&owner),
                            data,
                            observation.as_ref(),
                        )
                        .await
                    }
                    Err(error) => GraphTransactionOutcome::Uncertain(error),
                };
                if let Some(observation) = &observation {
                    observation.stage(GraphWriteStage::WalSettlement);
                }
                settle_graph_transaction(connection, outcome).await
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("graph action worker failed: {error}"))
            })?;
        }
        with_graph_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            data.len(),
            recovery,
            true,
            async {
                let _operation = graph_write_operation(self.operation_lock.clone()).await?;
                let _write_gate = self.write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                Self::save_owned_action_transaction(&mut connection, action, owner, data, None)
                    .await
                    .into_result()
            },
        )
        .await
    }

    async fn load_action(
        &self,
        run_id: &str,
        action_id: &str,
    ) -> Result<Option<ToolActionRecord>, ClawError> {
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("SELECT data FROM tool_actions WHERE run_id = ? AND action_id = ?")
                .bind(run_id)
                .bind(action_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        row.map(|(data,)| {
            serde_json::from_slice(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::Role;
    use claw_api::storage_budget::{StorageDemand, StorageLimiter, StorageReservation};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn managed_collection_reserves_only_the_bound_transaction_wal_limit() {
        use claw_api::storage_budget::StorageClass;
        for bytes in [256 * 1024, 2 * 1024 * 1024] {
            assert_eq!(
                managed_graph_collection_demands(Some(bytes)).unwrap(),
                [StorageDemand {
                    class: StorageClass::GraphWalRecovery,
                    bytes
                }]
            );
        }
        assert!(managed_graph_collection_demands(None).is_err());
        assert!(managed_graph_collection_demands(Some(0)).is_err());
    }

    async fn ack_graph_fixture() -> (
        tempfile::TempDir,
        Arc<CheckpointManager>,
        Arc<SqliteCheckpointStore>,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("ack-graph.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let manager = Arc::new(
            CheckpointManager::open_with_options(options, Some(path.clone()), None, None)
                .await
                .unwrap(),
        );
        let operation = FileLock::for_database(&path, LockKind::Operations).unwrap();
        let store = Arc::new(
            SqliteCheckpointStore::initialize(
                manager.shared_pool(),
                Some(path),
                Some(operation),
                None,
                None,
            )
            .await
            .unwrap(),
        );
        (directory, manager, store)
    }

    fn ack_graph_records(
        owner: &GraphOwner,
        action_id: &str,
    ) -> (GraphCheckpoint, GraphStep, ToolActionRecord) {
        let action = claw_api::Action::new(
            action_id,
            claw_api::ActionKind::Custom("test".into()),
            "test",
            serde_json::json!({}),
        );
        let now = chrono::Utc::now();
        let run_id = format!("agent:{}:tool:{action_id}", owner.trace_id);
        let graph = GraphCheckpoint {
            graph_version: crate::GRAPH_VERSION,
            run_id: run_id.clone(),
            thread_id: owner.trace_id.clone(),
            status: RunStatus::Completed,
            current_node: NodeId::Complete,
            sequence: 1,
            state: crate::GraphState {
                skill_plan: None,
                goal: "acknowledgement".into(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: Some(owner.clone()),
            collected: false,
        };
        let step = GraphStep {
            run_id: run_id.clone(),
            sequence: 1,
            node: NodeId::Complete,
            status: RunStatus::Completed,
            action_id: action.id.clone(),
            idempotency_key: "test-key".into(),
            committed: true,
            created_at: now,
        };
        let record = ToolActionRecord {
            result_metadata: None,
            run_id,
            action_id: action.id,
            tool_name: action.name,
            idempotency_key: "test-key".into(),
            semantics: claw_api::ToolSemantics::default(),
            phase: ToolActionPhase::Committed,
            output: None,
            error: None,
            updated_at: now,
            recovery: None,
        };
        (graph, step, record)
    }

    #[tokio::test]
    async fn prepared_action_failure_rolls_back_the_original_budget_and_step() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "prepared-trace".into(),
        };
        let (mut graph, mut step, mut action) = ack_graph_records(&owner, "prepared-call");
        graph.status = RunStatus::Running;
        graph.current_node = NodeId::ExecuteTool;
        step.status = RunStatus::Running;
        step.node = NodeId::ExecuteTool;
        step.committed = false;
        action.phase = ToolActionPhase::Prepared;
        store.save(&graph, &step, None).await.unwrap();
        let original = serde_json::to_vec(&graph).unwrap();

        let mut previous = graph.clone();
        previous.sequence += 1;
        let mut previous_step = step.clone();
        previous_step.sequence = previous.sequence;
        let budget = task_budget();
        budget.charge_tool(claw_api::BudgetPhase::Ordinary).unwrap();
        graph.state.budget = Some(budget.checkpoint().unwrap());
        graph.sequence = previous.sequence + 1;
        step.sequence = graph.sequence;
        for trigger in [
            "CREATE TRIGGER reject_prepared BEFORE INSERT ON graph_steps WHEN NEW.sequence = 2 BEGIN SELECT RAISE(ABORT, 'injected first step failure'); END",
            "CREATE TRIGGER reject_prepared BEFORE INSERT ON graph_steps WHEN NEW.sequence = 3 BEGIN SELECT RAISE(ABORT, 'injected second step failure'); END",
            "CREATE TRIGGER reject_prepared BEFORE INSERT ON tool_actions BEGIN SELECT RAISE(ABORT, 'injected Prepared failure'); END",
        ] {
            sqlx::query(trigger)
                .persistent(false)
                .execute(&store.pool)
                .await
                .unwrap();
            let installed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type = 'trigger' AND name = 'reject_prepared'")
                .fetch_one(&store.pool).await.unwrap();
            assert_eq!(installed, 1, "fault trigger must actually be installed");
            assert!(
                store
                    .save_prepared_action(
                        &graph,
                        &step,
                        &action,
                        Some((&previous, &previous_step)),
                        None
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                serde_json::to_vec(&store.load(&graph.run_id).await.unwrap().unwrap()).unwrap(),
                original
            );
            let new_steps: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM graph_steps WHERE run_id = ? AND sequence >= 2",
            )
            .bind(&graph.run_id)
            .fetch_one(&store.pool)
            .await
            .unwrap();
            assert_eq!(new_steps, 0);
            assert!(
                store
                    .load_action(&graph.run_id, &action.action_id)
                    .await
                    .unwrap()
                    .is_none()
            );
            sqlx::query("DROP TRIGGER reject_prepared")
                .persistent(false)
                .execute(&store.pool)
                .await
                .unwrap();
            let installed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type = 'trigger' AND name = 'reject_prepared'")
                .fetch_one(&store.pool).await.unwrap();
            assert_eq!(installed, 0, "fault trigger must actually be removed");
        }

        for invalid in [
            ToolActionRecord {
                run_id: "another-run".into(),
                ..action.clone()
            },
            ToolActionRecord {
                action_id: "another-action".into(),
                ..action.clone()
            },
            ToolActionRecord {
                tool_name: "another-tool".into(),
                ..action.clone()
            },
            ToolActionRecord {
                phase: ToolActionPhase::Committed,
                ..action.clone()
            },
            ToolActionRecord {
                output: Some("not yet executed".into()),
                ..action.clone()
            },
            ToolActionRecord {
                idempotency_key: "x".repeat(256 * 1024),
                ..action.clone()
            },
        ] {
            assert!(
                store
                    .save_prepared_action(
                        &graph,
                        &step,
                        &invalid,
                        Some((&previous, &previous_step)),
                        None
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                serde_json::to_vec(&store.load(&graph.run_id).await.unwrap().unwrap()).unwrap(),
                original
            );
        }
        for (invalid, invalid_step) in [
            (
                GraphCheckpoint {
                    sequence: 0,
                    ..previous.clone()
                },
                previous_step.clone(),
            ),
            (
                GraphCheckpoint {
                    owner: None,
                    ..previous.clone()
                },
                previous_step.clone(),
            ),
            (
                previous.clone(),
                GraphStep {
                    action_id: "another-action".into(),
                    ..previous_step.clone()
                },
            ),
            (
                previous.clone(),
                GraphStep {
                    idempotency_key: "x".repeat(256 * 1024),
                    ..previous_step.clone()
                },
            ),
        ] {
            assert!(
                store
                    .save_prepared_action(
                        &graph,
                        &step,
                        &action,
                        Some((&invalid, &invalid_step)),
                        None
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                serde_json::to_vec(&store.load(&graph.run_id).await.unwrap().unwrap()).unwrap(),
                original
            );
        }
        store
            .save_prepared_action(
                &graph,
                &step,
                &action,
                Some((&previous, &previous_step)),
                None,
            )
            .await
            .unwrap();
        let saved = store.load(&graph.run_id).await.unwrap().unwrap();
        assert_eq!(saved.state.budget.unwrap().usage.tool_calls, 1);
        assert_eq!(saved.sequence, step.sequence);
        let sequences: Vec<i64> = sqlx::query_scalar(
            "SELECT sequence FROM graph_steps WHERE run_id = ? ORDER BY sequence",
        )
        .bind(&graph.run_id)
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(sequences, [1, 2, 3]);
        assert_eq!(
            store
                .load_action(&graph.run_id, &action.action_id)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Prepared
        );
        store.close().await;
        manager.close().await;
    }

    async fn managed_graph_fixture() -> (
        tempfile::TempDir,
        CheckpointManager,
        SqliteCheckpointStore,
        Arc<GraphRequestLimiter>,
    ) {
        use std::sync::atomic::AtomicBool;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("prepared.sqlite3");
        let limits = claw_api::budget::StorageLimits::default();
        let counts = Arc::new(ReservationCounts::default());
        let request_limiter = Arc::new(GraphRequestLimiter {
            counts: Arc::clone(&counts),
            traces: std::sync::Mutex::new(Vec::new()),
            block_once: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let limiter: Arc<dyn StorageLimiter> = request_limiter.clone();
        let (manager, store) = managed_graph_store(&path, &limits, limiter).await;
        (directory, manager, store, request_limiter)
    }

    async fn managed_graph_store(
        path: &std::path::Path,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn StorageLimiter>,
    ) -> (CheckpointManager, SqliteCheckpointStore) {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;

        let vfs =
            WalVfsDatabase::register(path, WalDatabase::Graph, limits.wal_per_database_hard_bytes)
                .unwrap();
        let manager = CheckpointManager::open_with_managed_storage(
            path,
            limits,
            Arc::clone(&limiter),
            vfs.clone(),
        )
        .await
        .unwrap();
        let store = SqliteCheckpointStore::from_shared_pool(
            manager.shared_pool(),
            path,
            limits,
            Arc::clone(&limiter),
            Some(vfs.clone()),
        )
        .await
        .unwrap();
        (manager, store)
    }

    fn managed_graph_test_runner(
        store: Arc<SqliteCheckpointStore>,
        calls: &Arc<AtomicUsize>,
    ) -> crate::GraphRunner {
        let mut registry = claw_tools::ToolRegistry::new();
        registry
            .register(ManagedGraphTestTool(Arc::clone(calls)))
            .unwrap();
        crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::new(
                registry,
                claw_tools::PolicyGate::default(),
            )),
            store,
        )
    }

    #[tokio::test]
    async fn managed_prepared_action_and_budget_share_one_actual_wal_receipt() {
        let (_directory, manager, store, request_limiter) = managed_graph_fixture().await;
        let counts = &request_limiter.counts;
        let limiter: Arc<dyn StorageLimiter> = request_limiter.clone();
        let vfs = store.wal_vfs.get().unwrap().clone();
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        let (mut graph, mut step, mut action) = ack_graph_records(&owner, "prepared-call");
        graph.status = RunStatus::Running;
        graph.current_node = NodeId::ExecuteTool;
        let budget = task_budget();
        graph.state.budget = Some(budget.checkpoint().unwrap());
        step.status = RunStatus::Running;
        step.node = NodeId::ExecuteTool;
        step.committed = false;
        action.phase = ToolActionPhase::Prepared;
        let previous = graph.clone();
        let previous_step = step.clone();
        budget.charge_tool(claw_api::BudgetPhase::Ordinary).unwrap();
        graph.state.budget = Some(budget.checkpoint().unwrap());
        graph.sequence += 1;
        step.sequence = graph.sequence;
        let reserved_before = counts.reserved.load(Ordering::Acquire);
        let committed_before = counts.committed.load(Ordering::Acquire);
        SqliteCheckpointStore::save_managed_graph(
            manager.shared_pool(),
            vfs,
            limiter,
            &graph,
            &step,
            store.max_steps,
            Some(&action),
            Some((&previous, &previous_step)),
            None,
        )
        .await
        .unwrap();
        assert_eq!(counts.reserved.load(Ordering::Acquire), reserved_before + 1);
        let sequences: Vec<i64> = sqlx::query_scalar(
            "SELECT sequence FROM graph_steps WHERE run_id = ? ORDER BY sequence",
        )
        .bind(&graph.run_id)
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(sequences, [1, 2]);
        assert_eq!(
            counts.committed.load(Ordering::Acquire),
            committed_before + 1
        );
        assert_eq!(
            store
                .load(&graph.run_id)
                .await
                .unwrap()
                .unwrap()
                .state
                .budget
                .unwrap()
                .usage
                .tool_calls,
            1
        );
        assert_eq!(
            store
                .load_action(&graph.run_id, &action.action_id)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Prepared
        );
        assert_eq!(*request_limiter.traces.lock().unwrap(), ["original-trace"]);
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_prepared_commit_failure_keeps_original_graph_and_allocation() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite::ManagedWalConnection;

        let (_directory, manager, store, request_limiter) = managed_graph_fixture().await;
        let limiter: Arc<dyn StorageLimiter> = request_limiter.clone();
        let vfs = store.wal_vfs.get().unwrap().clone();
        for statement in [
            "CREATE TABLE commit_fault_parent (id INTEGER PRIMARY KEY)",
            "CREATE TABLE commit_fault_child (parent_id INTEGER REFERENCES commit_fault_parent(id) DEFERRABLE INITIALLY DEFERRED)",
            "CREATE TRIGGER fail_prepared_commit AFTER INSERT ON tool_actions BEGIN INSERT INTO commit_fault_child VALUES (1); END",
        ] {
            claw_memory::sqlite::execute_managed_schema_statement(
                store.pool.clone(),
                vfs.clone(),
                Arc::clone(&limiter),
                WalDatabase::Graph,
                store.managed_wal_transaction_growth_bytes.unwrap(),
                statement,
            )
            .await
            .unwrap();
        }
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(
            foreign_keys, 1,
            "COMMIT fault requires enabled foreign keys"
        );
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "commit-fault-trace".into(),
        };
        let (mut graph, mut step, mut action) = ack_graph_records(&owner, "prepared-call");
        graph.status = RunStatus::Running;
        graph.current_node = NodeId::ExecuteTool;
        let budget = task_budget();
        graph.state.budget = Some(budget.checkpoint().unwrap());
        step.status = RunStatus::Running;
        step.node = NodeId::ExecuteTool;
        step.committed = false;
        action.phase = ToolActionPhase::Prepared;
        SqliteCheckpointStore::save_managed_graph(
            manager.shared_pool(),
            vfs.clone(),
            Arc::clone(&limiter),
            &graph,
            &step,
            store.max_steps,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let original = serde_json::to_vec(&graph).unwrap();
        let mut previous = graph.clone();
        previous.sequence += 1;
        let mut previous_step = step.clone();
        previous_step.sequence = previous.sequence;
        budget.charge_tool(claw_api::BudgetPhase::Ordinary).unwrap();
        graph.state.budget = Some(budget.checkpoint().unwrap());
        graph.sequence = previous.sequence + 1;
        step.sequence = graph.sequence;
        let counts = &request_limiter.counts;
        let reserved = counts.reserved.load(Ordering::Acquire);
        let committed = counts.committed.load(Ordering::Acquire);
        let released = counts.released.load(Ordering::Acquire);
        let (graph_data, step_data) =
            SqliteCheckpointStore::prepare_graph_write(&graph, &step).unwrap();
        let prepared =
            SqliteCheckpointStore::prepare_prepared_action(&graph, Some(&action)).unwrap();
        let previous = SqliteCheckpointStore::prepare_previous_step(
            &graph,
            &step,
            Some((&previous, &previous_step)),
        )
        .unwrap();
        let reservation = reserve_managed_graph_request(
            limiter.as_ref(),
            &owner.trace_id,
            graph_data.len()
                + step_data.len()
                + prepared.as_ref().unwrap().len()
                + previous.as_ref().unwrap().1.len(),
            false,
            true,
            false,
        )
        .await
        .unwrap();
        let mut connection = ManagedWalConnection::bind(manager.shared_pool(), vfs, reservation)
            .await
            .unwrap();
        let outcome = SqliteCheckpointStore::save_graph_transaction(
            connection.parts().unwrap().0,
            &graph,
            &step,
            store.max_steps,
            graph_data,
            step_data,
            prepared,
            previous,
            None,
        )
        .await;
        assert!(
            matches!(&outcome, GraphTransactionOutcome::Uncertain(ClawError::Database(message))
                if message.contains("FOREIGN KEY constraint failed")),
            "all statements must succeed and fail at the real COMMIT"
        );
        let error = settle_graph_transaction(connection, outcome)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("FOREIGN KEY constraint failed"));
        assert_eq!(counts.reserved.load(Ordering::Acquire), reserved + 1);
        assert_eq!(counts.committed.load(Ordering::Acquire), committed);
        assert_eq!(counts.released.load(Ordering::Acquire), released);
        assert_eq!(
            serde_json::to_vec(&store.load(&graph.run_id).await.unwrap().unwrap()).unwrap(),
            original
        );
        let sequences: Vec<i64> = sqlx::query_scalar(
            "SELECT sequence FROM graph_steps WHERE run_id = ? ORDER BY sequence",
        )
        .bind(&graph.run_id)
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(sequences, [1]);
        assert!(
            store
                .load_action(&graph.run_id, &action.action_id)
                .await
                .unwrap()
                .is_none()
        );
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM commit_fault_child")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(
            pending, 0,
            "discard must await rollback of the failed COMMIT"
        );
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_prepared_receipt_contention_never_repeats_the_transaction() {
        use claw_api::storage_budget::WalDatabase;

        let (_directory, manager, store, request_limiter) = managed_graph_fixture().await;
        let limiter: Arc<dyn StorageLimiter> = request_limiter.clone();
        let vfs = store.wal_vfs.get().unwrap().clone();
        for statement in [
            "CREATE TABLE prepared_commits (action_id TEXT NOT NULL)",
            "CREATE TRIGGER count_prepared_commit AFTER INSERT ON tool_actions BEGIN INSERT INTO prepared_commits VALUES (NEW.action_id); END",
        ] {
            claw_memory::sqlite::execute_managed_schema_statement(
                store.pool.clone(),
                vfs.clone(),
                Arc::clone(&limiter),
                WalDatabase::Graph,
                store.managed_wal_transaction_growth_bytes.unwrap(),
                statement,
            )
            .await
            .unwrap();
        }
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "receipt-fault-trace".into(),
        };
        for failures in [1, 3] {
            let (mut graph, mut step, mut action) =
                ack_graph_records(&owner, &format!("prepared-call-{failures}"));
            graph.status = RunStatus::Running;
            graph.current_node = NodeId::ExecuteTool;
            let budget = task_budget();
            graph.state.budget = Some(budget.checkpoint().unwrap());
            step.status = RunStatus::Running;
            step.node = NodeId::ExecuteTool;
            step.committed = false;
            action.phase = ToolActionPhase::Prepared;
            SqliteCheckpointStore::save_managed_graph(
                manager.shared_pool(),
                vfs.clone(),
                Arc::clone(&limiter),
                &graph,
                &step,
                store.max_steps,
                None,
                None,
                None,
            )
            .await
            .unwrap();
            let previous = graph.clone();
            let previous_step = step.clone();
            budget.charge_tool(claw_api::BudgetPhase::Ordinary).unwrap();
            graph.state.budget = Some(budget.checkpoint().unwrap());
            graph.sequence += 1;
            step.sequence = graph.sequence;
            let counts = &request_limiter.counts;
            let reserved = counts.reserved.load(Ordering::Acquire);
            let committed = counts.committed.load(Ordering::Acquire);
            let released = counts.released.load(Ordering::Acquire);
            let attempts = counts.settlement_attempts.load(Ordering::Acquire);
            counts.settlement_busy.store(failures, Ordering::Release);
            let result = SqliteCheckpointStore::save_managed_graph(
                manager.shared_pool(),
                vfs.clone(),
                Arc::clone(&limiter),
                &graph,
                &step,
                store.max_steps,
                Some(&action),
                Some((&previous, &previous_step)),
                None,
            )
            .await;
            if failures == 1 {
                result.unwrap();
            } else {
                assert!(claw_memory::sqlite::is_managed_wal_settlement_pending(
                    &result.unwrap_err()
                ));
            }
            assert_eq!(counts.reserved.load(Ordering::Acquire), reserved + 1);
            assert_eq!(
                counts.committed.load(Ordering::Acquire),
                committed + usize::from(failures == 1)
            );
            assert_eq!(counts.released.load(Ordering::Acquire), released);
            assert_eq!(
                counts.settlement_attempts.load(Ordering::Acquire),
                attempts + if failures == 1 { 2 } else { 3 }
            );
            assert_eq!(
                serde_json::to_vec(&store.load(&graph.run_id).await.unwrap().unwrap()).unwrap(),
                serde_json::to_vec(&graph).unwrap()
            );
            let commits: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM prepared_commits WHERE action_id = ?")
                    .bind(&action.action_id)
                    .fetch_one(&store.pool)
                    .await
                    .unwrap();
            assert_eq!(
                commits, 1,
                "receipt retries must not repeat graph or Prepared SQL"
            );
            assert_eq!(
                store
                    .load_action(&graph.run_id, &action.action_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .phase,
                ToolActionPhase::Prepared
            );
        }
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn committed_media_references_require_original_metadata_in_the_action_transaction() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "trace".into(),
        };
        let (graph, step, mut action) = ack_graph_records(&owner, "capture");
        store.save(&graph, &step, None).await.unwrap();
        action.output = Some(claw_api::ToolOutput::text("original"));
        store.save_action(&action).await.unwrap();
        let reference = claw_api::media::MediaRef {
            id: "11111111111111111111111111111111".into(),
            mime_type: "image/png".into(),
            length: 2,
            sha256: "a".repeat(64),
        };
        let mut connection = manager.pool.acquire().await.unwrap();
        sqlx::query("CREATE TABLE media_objects (id TEXT, mime_type TEXT, length INTEGER, sha256 TEXT, namespace TEXT, thread_id TEXT, trace_id TEXT, pending_delete INTEGER)")
            .execute(&mut *connection).await.unwrap();
        for (id, trace, retired) in [
            (reference.id.as_str(), "trace", 0),
            ("22222222222222222222222222222222", "other-trace", 0),
            ("33333333333333333333333333333333", "trace", 1),
        ] {
            sqlx::query("INSERT INTO media_objects VALUES (?, 'image/png', 2, ?, 'runtime', 'thread', ?, ?)")
                .bind(id).bind(&reference.sha256).bind(trace).bind(retired).execute(&mut *connection).await.unwrap();
        }
        let mut invalid = Vec::new();
        for id in [
            "00000000000000000000000000000000",
            "22222222222222222222222222222222",
            "33333333333333333333333333333333",
        ] {
            invalid.push(claw_api::ToolContent::Media {
                reference: claw_api::media::MediaRef {
                    id: id.into(),
                    ..reference.clone()
                },
            });
        }
        invalid.push(claw_api::ToolContent::Media {
            reference: claw_api::media::MediaRef {
                sha256: "b".repeat(64),
                ..reference.clone()
            },
        });
        invalid.push(claw_api::ToolContent::Binary {
            mime_type: "image/png".into(),
            data: vec![1, 2],
        });
        for content in invalid {
            let mut candidate = action.clone();
            candidate.output = Some(claw_api::ToolOutput {
                content: vec![content],
                is_error: false,
            });
            let outcome = SqliteCheckpointStore::save_owned_action_transaction(
                &mut connection,
                &candidate,
                Some(&owner),
                serde_json::to_vec(&candidate).unwrap(),
                None,
            )
            .await;
            assert!(
                matches!(outcome, GraphTransactionOutcome::RolledBack(Err(_))),
                "invalid media must roll back the action write"
            );
            assert_eq!(
                store
                    .load_action(&action.run_id, &action.action_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .output,
                action.output
            );
        }
        action.output = Some(claw_api::ToolOutput {
            content: vec![claw_api::ToolContent::Media { reference }],
            is_error: false,
        });
        let outcome = SqliteCheckpointStore::save_owned_action_transaction(
            &mut connection,
            &action,
            Some(&owner),
            serde_json::to_vec(&action).unwrap(),
            None,
        )
        .await;
        assert!(matches!(outcome, GraphTransactionOutcome::Committed(())));
        assert_eq!(
            store
                .load_action(&action.run_id, &action.action_id)
                .await
                .unwrap()
                .unwrap()
                .output,
            action.output
        );
        drop(connection);
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn ack_owner_snapshot_rejects_recovery_missing_and_corrupt_records() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        assert_eq!(store.managed_wal_transaction_growth_bytes, None);
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        drop(manager.verify_owner_has_no_recovery(&owner).await.unwrap());
        let mut other = owner.clone();
        other.trace_id = format!("{}:tool:other", owner.trace_id);
        let (other_graph, other_step, other_action) = ack_graph_records(&other, "other-call");
        store.save(&other_graph, &other_step, None).await.unwrap();
        store
            .save_action_for_owner(&other_action, Some(&other), None)
            .await
            .unwrap();
        // A different valid owner may have a run ID starting with this trace's
        // prefix. It must be validated before it is recognized as unrelated.
        drop(manager.verify_owner_has_no_recovery(&owner).await.unwrap());

        let (graph, step, mut action) = ack_graph_records(&owner, "call");
        store.save(&graph, &step, None).await.unwrap();
        for phase in [ToolActionPhase::Prepared, ToolActionPhase::Uncertain] {
            action.phase = phase;
            store
                .save_action_for_owner(&action, Some(&owner), None)
                .await
                .unwrap();
            assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        }
        action.phase = ToolActionPhase::Committed;
        store
            .save_action_for_owner(&action, Some(&owner), None)
            .await
            .unwrap();
        drop(manager.verify_owner_has_no_recovery(&owner).await.unwrap());
        let mut wrong_owner = owner.clone();
        wrong_owner.request_id = "other-request".into();
        assert!(
            manager
                .verify_owner_has_no_recovery(&wrong_owner)
                .await
                .is_err()
        );

        let mut running = graph.clone();
        running.status = RunStatus::Running;
        running.current_node = NodeId::ExecuteTool;
        let mut running_step = step.clone();
        running_step.status = RunStatus::Running;
        running_step.node = NodeId::ExecuteTool;
        running_step.committed = false;
        store.save(&running, &running_step, None).await.unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        store.save(&graph, &step, None).await.unwrap();

        sqlx::query("DELETE FROM tool_actions WHERE run_id = ?")
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        store
            .save_action_for_owner(&action, Some(&owner), None)
            .await
            .unwrap();

        sqlx::query("DELETE FROM graph_steps WHERE run_id = ?")
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        store.save(&graph, &step, None).await.unwrap();
        sqlx::query("INSERT INTO tool_actions (run_id, action_id, data) VALUES (?, ?, ?)")
            .bind(&graph.run_id)
            .bind("extra-action")
            .bind(serde_json::to_vec(&action).unwrap())
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        sqlx::query("DELETE FROM tool_actions WHERE run_id = ? AND action_id = ?")
            .bind(&graph.run_id)
            .bind("extra-action")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE tool_actions SET data = ? WHERE run_id = ?")
            .bind(b"invalid-json".as_slice())
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        store
            .save_action_for_owner(&action, Some(&owner), None)
            .await
            .unwrap();

        sqlx::query("UPDATE graph_runs SET owner_trace_id = ? WHERE run_id = ?")
            .bind("wrong-index")
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        sqlx::query(
            "UPDATE graph_runs SET owner_namespace = NULL, owner_trace_id = NULL WHERE run_id = ?",
        )
        .bind(&graph.run_id)
        .execute(&store.pool)
        .await
        .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        let mut legacy_graph = graph.clone();
        legacy_graph.owner = None;
        sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
            .bind(serde_json::to_vec(&legacy_graph).unwrap())
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        sqlx::query("UPDATE graph_runs SET owner_namespace = ?, owner_trace_id = ?, data = ? WHERE run_id = ?")
            .bind(&owner.namespace).bind(&owner.trace_id).bind(b"invalid-json".as_slice())
            .bind(&graph.run_id).execute(&store.pool).await.unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
            .bind(serde_json::to_vec(&graph).unwrap())
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE graph_runs SET run_id = NULL WHERE run_id = ?")
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        sqlx::query("UPDATE graph_runs SET run_id = ? WHERE run_id IS NULL")
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        drop(manager.verify_owner_has_no_recovery(&owner).await.unwrap());
        drop(store);
        manager.close().await;
    }

    #[tokio::test]
    async fn failed_graph_collection_preserves_unsettled_actions() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "failed-trace".into(),
        };
        let (mut graph, mut step, mut action) = ack_graph_records(&owner, "failed-call");
        graph.status = RunStatus::Failed;
        step.status = RunStatus::Failed;
        store.save(&graph, &step, None).await.unwrap();
        for (phase, read_only, external) in [
            (ToolActionPhase::Prepared, true, false),
            (ToolActionPhase::Uncertain, true, false),
            (ToolActionPhase::Committed, true, false),
        ] {
            action.phase = phase;
            action.semantics.read_only = read_only;
            action.semantics.external_side_effect = external;
            store
                .save_action_for_owner(&action, Some(&owner), None)
                .await
                .unwrap();
            assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
            assert!(
                store
                    .collect_owned_run_bounded_inner(
                        &owner,
                        &graph.run_id,
                        &mut CollectionBudget::new()
                    )
                    .await
                    .is_err()
            );
            assert!(!store.load(&graph.run_id).await.unwrap().unwrap().collected);
            assert_eq!(
                store
                    .load_action(&graph.run_id, &action.action_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .phase,
                phase
            );
            let (steps,): (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM graph_steps WHERE run_id = ?")
                    .bind(&graph.run_id)
                    .fetch_one(&store.pool)
                    .await
                    .unwrap();
            assert_eq!(steps, 1);
        }
        drop(store);
        manager.close().await;
    }

    #[tokio::test]
    async fn failed_read_only_graph_collection_resumes_without_losing_its_fence() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "settled-failure-trace".into(),
        };
        let (mut graph, mut step, mut action) = ack_graph_records(&owner, "failed-call");
        graph.status = RunStatus::Failed;
        step.status = RunStatus::Failed;
        action.phase = ToolActionPhase::FailedBeforeEffect;
        action.semantics.read_only = true;
        action.semantics.external_side_effect = false;
        store.save(&graph, &step, None).await.unwrap();
        store
            .save_action_for_owner(&action, Some(&owner), None)
            .await
            .unwrap();
        drop(manager.verify_owner_has_no_recovery(&owner).await.unwrap());
        let mut budget = CollectionBudget::new();
        budget.steps = 0;
        assert!(
            !store
                .collect_owned_run_bounded_inner(&owner, &graph.run_id, &mut budget)
                .await
                .unwrap()
        );
        assert!(store.load(&graph.run_id).await.unwrap().unwrap().collected);
        assert!(
            store
                .load_action(&graph.run_id, &action.action_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .collect_owned_run_bounded_inner(
                    &owner,
                    &graph.run_id,
                    &mut CollectionBudget::new()
                )
                .await
                .unwrap()
        );
        assert!(
            store
                .load_action(&graph.run_id, &action.action_id)
                .await
                .unwrap()
                .is_none()
        );
        let (steps,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM graph_steps WHERE run_id = ?")
            .bind(&graph.run_id)
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(steps, 0);
        assert!(
            SqliteCheckpointStore::purge_collected_run_transaction(
                &mut store.pool.acquire().await.unwrap(),
                &owner,
                &graph.run_id,
                &mut CollectionBudget::new()
            )
            .await
            .into_result()
            .unwrap()
        );
        assert!(store.load(&graph.run_id).await.unwrap().is_none());
        drop(store);
        manager.close().await;
    }

    #[tokio::test]
    async fn ack_owner_checks_more_than_one_page_without_dropping_later_recovery() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        let mut last_action = None;
        for index in 0..17 {
            let (graph, step, action) = ack_graph_records(&owner, &format!("call-{index}"));
            store.save(&graph, &step, None).await.unwrap();
            store
                .save_action_for_owner(&action, Some(&owner), None)
                .await
                .unwrap();
            last_action = Some(action);
        }
        drop(manager.verify_owner_has_no_recovery(&owner).await.unwrap());
        let mut last_action = last_action.unwrap();
        last_action.phase = ToolActionPhase::Prepared;
        store
            .save_action_for_owner(&last_action, Some(&owner), None)
            .await
            .unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        drop(store);
        manager.close().await;
    }

    #[tokio::test]
    async fn ack_owner_guard_excludes_an_existing_graph_writer_until_released() {
        let (_directory, manager, store) = ack_graph_fixture().await;
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        let (graph, step, action) = ack_graph_records(&owner, "call");
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let writer = {
            let store = Arc::clone(&store);
            let owner = owner.clone();
            let mut graph = graph.clone();
            let mut step = step.clone();
            let mut action = action.clone();
            tokio::spawn(async move {
                let _operation = store.lock_operation().await.unwrap().unwrap();
                graph.status = RunStatus::Running;
                graph.current_node = NodeId::ExecuteTool;
                step.status = RunStatus::Running;
                step.node = NodeId::ExecuteTool;
                step.committed = false;
                action.phase = ToolActionPhase::Prepared;
                store.save(&graph, &step, None).await.unwrap();
                store
                    .save_action_for_owner(&action, Some(&owner), None)
                    .await
                    .unwrap();
                ready_tx.send(()).unwrap();
                release_rx.await.unwrap();
            })
        };
        tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            manager.verify_owner_has_no_recovery(&owner).await,
            Err(ClawError::Busy { .. })
        ));
        release_tx.send(()).unwrap();
        writer.await.unwrap();
        assert!(manager.verify_owner_has_no_recovery(&owner).await.is_err());
        store.save(&graph, &step, None).await.unwrap();
        store
            .save_action_for_owner(&action, Some(&owner), None)
            .await
            .unwrap();
        let guard = manager.verify_owner_has_no_recovery(&owner).await.unwrap();
        assert!(matches!(
            store.lock_operation().await,
            Err(ClawError::Busy { .. })
        ));
        drop(guard);
        drop(store.lock_operation().await.unwrap());
        drop(store);
        manager.close().await;
    }

    #[derive(Default)]
    struct ReservationCounts {
        reserved: AtomicUsize,
        committed: AtomicUsize,
        released: AtomicUsize,
        reserved_notify: tokio::sync::Notify,
        settlement_attempts: AtomicUsize,
        settlement_busy: AtomicUsize,
        settlement_block_once: std::sync::atomic::AtomicBool,
        settlement_entered: tokio::sync::Notify,
        settlement_release: tokio::sync::Notify,
    }

    struct CountingLimiter(Arc<ReservationCounts>);
    struct CountingReservation(Arc<ReservationCounts>);

    #[async_trait]
    impl StorageLimiter for CountingLimiter {
        async fn reserve(
            &self,
            _demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            self.0.reserved.fetch_add(1, Ordering::AcqRel);
            self.0.reserved_notify.notify_one();
            Ok(Box::new(CountingReservation(Arc::clone(&self.0))))
        }
    }

    #[async_trait]
    impl StorageReservation for CountingReservation {
        async fn commit(&mut self) -> claw_api::Result<()> {
            self.0.committed.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }

        async fn release(&mut self) -> claw_api::Result<()> {
            self.0.released.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
    }

    struct GraphSchemaLimiter(Arc<ReservationCounts>);
    struct GraphSchemaReservation {
        counts: Arc<ReservationCounts>,
        id: String,
        allocation: Option<claw_api::storage_budget::WalAllocation>,
    }

    struct BlockingGraphLimiter {
        inner: GraphSchemaLimiter,
        block_once: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    struct GraphOpenLimiter(Arc<ReservationCounts>);

    #[async_trait]
    impl StorageLimiter for GraphOpenLimiter {
        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            if matches!(demands, [demand] if demand.class == claw_api::storage_budget::StorageClass::GraphDatabase)
            {
                self.0.reserved.fetch_add(1, Ordering::AcqRel);
                return Ok(Box::new(CountingReservation(Arc::clone(&self.0))));
            }
            GraphSchemaLimiter(Arc::clone(&self.0))
                .reserve(demands)
                .await
        }
    }

    struct GraphRequestLimiter {
        counts: Arc<ReservationCounts>,
        traces: std::sync::Mutex<Vec<String>>,
        block_once: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    struct ManagedGraphTestTool(Arc<AtomicUsize>);

    #[async_trait]
    impl claw_api::Tool for ManagedGraphTestTool {
        fn name(&self) -> &str {
            "managed-test"
        }
        fn description(&self) -> &str {
            "managed graph test tool"
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok("done".to_string())
        }
        fn requires_confirmation(&self) -> bool {
            true
        }
        fn classify(&self, _arguments: &serde_json::Value) -> claw_api::ToolRisk {
            claw_api::ToolRisk::High
        }
        fn semantics(&self) -> claw_api::ToolSemantics {
            claw_api::ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..claw_api::ToolSemantics::default()
            }
        }
        fn recovery_capabilities_for(
            &self,
            _arguments: &serde_json::Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
                completion: claw_api::ToolCompletionEvidence::ExecutionFinished,
                ..claw_api::ToolRecoveryCapabilities::default()
            }
        }
    }

    impl GraphRequestLimiter {
        async fn request_reservation(
            &self,
            trace_id: &str,
            wal_bytes: u64,
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            use claw_api::storage_budget::{WalAllocation, WalDatabase};
            if self.block_once.swap(false, Ordering::AcqRel) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.traces.lock().unwrap().push(trace_id.to_string());
            let number = self.counts.reserved.fetch_add(1, Ordering::AcqRel);
            let id = format!("graph-request-{number}");
            Ok(Box::new(GraphSchemaReservation {
                counts: Arc::clone(&self.counts),
                allocation: Some(WalAllocation::from_persisted_request(
                    id.clone(),
                    WalDatabase::Graph,
                    wal_bytes,
                    wal_bytes.min(2 * 1024 * 1024),
                    trace_id.to_string(),
                )?),
                id,
            }))
        }
    }

    #[async_trait]
    impl StorageLimiter for GraphRequestLimiter {
        async fn request_tail_status(
            &self,
            _trace_id: &str,
        ) -> claw_api::Result<Option<claw_api::storage_budget::RequestWalTailStatus>> {
            Ok(Some(claw_api::storage_budget::RequestWalTailStatus {
                remaining: claw_api::storage_budget::RequestWalTail {
                    memory_bytes: 0,
                    graph_bytes: 2 * 1024 * 1024,
                },
                in_flight: Vec::new(),
            }))
        }

        async fn replenish_request_tail_and_write(
            &self,
            trace_id: &str,
            tail: claw_api::storage_budget::RequestWalTail,
            demands: &[StorageDemand],
        ) -> claw_api::Result<Option<Box<dyn StorageReservation>>> {
            self.consume_request_tail_and_write(trace_id, tail, demands)
                .await
                .map(Some)
        }

        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            GraphOpenLimiter(Arc::clone(&self.counts))
                .reserve(demands)
                .await
        }

        async fn reserve_request_write(
            &self,
            trace_id: &str,
            demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            let wal_bytes = demands
                .iter()
                .find(|demand| demand.class == claw_api::storage_budget::StorageClass::GraphWal)
                .ok_or_else(|| ClawError::Execution("missing graph request WAL".into()))?
                .bytes;
            self.request_reservation(trace_id, wal_bytes).await
        }

        async fn consume_request_tail_and_write(
            &self,
            trace_id: &str,
            tail: claw_api::storage_budget::RequestWalTail,
            _demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            if tail.memory_bytes != 0 || tail.graph_bytes == 0 {
                return Err(ClawError::Execution("wrong graph request tail".into()));
            }
            self.request_reservation(trace_id, tail.graph_bytes).await
        }
    }

    #[async_trait]
    impl StorageLimiter for BlockingGraphLimiter {
        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            if self.block_once.swap(false, Ordering::AcqRel) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.reserve(demands).await
        }
    }

    #[async_trait]
    impl StorageLimiter for GraphSchemaLimiter {
        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> claw_api::Result<Box<dyn StorageReservation>> {
            use claw_api::storage_budget::{StorageClass, WalAllocation, WalDatabase};
            let wal_bytes = demands
                .iter()
                .find(|demand| {
                    matches!(
                        demand.class,
                        StorageClass::GraphWal | StorageClass::GraphWalRecovery
                    )
                })
                .ok_or_else(|| ClawError::Execution("missing graph WAL reservation".into()))?
                .bytes;
            let number = self.0.reserved.fetch_add(1, Ordering::AcqRel);
            let id = format!("graph-schema-{number}");
            Ok(Box::new(GraphSchemaReservation {
                counts: Arc::clone(&self.0),
                allocation: Some(WalAllocation::from_persisted(
                    id.clone(),
                    WalDatabase::Graph,
                    wal_bytes,
                    wal_bytes.min(2 * 1024 * 1024),
                )?),
                id,
            }))
        }
    }

    #[async_trait]
    impl StorageReservation for GraphSchemaReservation {
        async fn commit(&mut self) -> claw_api::Result<()> {
            Err(ClawError::Execution("WAL receipt required".into()))
        }

        async fn release(&mut self) -> claw_api::Result<()> {
            Err(ClawError::Execution("WAL receipt required".into()))
        }

        async fn wal_allocation(
            &mut self,
        ) -> claw_api::Result<claw_api::storage_budget::WalAllocation> {
            self.allocation
                .take()
                .ok_or_else(|| ClawError::Execution("allocation already issued".into()))
        }

        async fn commit_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> claw_api::Result<()> {
            if receipt.allocation_id() != self.id
                || receipt.database() != claw_api::storage_budget::WalDatabase::Graph
            {
                return Err(ClawError::Execution("wrong graph WAL receipt".into()));
            }
            self.counts
                .settlement_attempts
                .fetch_add(1, Ordering::AcqRel);
            if self
                .counts
                .settlement_block_once
                .swap(false, Ordering::AcqRel)
            {
                self.counts.settlement_entered.notify_one();
                self.counts.settlement_release.notified().await;
            }
            if self
                .counts
                .settlement_busy
                .try_update(Ordering::AcqRel, Ordering::Acquire, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err(ClawError::Busy {
                    scope: "storage_accounting".into(),
                    limit: 1,
                    active: 1,
                });
            }
            self.counts.committed.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> claw_api::Result<()> {
            if receipt.allocation_id() != self.id
                || receipt.database() != claw_api::storage_budget::WalDatabase::Graph
            {
                return Err(ClawError::Execution("wrong graph WAL receipt".into()));
            }
            self.counts.released.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
    }

    #[tokio::test]
    async fn managed_graph_schema_migrates_legacy_data_with_real_receipts() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("graph.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE graph_runs (run_id TEXT PRIMARY KEY, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)")
            .execute(&mut connection).await.unwrap();
        sqlx::query("INSERT INTO graph_runs (run_id, data) VALUES (?, ?)")
            .bind("legacy-run")
            .bind(b"{}".as_slice())
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE tool_actions (run_id TEXT NOT NULL, action_id TEXT NOT NULL, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (run_id, action_id))")
            .execute(&mut connection).await.unwrap();
        let legacy_action = ToolActionRecord {
            result_metadata: None,
            run_id: "legacy-run".into(),
            action_id: "legacy-action".into(),
            tool_name: "legacy-tool".into(),
            idempotency_key: "legacy-key".into(),
            semantics: claw_api::ToolSemantics::default(),
            phase: ToolActionPhase::Uncertain,
            output: None,
            error: None,
            updated_at: chrono::Utc::now(),
            recovery: None,
        };
        sqlx::query("INSERT INTO tool_actions (run_id, action_id, data) VALUES (?, ?, ?)")
            .bind(&legacy_action.run_id)
            .bind(&legacy_action.action_id)
            .bind(serde_json::to_vec(&legacy_action).unwrap())
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();

        let limits = claw_api::budget::StorageLimits::default();
        let vfs = WalVfsDatabase::register(
            &path,
            WalDatabase::Graph,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(vfs.options(options))
            .await
            .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let limiter: Arc<dyn StorageLimiter> = Arc::new(GraphSchemaLimiter(Arc::clone(&counts)));
        let store = SqliteCheckpointStore::from_shared_pool(
            pool.clone(),
            &path,
            &limits,
            limiter,
            Some(vfs),
        )
        .await
        .unwrap();
        assert_eq!(
            store.managed_wal_transaction_growth_bytes,
            Some(limits.wal_transaction_growth_bytes)
        );

        let columns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('graph_runs') WHERE name IN ('owner_namespace', 'owner_trace_id')")
            .fetch_one(&pool).await.unwrap();
        let index: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_graph_runs_owner'")
            .fetch_one(&pool).await.unwrap();
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = 'legacy-run'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(columns, 2);
        assert_eq!(index, 1);
        assert_eq!(data, b"{}");
        assert_eq!(counts.reserved.load(Ordering::Acquire), 4);
        assert_eq!(counts.committed.load(Ordering::Acquire), 4);
        assert_eq!(counts.released.load(Ordering::Acquire), 0);
        let mut changed_action = legacy_action.clone();
        changed_action.phase = ToolActionPhase::Committed;
        assert!(store.save_action(&changed_action).await.is_err());
        assert!(
            store
                .save_action_for_owner(&changed_action, None, None)
                .await
                .is_err()
        );
        let stored = store
            .load_action(&legacy_action.run_id, &legacy_action.action_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.phase, ToolActionPhase::Uncertain);
        assert_eq!(counts.reserved.load(Ordering::Acquire), 4);
        store.close().await;
    }

    #[tokio::test]
    async fn managed_checkpoint_clear_all_preserves_existing_rows() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("checkpoints.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let manager = CheckpointManager::open_with_options(options, Some(path.clone()), None, None)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checkpoints (trace_id, data) VALUES (?, ?)")
            .bind("original-trace")
            .bind(b"{}".as_slice())
            .execute(&manager.pool)
            .await
            .unwrap();
        let vfs = WalVfsDatabase::register(&path, WalDatabase::Graph, 32 * 1024 * 1024).unwrap();
        assert!(manager.wal_vfs.set(vfs).is_ok());
        let error = manager.clear_all().await.unwrap_err();
        assert!(error.to_string().contains("unavailable"));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM checkpoints WHERE trace_id = ?")
            .bind("original-trace")
            .fetch_one(&manager.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_checkpoint_startup_migrates_legacy_schema() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("checkpoints.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE checkpoints (trace_id TEXT PRIMARY KEY, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)")
            .execute(&mut connection).await.unwrap();
        let legacy = sample_checkpoint("legacy-trace", 1);
        let legacy_data = serde_json::to_vec(&legacy).unwrap();
        sqlx::query("INSERT INTO checkpoints (trace_id, data) VALUES (?, ?)")
            .bind("legacy-trace")
            .bind(&legacy_data)
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let limits = claw_api::budget::StorageLimits::default();
        let vfs = WalVfsDatabase::register(
            &path,
            WalDatabase::Graph,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let limiter: Arc<dyn StorageLimiter> = Arc::new(GraphOpenLimiter(Arc::clone(&counts)));
        let manager = CheckpointManager::open_with_managed_storage(&path, &limits, limiter, vfs)
            .await
            .unwrap();
        assert!(manager.runtime_wal_vfs().is_some());
        let copy_path = directory.path().join("standalone-copy.sqlite3");
        let error = manager.consistent_copy(&copy_path).await.unwrap_err();
        assert!(error.to_string().contains("unavailable"));
        assert!(!copy_path.exists());
        let columns: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('checkpoints') WHERE name IN ('phase', 'user_message_hash')")
            .fetch_one(&manager.pool).await.unwrap();
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM checkpoints WHERE trace_id = 'legacy-trace'")
                .fetch_one(&manager.pool)
                .await
                .unwrap();
        assert_eq!(columns, 2);
        assert_eq!(data, legacy_data);
        assert_eq!(counts.reserved.load(Ordering::Acquire), 8);
        assert_eq!(counts.committed.load(Ordering::Acquire), 8);
        assert_eq!(counts.released.load(Ordering::Acquire), 0);
        let recovered = manager
            .find_recovery_candidate("legacy-", "test query")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovered.trace_id, "legacy-trace");
        let (phase, message_hash): (String, String) =
            sqlx::query_as("SELECT phase, user_message_hash FROM checkpoints WHERE trace_id = ?")
                .bind("legacy-trace")
                .fetch_one(&manager.pool)
                .await
                .unwrap();
        assert_eq!(phase, "before_provider");
        assert_eq!(message_hash, user_message_hash("test query"));
        assert_eq!(counts.reserved.load(Ordering::Acquire), 9);
        assert_eq!(counts.committed.load(Ordering::Acquire), 9);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_checkpoint_request_uses_original_trace_and_keeps_work_until_cancelled() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;
        use std::sync::atomic::AtomicBool;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("checkpoints.sqlite3");
        let limits = claw_api::budget::StorageLimits::default();
        let vfs = WalVfsDatabase::register(
            &path,
            WalDatabase::Graph,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let request_limiter = Arc::new(GraphRequestLimiter {
            counts: Arc::clone(&counts),
            traces: std::sync::Mutex::new(Vec::new()),
            block_once: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let limiter: Arc<dyn StorageLimiter> = request_limiter.clone();
        let manager = Arc::new(
            CheckpointManager::open_with_managed_storage(&path, &limits, limiter, vfs)
                .await
                .unwrap(),
        );
        let initial = sample_checkpoint("original-trace", 1);
        let budget = task_budget();
        manager
            .save_for_request(&initial, &budget, None)
            .await
            .unwrap();
        assert_eq!(
            manager
                .load("original-trace")
                .await
                .unwrap()
                .unwrap()
                .iteration,
            1
        );
        assert_eq!(
            request_limiter.traces.lock().unwrap().as_slice(),
            &["original-trace"]
        );

        request_limiter.block_once.store(true, Ordering::Release);
        let cancelled_budget = task_budget();
        let waiter = {
            let manager = Arc::clone(&manager);
            let budget = cancelled_budget.clone();
            tokio::spawn(async move {
                manager
                    .save_for_request(&completed_checkpoint("original-trace"), &budget, None)
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), request_limiter.entered.notified())
            .await
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(cancelled_budget.active_work(), 1);
        assert_eq!(cancelled_budget.snapshot().retained_work, 1);
        assert!(
            manager
                .operation_lock
                .as_ref()
                .unwrap()
                .try_exclusive()
                .await
                .unwrap()
                .is_none()
        );
        cancelled_budget.cancel();
        request_limiter.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while cancelled_budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_ne!(
            manager.load("original-trace").await.unwrap().unwrap().phase,
            AgentCheckpointPhase::Completed
        );
        assert_eq!(counts.released.load(Ordering::Acquire), 1);

        manager
            .save_for_request(
                &completed_checkpoint("original-trace"),
                &task_budget(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            manager.load("original-trace").await.unwrap().unwrap().phase,
            AgentCheckpointPhase::Completed
        );
        assert!(
            manager
                .acknowledge_completed("original-trace")
                .await
                .unwrap()
        );
        assert!(manager.load("original-trace").await.unwrap().is_none());
        manager
            .save_for_request(
                &sample_checkpoint("original-trace", 2),
                &task_budget(),
                None,
            )
            .await
            .unwrap();
        assert!(
            manager
                .acknowledge_completed("original-trace")
                .await
                .is_err()
        );
        assert_eq!(
            manager
                .load("original-trace")
                .await
                .unwrap()
                .unwrap()
                .iteration,
            2
        );
        manager.clear("original-trace").await.unwrap();
        assert!(manager.load("original-trace").await.unwrap().is_none());
        {
            let traces = request_limiter.traces.lock().unwrap();
            assert_eq!(traces.len(), 7);
            assert!(traces.iter().all(|trace| trace == "original-trace"));
        }
        manager.close().await;
    }

    async fn wait_for_graph_write_stage(
        runner: &crate::GraphRunner,
        owner: &GraphOwner,
        run_id: &str,
        stage: GraphWriteStage,
    ) -> Result<crate::GraphWriteDiagnostic, String> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(write) = runner
                    .graph_write_diagnostics_for_owner(owner)
                    .await
                    .map_err(|error| error.to_string())?
                    .writes
                    .into_iter()
                    .find(|write| write.run_id == run_id && write.stage == stage && !write.finished)
                {
                    return Ok(write);
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .map_err(|error| error.to_string())?
    }

    #[tokio::test]
    async fn managed_graph_real_ledger_lock_preserves_budget_and_cancellation() {
        use claw_api::storage_budget::RequestWalTail;

        for cancel_waiter in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let memory = root.join("memory.sqlite3");
            let graph = root.join("graph.sqlite3");
            std::fs::write(&memory, []).unwrap();
            std::fs::write(&graph, []).unwrap();
            for name in ["memory-backups", "graph-backups", "logs"] {
                std::fs::create_dir(root.join(name)).unwrap();
            }
            let limits = claw_api::budget::StorageLimits::default();
            let storage = crate::storage_budget::StorageBudget::new(
                root,
                &memory,
                &graph,
                &root.join("memory-backups"),
                &root.join("graph-backups"),
                &root.join("logs"),
                limits,
            )
            .unwrap();
            let limiter: Arc<dyn StorageLimiter> = storage.clone();
            let (manager, store) = managed_graph_store(&graph, &limits, limiter).await;
            let store = Arc::new(store);
            let calls = Arc::new(AtomicUsize::new(0));
            let runner = managed_graph_test_runner(Arc::clone(&store), &calls);
            let owner = GraphOwner {
                namespace: "runtime".into(),
                thread_id: "thread".into(),
                request_id: "ledger-request".into(),
                trace_id: "ledger-trace".into(),
            };
            storage
                .reserve_request_tail(
                    &owner.trace_id,
                    RequestWalTail {
                        memory_bytes: 0,
                        graph_bytes: 2 * 1024 * 1024,
                    },
                )
                .await
                .unwrap();
            let mut limits = claw_api::ResourceLimits::default();
            limits.run.max_duration_ms = 8_000;
            let budget = claw_api::TaskBudget::new(limits, std::time::Instant::now()).unwrap();
            let original_budget = budget.checkpoint().unwrap();
            let run_id = "agent:ledger-trace:tool:ledger";
            let started = runner
                .command_with_owner_and_budget(
                    crate::GraphCommand::Start {
                        run_id: run_id.into(),
                        thread_id: owner.trace_id.clone(),
                        goal: "cancel or expire at the real ledger mutex".into(),
                        action: claw_api::Action::new(
                            "ledger",
                            claw_api::ActionKind::Custom("managed-test".into()),
                            "managed-test",
                            serde_json::json!({}),
                        ),
                    },
                    Some(owner.clone()),
                    budget.clone(),
                )
                .await;
            assert!(matches!(
                started,
                crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
            ));
            let previous = store.load(run_id).await.unwrap().unwrap();
            let ledger_path = root.join(".claw-storage-ledger.json");
            let ledger_before = std::fs::read(&ledger_path).unwrap();
            let accounting = storage.accounting_mutex_for_test();
            let (entered, ready) = tokio::sync::oneshot::channel();
            let (release, resume) = tokio::sync::oneshot::channel();
            let holder = tokio::task::spawn_blocking(move || {
                let _guard = accounting.lock().unwrap();
                let _ = entered.send(());
                let _ = resume.blocking_recv();
            });
            tokio::time::timeout(Duration::from_secs(5), ready)
                .await
                .unwrap()
                .unwrap();
            let mut waiter = {
                let runner = runner.clone();
                let owner = owner.clone();
                let budget = budget.clone();
                tokio::spawn(async move {
                    runner
                        .command_with_owner_and_budget(
                            crate::GraphCommand::Resume {
                                run_id: run_id.into(),
                                approved: true,
                            },
                            Some(owner),
                            budget,
                        )
                        .await
                })
            };
            let blocked = wait_for_graph_write_stage(
                &runner,
                &owner,
                run_id,
                GraphWriteStage::LedgerReservation,
            )
            .await;
            let cancelled = if cancel_waiter {
                // Exceed the separate OS-lock timeout while only the local mutex is held.
                tokio::time::sleep(Duration::from_millis(150)).await;
                waiter.abort();
                let joined = (&mut waiter).await;
                Some(joined)
            } else {
                tokio::time::sleep(budget.remaining(claw_api::BudgetPhase::Ordinary)).await;
                None
            };
            let cancelled_while_blocked = budget.is_cancelled();
            let still_blocked = runner.graph_write_diagnostics_for_owner(&owner).await;
            let before_prepared = store.load_action(run_id, "ledger").await;
            let before_graph = store.load(run_id).await;
            let ledger_unchanged = std::fs::read(&ledger_path).unwrap() == ledger_before;
            let retained = budget.snapshot().retained_work;
            let active = budget.active_work();
            let calls_while_blocked = calls.load(Ordering::Acquire);
            let _ = release.send(());
            let holder_joined = holder.await;
            let outcome = match cancelled {
                Some(joined) => Ok(joined),
                None => tokio::time::timeout(Duration::from_secs(5), &mut waiter).await,
            };
            if outcome.is_err() {
                waiter.abort();
                let _ = waiter.await;
                budget.cancel();
            }
            let settled = tokio::time::timeout(Duration::from_secs(5), async {
                while budget.active_work() != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            // Always release the real writer before asserting the blocked window.
            assert!(holder_joined.is_ok());
            assert!(settled.is_ok());
            assert!(blocked.is_ok());
            let still_blocked = still_blocked.unwrap();
            assert_eq!(still_blocked.writes.len(), 1);
            assert_eq!(
                still_blocked.writes[0].stage,
                GraphWriteStage::LedgerReservation
            );
            assert!(!still_blocked.writes[0].finished);
            assert_eq!(still_blocked.writes[0].run_id, run_id);
            assert_eq!(before_graph.unwrap().unwrap().sequence, previous.sequence);
            assert!(before_prepared.unwrap().is_none());
            assert!(ledger_unchanged);
            assert_eq!(active, 1);
            assert_eq!(cancelled_while_blocked, cancel_waiter);
            // A live waiter owns active work; only the abandoned waiter needs retention.
            assert_eq!(retained, if cancel_waiter { 1 } else { 0 });
            assert_eq!(calls_while_blocked, 0);
            if cancel_waiter {
                assert!(outcome.unwrap().unwrap_err().is_cancelled());
            } else {
                assert!(matches!(
                    outcome.unwrap().unwrap(),
                    crate::GraphOutcome::Failed(_)
                ));
            }
            assert_eq!(calls.load(Ordering::Acquire), 0);
            let saved = store.load(run_id).await.unwrap().unwrap();
            assert!(saved.status.is_terminal());
            assert_eq!(saved.owner.as_ref(), Some(&owner));
            let saved_budget = saved.state.budget.unwrap();
            assert_eq!(
                saved_budget.received_at_utc,
                original_budget.received_at_utc
            );
            assert_eq!(saved_budget.deadline_utc, original_budget.deadline_utc);
            assert_eq!(saved_budget.limits, original_budget.limits);
            assert_eq!(saved_budget.usage.tool_calls, 1);
            let failure = store.load_action(run_id, "ledger").await.unwrap().unwrap();
            assert_eq!(failure.phase, ToolActionPhase::FailedBeforeEffect);
            assert_eq!(
                failure.result_metadata.unwrap().state,
                if cancel_waiter {
                    claw_api::ExecutionState::Cancelled
                } else {
                    claw_api::ExecutionState::Denied
                },
            );
            assert_eq!(budget.snapshot().retained_work, 0);
            assert!(
                runner
                    .graph_write_diagnostics_for_owner(&owner)
                    .await
                    .unwrap()
                    .writes
                    .is_empty()
            );
            assert!(
                storage
                    .request_tail_status(&owner.trace_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .in_flight
                    .is_empty()
            );
            let records = storage.status().await.unwrap().reservation_records.unwrap();
            assert_eq!(records.ordinary_reservations, 0);
            assert_eq!(records.request_tails, 1);
            assert_eq!(records.in_flight_allocations, 0);
            storage.release_request_tail(&owner.trace_id).await.unwrap();
            assert_eq!(storage.status().await.unwrap().reservations, 0);
            store.close().await;
            manager.close().await;
        }
    }

    #[tokio::test]
    async fn managed_graph_reservation_deadline_does_not_dispatch_and_keeps_original_budget() {
        let (_directory, manager, store, limiter) = managed_graph_fixture().await;
        let store = Arc::new(store);
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = managed_graph_test_runner(Arc::clone(&store), &calls);
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "deadline-request".into(),
            trace_id: "deadline-trace".into(),
        };
        let mut limits = claw_api::ResourceLimits::default();
        // Shorten this fixture's ordinary window while retaining the full recovery reserve.
        limits.run.max_duration_ms = 8_000;
        let budget = claw_api::TaskBudget::new(limits, std::time::Instant::now()).unwrap();
        let original_budget = budget.checkpoint().unwrap();
        let run_id = "agent:deadline-trace:tool:deadline";
        let started = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Start {
                    run_id: run_id.into(),
                    thread_id: owner.trace_id.clone(),
                    goal: "expire while reserving the graph write".into(),
                    action: claw_api::Action::new(
                        "deadline",
                        claw_api::ActionKind::Custom("managed-test".into()),
                        "managed-test",
                        serde_json::json!({}),
                    ),
                },
                Some(owner.clone()),
                budget.clone(),
            )
            .await;
        assert!(matches!(
            started,
            crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
        ));
        limiter.block_once.store(true, Ordering::Release);
        let mut waiter = {
            let runner = runner.clone();
            let owner = owner.clone();
            let budget = budget.clone();
            tokio::spawn(async move {
                runner
                    .command_with_owner_and_budget(
                        crate::GraphCommand::Resume {
                            run_id: run_id.into(),
                            approved: true,
                        },
                        Some(owner),
                        budget,
                    )
                    .await
            })
        };
        let entered =
            tokio::time::timeout(Duration::from_secs(5), limiter.entered.notified()).await;
        let blocked = runner.graph_write_diagnostics_for_owner(&owner).await;
        let before_prepared = tokio::time::timeout(
            Duration::from_secs(5),
            store.load_action(run_id, "deadline"),
        )
        .await;
        if entered.is_ok() {
            tokio::time::sleep(budget.remaining(claw_api::BudgetPhase::Ordinary)).await;
        }
        let remaining = budget.remaining(claw_api::BudgetPhase::Ordinary);
        let work_before_release = budget.active_work();
        limiter.release.notify_one();
        let outcome = tokio::time::timeout(Duration::from_secs(5), &mut waiter).await;
        if outcome.is_err() {
            waiter.abort();
            let _ = waiter.await;
            budget.cancel();
        }
        let settled = tokio::time::timeout(Duration::from_secs(5), async {
            while budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        // Settle the real worker before checking the captured deadline window.
        assert!(entered.is_ok());
        assert!(settled.is_ok());
        assert_eq!(
            blocked.unwrap().writes[0].stage,
            GraphWriteStage::LedgerReservation
        );
        assert_eq!(remaining, Duration::ZERO);
        assert_eq!(work_before_release, 1);
        assert!(before_prepared.unwrap().unwrap().is_none());
        assert!(matches!(
            outcome.unwrap().unwrap(),
            crate::GraphOutcome::Failed(ref reason)
                if reason == "task budget expired before execution"
        ));
        assert_eq!(calls.load(Ordering::Acquire), 0);
        let failure = store
            .load_action(run_id, "deadline")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failure.phase, ToolActionPhase::FailedBeforeEffect);
        assert!(failure.output.unwrap().content.is_empty());
        assert_eq!(
            failure.error.unwrap().message,
            "task budget expired before execution"
        );
        assert_eq!(
            failure.result_metadata.unwrap().state,
            claw_api::ExecutionState::Denied
        );
        let saved = store.load(run_id).await.unwrap().unwrap();
        assert_eq!(saved.status, RunStatus::Failed);
        assert_eq!(saved.owner.as_ref(), Some(&owner));
        let saved_budget = saved.state.budget.unwrap();
        assert_eq!(
            saved_budget.received_at_utc,
            original_budget.received_at_utc
        );
        assert_eq!(saved_budget.deadline_utc, original_budget.deadline_utc);
        assert_eq!(saved_budget.limits, original_budget.limits);
        assert_eq!(saved_budget.usage.tool_calls, 1);
        assert_eq!(budget.snapshot().retained_work, 0);
        assert!(
            runner
                .graph_write_diagnostics_for_owner(&owner)
                .await
                .unwrap()
                .writes
                .is_empty()
        );
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_graph_receipt_waiter_cancel_retains_committed_graph_and_work() {
        let (_directory, manager, store, limiter) = managed_graph_fixture().await;
        let store = Arc::new(store);
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = managed_graph_test_runner(Arc::clone(&store), &calls);
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "receipt-request".into(),
            trace_id: "receipt-trace".into(),
        };
        let budget = task_budget();
        let run_id = "agent:receipt-trace:tool:receipt";
        let started = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Start {
                    run_id: run_id.into(),
                    thread_id: owner.trace_id.clone(),
                    goal: "cancel the waiter after graph COMMIT".into(),
                    action: claw_api::Action::new(
                        "receipt",
                        claw_api::ActionKind::Custom("managed-test".into()),
                        "managed-test",
                        serde_json::json!({}),
                    ),
                },
                Some(owner.clone()),
                budget.clone(),
            )
            .await;
        assert!(matches!(
            started,
            crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
        ));
        let previous = store.load(run_id).await.unwrap().unwrap();
        let committed_before = limiter.counts.committed.load(Ordering::Acquire);
        let released_before = limiter.counts.released.load(Ordering::Acquire);
        limiter
            .counts
            .settlement_block_once
            .store(true, Ordering::Release);
        let waiter = {
            let runner = runner.clone();
            let owner = owner.clone();
            let budget = budget.clone();
            tokio::spawn(async move {
                runner
                    .command_with_owner_and_budget(
                        crate::GraphCommand::Resume {
                            run_id: run_id.into(),
                            approved: true,
                        },
                        Some(owner),
                        budget,
                    )
                    .await
            })
        };
        let entered = tokio::time::timeout(
            Duration::from_secs(5),
            limiter.counts.settlement_entered.notified(),
        )
        .await;
        let committed = tokio::time::timeout(Duration::from_secs(5), store.load(run_id)).await;
        let prepared =
            tokio::time::timeout(Duration::from_secs(5), store.load_action(run_id, "receipt"))
                .await;
        let during_write = runner.graph_write_diagnostics_for_owner(&owner).await;
        let unacknowledged = limiter.counts.committed.load(Ordering::Acquire);
        waiter.abort();
        let joined = waiter.await;
        budget.cancel();
        let retained_work = budget.active_work();
        let retained = budget.snapshot().retained_work;
        let after_abort = runner.graph_write_diagnostics_for_owner(&owner).await;
        let released_while_blocked = limiter.counts.released.load(Ordering::Acquire);
        limiter.counts.settlement_release.notify_one();
        let settled = tokio::time::timeout(Duration::from_secs(5), async {
            while budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        // Release the receipt barrier and finish the writer before asserting its persisted state.
        assert!(entered.is_ok());
        assert!(settled.is_ok());
        assert!(joined.unwrap_err().is_cancelled());
        let committed = committed.unwrap().unwrap().unwrap();
        assert!(committed.sequence > previous.sequence);
        assert_eq!(committed.owner.as_ref(), Some(&owner));
        assert_eq!(committed.status, RunStatus::Running);
        assert_eq!(committed.state.budget.unwrap().usage.tool_calls, 1);
        let prepared = prepared.unwrap().unwrap().unwrap();
        assert_eq!(prepared.phase, ToolActionPhase::Prepared);
        assert!(prepared.output.is_none());
        assert!(prepared.error.is_none());
        assert_eq!(
            during_write.unwrap().writes[0].stage,
            GraphWriteStage::WalSettlement
        );
        assert_eq!(
            after_abort.unwrap().writes[0].stage,
            GraphWriteStage::WalSettlement
        );
        assert_eq!(unacknowledged, committed_before);
        assert_eq!(released_while_blocked, released_before);
        assert_eq!(retained_work, 1);
        assert_eq!(retained, 1);
        assert_eq!(budget.snapshot().retained_work, 0);
        assert_eq!(calls.load(Ordering::Acquire), 0);
        let failure = store.load_action(run_id, "receipt").await.unwrap().unwrap();
        assert_eq!(failure.phase, ToolActionPhase::FailedBeforeEffect);
        assert!(failure.output.unwrap().content.is_empty());
        assert_eq!(
            failure.error.unwrap().message,
            "task budget expired before execution"
        );
        assert_eq!(
            failure.result_metadata.unwrap().state,
            claw_api::ExecutionState::Cancelled
        );
        assert!(
            store
                .load(run_id)
                .await
                .unwrap()
                .unwrap()
                .status
                .is_terminal()
        );
        assert!(
            runner
                .graph_write_diagnostics_for_owner(&owner)
                .await
                .unwrap()
                .writes
                .is_empty()
        );
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_graph_runner_uses_original_trace_for_actions_and_cancel() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;
        use std::sync::atomic::AtomicBool;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("graph.sqlite3");
        let limits = claw_api::budget::StorageLimits::default();
        let vfs = WalVfsDatabase::register(
            &path,
            WalDatabase::Graph,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let request_limiter = Arc::new(GraphRequestLimiter {
            counts: Arc::clone(&counts),
            traces: std::sync::Mutex::new(Vec::new()),
            block_once: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let limiter: Arc<dyn StorageLimiter> = request_limiter.clone();
        let manager = CheckpointManager::open_with_managed_storage(
            &path,
            &limits,
            Arc::clone(&limiter),
            vfs.clone(),
        )
        .await
        .unwrap();
        let store = Arc::new(
            SqliteCheckpointStore::from_shared_pool(
                manager.shared_pool(),
                &path,
                &limits,
                Arc::clone(&limiter),
                Some(vfs.clone()),
            )
            .await
            .unwrap(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = claw_tools::ToolRegistry::new();
        registry
            .register(ManagedGraphTestTool(Arc::clone(&calls)))
            .unwrap();
        let runner = crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::new(
                registry,
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        );
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        let budget = task_budget();
        let run_id = "agent:original-trace:tool:call";
        let action = claw_api::Action::new(
            "call",
            claw_api::ActionKind::Custom("managed-test".into()),
            "managed-test",
            serde_json::json!({}),
        );
        let start = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Start {
                    run_id: run_id.into(),
                    thread_id: owner.trace_id.clone(),
                    goal: "test".into(),
                    action,
                },
                Some(owner.clone()),
                budget.clone(),
            )
            .await;
        assert!(matches!(
            start,
            crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
        ));
        let rejected = ToolActionRecord {
            result_metadata: None,
            run_id: run_id.into(),
            action_id: "call".into(),
            tool_name: "managed-test".into(),
            idempotency_key: "owner-mismatch".into(),
            semantics: claw_api::ToolSemantics::default(),
            phase: ToolActionPhase::Prepared,
            output: None,
            error: None,
            updated_at: chrono::Utc::now(),
            recovery: None,
        };
        let data = serde_json::to_vec(&rejected).unwrap();
        let mut other_owner = owner.clone();
        other_owner.request_id = "another-request".into();
        let released_before = counts.released.load(Ordering::Acquire);
        let reservation = reserve_managed_graph_request(
            limiter.as_ref(),
            &owner.trace_id,
            data.len(),
            false,
            true,
            false,
        )
        .await
        .unwrap();
        let operation_guard = store.lock_operation().await.unwrap();
        let write_guard = store.write_gate.lock().await;
        let mut connection = claw_memory::sqlite::ManagedWalConnection::bind(
            manager.shared_pool(),
            vfs.clone(),
            reservation,
        )
        .await
        .unwrap();
        let outcome = {
            let (connection, _) = connection.parts().unwrap();
            SqliteCheckpointStore::save_owned_action_transaction(
                connection,
                &rejected,
                Some(&other_owner),
                data,
                None,
            )
            .await
        };
        assert!(settle_graph_transaction(connection, outcome).await.is_err());
        assert_eq!(counts.released.load(Ordering::Acquire), released_before + 1);
        assert!(store.load_action(run_id, "call").await.unwrap().is_none());
        assert_eq!(calls.load(Ordering::Acquire), 0);
        drop(write_guard);
        drop(operation_guard);
        let completed = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Resume {
                    run_id: run_id.into(),
                    approved: true,
                },
                Some(owner.clone()),
                budget,
            )
            .await;
        assert!(matches!(completed, crate::GraphOutcome::Completed(_)));
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert_eq!(
            store
                .load_action(run_id, "call")
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Committed
        );

        let cancel_id = "agent:original-trace:tool:cancel";
        let action = claw_api::Action::new(
            "cancel",
            claw_api::ActionKind::Custom("managed-test".into()),
            "managed-test",
            serde_json::json!({}),
        );
        let start = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Start {
                    run_id: cancel_id.into(),
                    thread_id: owner.trace_id.clone(),
                    goal: "cancel".into(),
                    action,
                },
                Some(owner.clone()),
                task_budget(),
            )
            .await;
        assert!(matches!(
            start,
            crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
        ));
        let expired = claw_api::TaskBudget::new(
            claw_api::ResourceLimits::default(),
            std::time::Instant::now() - Duration::from_secs(60),
        )
        .unwrap();
        let cancelled = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Cancel {
                    run_id: cancel_id.into(),
                    reason: "rejected".into(),
                },
                Some(owner.clone()),
                expired,
            )
            .await;
        assert!(matches!(cancelled, crate::GraphOutcome::Cancelled));
        assert_eq!(
            store.load(cancel_id).await.unwrap().unwrap().status,
            RunStatus::Cancelled
        );
        assert_eq!(calls.load(Ordering::Acquire), 1);
        let blocked_id = "agent:original-trace:tool:blocked";
        let blocked_budget = task_budget();
        let started = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Start {
                    run_id: blocked_id.into(),
                    thread_id: owner.trace_id.clone(),
                    goal: "cancel a blocked write".into(),
                    action: claw_api::Action::new(
                        "blocked",
                        claw_api::ActionKind::Custom("managed-test".into()),
                        "managed-test",
                        serde_json::json!({}),
                    ),
                },
                Some(owner.clone()),
                blocked_budget.clone(),
            )
            .await;
        assert!(matches!(
            started,
            crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
        ));
        let write_gate = Arc::clone(&store.write_gate).lock_owned().await;
        request_limiter.block_once.store(true, Ordering::Release);
        let mut waiter = {
            let runner = runner.clone();
            let owner = owner.clone();
            let budget = blocked_budget.clone();
            tokio::spawn(async move {
                runner
                    .command_with_owner_and_budget(
                        crate::GraphCommand::Resume {
                            run_id: blocked_id.into(),
                            approved: true,
                        },
                        Some(owner),
                        budget,
                    )
                    .await
            })
        };
        let reserved_before = counts.reserved.load(Ordering::Acquire);
        let gate_phase = wait_for_graph_write_stage(
            &runner,
            &owner,
            blocked_id,
            GraphWriteStage::GraphWriteLock,
        )
        .await;
        let diagnostic_reserved = counts.reserved.load(Ordering::Acquire);
        drop(write_gate);
        let reservation_entered =
            tokio::time::timeout(Duration::from_secs(5), request_limiter.entered.notified()).await;
        let reservation_phase = runner.graph_write_diagnostics_for_owner(&owner).await;
        waiter.abort();
        let joined = (&mut waiter).await;
        blocked_budget.cancel();
        let work_retained = blocked_budget.active_work();
        let after_abort = runner.graph_write_diagnostics_for_owner(&owner).await;
        request_limiter.block_once.store(false, Ordering::Release);
        request_limiter.release.notify_one();
        let settled = tokio::time::timeout(Duration::from_secs(5), async {
            while blocked_budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        // Release both barriers and join the waiter before asserting the captured phases.
        assert!(settled.is_ok());
        assert!(joined.unwrap_err().is_cancelled());
        assert_eq!(
            reserved_before, diagnostic_reserved,
            "reading a graph lock wait must not reserve storage"
        );
        assert_eq!(gate_phase.unwrap().action_id.as_deref(), Some("blocked"));
        assert!(reservation_entered.is_ok());
        assert_eq!(
            reservation_phase.unwrap().writes[0].stage,
            GraphWriteStage::LedgerReservation
        );
        assert_eq!(
            after_abort.unwrap().writes[0].stage,
            GraphWriteStage::LedgerReservation
        );
        assert_eq!(work_retained, 1);
        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "cancelled write preparation must not dispatch the tool"
        );
        assert!(
            store
                .load(blocked_id)
                .await
                .unwrap()
                .unwrap()
                .status
                .is_terminal()
        );
        assert!(
            runner
                .graph_write_diagnostics_for_owner(&owner)
                .await
                .unwrap()
                .writes
                .is_empty()
        );

        let begin_id = "agent:original-trace:tool:sqlite-begin";
        let begin_budget = task_budget();
        let started = runner
            .command_with_owner_and_budget(
                crate::GraphCommand::Start {
                    run_id: begin_id.into(),
                    thread_id: owner.trace_id.clone(),
                    goal: "SQLite contention".into(),
                    action: claw_api::Action::new(
                        "sqlite-begin",
                        claw_api::ActionKind::Custom("managed-test".into()),
                        "managed-test",
                        serde_json::json!({}),
                    ),
                },
                Some(owner.clone()),
                begin_budget.clone(),
            )
            .await;
        assert!(matches!(
            started,
            crate::GraphOutcome::Interrupted(crate::Interrupt::Confirmation { .. })
        ));
        let reservation =
            reserve_managed_graph_request(limiter.as_ref(), &owner.trace_id, 1, false, true, false)
                .await
                .unwrap();
        let mut blocker = claw_memory::sqlite::ManagedWalConnection::bind(
            manager.shared_pool(),
            vfs,
            reservation,
        )
        .await
        .unwrap();
        let transaction = blocker
            .parts()
            .unwrap()
            .0
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap();
        let mut waiter = {
            let runner = runner.clone();
            let owner = owner.clone();
            let budget = begin_budget.clone();
            tokio::spawn(async move {
                runner
                    .command_with_owner_and_budget(
                        crate::GraphCommand::Resume {
                            run_id: begin_id.into(),
                            approved: true,
                        },
                        Some(owner),
                        budget,
                    )
                    .await
            })
        };
        let begin_phase =
            wait_for_graph_write_stage(&runner, &owner, begin_id, GraphWriteStage::SqliteBegin)
                .await;
        transaction.rollback().await.unwrap();
        blocker
            .finish(claw_memory::sqlite::ManagedWalOutcome::RolledBack)
            .await
            .unwrap();
        let completed = tokio::time::timeout(Duration::from_secs(5), &mut waiter).await;
        if completed.is_err() {
            waiter.abort();
            let _ = waiter.await;
            begin_budget.cancel();
            tokio::time::timeout(Duration::from_secs(5), async {
                while begin_budget.active_work() != 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        let begin_phase = begin_phase.unwrap();
        assert!(
            !begin_phase
                .stages
                .iter()
                .any(|phase| phase.stage == GraphWriteStage::SqliteCommit)
        );
        assert!(matches!(
            completed.unwrap().unwrap(),
            crate::GraphOutcome::Completed(_)
        ));
        assert_eq!(calls.load(Ordering::Acquire), 2);
        assert_eq!(
            store
                .load_action(begin_id, "sqlite-begin")
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Committed
        );
        {
            let traces = request_limiter.traces.lock().unwrap();
            assert!(!traces.is_empty());
            assert!(traces.iter().all(|trace| trace == "original-trace"));
        }
        store.close().await;
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_graph_collection_keeps_locks_after_waiter_cancel_and_returns_budget() {
        use claw_api::storage_budget::WalDatabase;
        use claw_memory::sqlite_vfs::WalVfsDatabase;
        use std::sync::atomic::AtomicBool;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("graph.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE graph_runs (run_id TEXT PRIMARY KEY, data BLOB NOT NULL, owner_namespace TEXT, owner_trace_id TEXT)")
            .execute(&mut connection).await.unwrap();
        connection.close().await.unwrap();
        let vfs = WalVfsDatabase::register(&path, WalDatabase::Graph, 32 * 1024 * 1024).unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(vfs.options(options))
            .await
            .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let blocking = Arc::new(BlockingGraphLimiter {
            inner: GraphSchemaLimiter(Arc::clone(&counts)),
            block_once: AtomicBool::new(true),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let limiter: Arc<dyn StorageLimiter> = blocking.clone();
        let store = Arc::new(SqliteCheckpointStore {
            pool,
            max_steps: 64,
            write_gate: Arc::new(Mutex::new(())),
            operation_lock: Some(FileLock::for_database(&path, LockKind::Operations).unwrap()),
            execution_lock: Some(FileLock::for_database(&path, LockKind::Execution).unwrap()),
            lifecycle_guard: Mutex::new(None),
            database_identity: None,
            storage_limiter: OnceLock::from(limiter),
            wal_vfs: OnceLock::from(vfs),
            managed_wal_transaction_growth_bytes: Some(2 * 1024 * 1024),
        });
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        let mut unguarded = CollectionBudget::new();
        assert!(
            store
                .collect_owned_run_bounded(&owner, "missing", &mut unguarded)
                .await
                .is_err()
        );
        assert!(
            store
                .purge_collected_run_bounded(&owner, "missing", &mut unguarded)
                .await
                .is_err()
        );
        assert_eq!(unguarded.graphs, 16);

        let maintenance_gate = crate::file_lock::MaintenanceGate::for_database(&path).unwrap();
        let run_lock = Arc::new(Mutex::new(()));
        let guards = Arc::new(GraphCollectionGuards::new(
            Arc::new(store.try_collection_lock().await.unwrap().unwrap()),
            maintenance_gate.try_start().await.unwrap().unwrap(),
            vec![Arc::clone(&run_lock).lock_owned().await],
        ));
        let weak_guards = Arc::downgrade(&guards);
        let waiter = {
            let store = Arc::clone(&store);
            let owner = owner.clone();
            tokio::spawn(async move {
                let mut budget = CollectionBudget::new();
                store
                    .collect_owned_run_bounded_guarded(&owner, "missing", &mut budget, guards)
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), blocking.entered.notified())
            .await
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert!(weak_guards.upgrade().is_some());
        assert!(maintenance_gate.try_start().await.unwrap().is_none());
        assert!(store.try_collection_lock().await.unwrap().is_none());
        assert!(run_lock.try_lock().is_err());
        blocking.release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while weak_guards.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(counts.released.load(Ordering::Acquire), 1);

        let guards = Arc::new(GraphCollectionGuards::new(
            Arc::new(store.try_collection_lock().await.unwrap().unwrap()),
            maintenance_gate.try_start().await.unwrap().unwrap(),
            vec![Arc::clone(&run_lock).lock_owned().await],
        ));
        let mut budget = CollectionBudget::new();
        assert!(
            store
                .purge_collected_run_bounded_guarded(
                    &owner,
                    "missing",
                    &mut budget,
                    Arc::clone(&guards)
                )
                .await
                .unwrap()
        );
        assert_eq!(budget.graphs, 15);
        assert!(
            store
                .collect_owned_run_bounded_guarded(&owner, "missing", &mut budget, guards)
                .await
                .is_err()
        );
        assert_eq!(budget.graphs, 14);
        assert_eq!(counts.committed.load(Ordering::Acquire), 1);
        assert_eq!(counts.released.load(Ordering::Acquire), 2);
        store.close().await;
    }

    #[tokio::test]
    async fn action_write_checks_durable_graph_owner_and_preserves_legacy_unknown() {
        let store = SqliteCheckpointStore::new("sqlite::memory:").await.unwrap();
        let owner = GraphOwner {
            namespace: "runtime".into(),
            thread_id: "thread".into(),
            request_id: "request".into(),
            trace_id: "original-trace".into(),
        };
        let action = claw_api::Action::new(
            "call",
            claw_api::ActionKind::Custom("test".into()),
            "test",
            serde_json::json!({}),
        );
        let now = chrono::Utc::now();
        let graph = GraphCheckpoint {
            graph_version: crate::GRAPH_VERSION,
            run_id: "agent:original-trace:tool:call".into(),
            thread_id: owner.trace_id.clone(),
            status: RunStatus::Running,
            current_node: NodeId::ExecuteTool,
            sequence: 1,
            state: crate::GraphState {
                skill_plan: None,
                goal: "check owner".into(),
                action: action.clone(),
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: None,
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: Some(owner.clone()),
            collected: false,
        };
        let step = GraphStep {
            run_id: graph.run_id.clone(),
            sequence: 1,
            node: NodeId::ExecuteTool,
            status: RunStatus::Running,
            action_id: action.id.clone(),
            idempotency_key: "owner-key".into(),
            committed: false,
            created_at: now,
        };
        store.save(&graph, &step, None).await.unwrap();
        let record = ToolActionRecord {
            result_metadata: None,
            run_id: graph.run_id.clone(),
            action_id: action.id.clone(),
            tool_name: action.name.clone(),
            idempotency_key: "owner-key".into(),
            semantics: claw_api::ToolSemantics::default(),
            phase: ToolActionPhase::Prepared,
            output: None,
            error: None,
            updated_at: now,
            recovery: None,
        };
        let mut other = owner.clone();
        other.trace_id = "different-trace".into();
        assert!(
            store
                .save_action_for_owner(&record, Some(&other), None)
                .await
                .is_err()
        );
        assert!(
            store
                .load_action(&graph.run_id, &action.id)
                .await
                .unwrap()
                .is_none()
        );
        store
            .save_action_for_owner(&record, Some(&owner), None)
            .await
            .unwrap();
        assert_eq!(
            store
                .load_action(&graph.run_id, &action.id)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Prepared
        );

        sqlx::query("UPDATE graph_runs SET owner_trace_id = ? WHERE run_id = ?")
            .bind("different-trace")
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        let mut later = record.clone();
        later.phase = ToolActionPhase::Committed;
        assert!(
            store
                .save_action_for_owner(&later, Some(&owner), None)
                .await
                .is_err()
        );
        assert_eq!(
            store
                .load_action(&graph.run_id, &action.id)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Prepared
        );

        sqlx::query("UPDATE graph_runs SET owner_trace_id = ?, data = ? WHERE run_id = ?")
            .bind(&owner.trace_id)
            .bind(vec![b'x'; 256 * 1024 + 1])
            .bind(&graph.run_id)
            .execute(&store.pool)
            .await
            .unwrap();
        let error = store
            .save_action_for_owner(&later, Some(&owner), None)
            .await
            .unwrap_err();
        assert!(matches!(error, ClawError::ResourceLimit(_)));
        assert_eq!(
            store
                .load_action(&graph.run_id, &action.id)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Prepared
        );

        let mut legacy = graph.clone();
        legacy.run_id = "legacy-run".into();
        legacy.thread_id = "legacy-thread".into();
        legacy.owner = None;
        let mut legacy_step = step.clone();
        legacy_step.run_id = legacy.run_id.clone();
        store.save(&legacy, &legacy_step, None).await.unwrap();
        let mut legacy_record = record;
        legacy_record.run_id = legacy.run_id.clone();
        store
            .save_action_for_owner(&legacy_record, None, None)
            .await
            .unwrap();
        assert!(
            store
                .load_action(&legacy.run_id, &action.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .save_action_for_owner(&legacy_record, Some(&owner), None)
                .await
                .is_err()
        );
        let directory = tempfile::tempdir().unwrap();
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &directory.path().join("graph.sqlite3"),
            claw_api::storage_budget::WalDatabase::Graph,
            32 * 1024 * 1024,
        )
        .unwrap();
        assert!(store.wal_vfs.set(vfs).is_ok());
        let error = store.save(&graph, &step, None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("managed graph request work is unavailable")
        );
        let error = store
            .save_action_for_owner(&legacy_record, Some(&owner), None)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("managed action request work is unavailable")
        );
        legacy.status = RunStatus::Completed;
        assert!(store.save(&legacy, &legacy_step, None).await.is_err());
        assert_eq!(
            store.load(&legacy.run_id).await.unwrap().unwrap().status,
            RunStatus::Running
        );
    }

    async fn file_manager() -> (
        tempfile::TempDir,
        Arc<CheckpointManager>,
        Arc<ReservationCounts>,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("checkpoint.sqlite3");
        let options = SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(true);
        let manager = Arc::new(
            CheckpointManager::open_with_options(options, Some(database), None, None)
                .await
                .unwrap(),
        );
        let counts = Arc::new(ReservationCounts::default());
        manager
            .bind_storage_limiter(Arc::new(CountingLimiter(Arc::clone(&counts))))
            .unwrap();
        (directory, manager, counts)
    }

    async fn hold_operation(directory: &tempfile::TempDir) -> File {
        FileLock::for_database(
            &directory.path().join("checkpoint.sqlite3"),
            LockKind::Operations,
        )
        .unwrap()
        .try_exclusive()
        .await
        .unwrap()
        .expect("exclusive operation lock")
    }

    fn task_budget() -> claw_api::TaskBudget {
        claw_api::TaskBudget::new(
            claw_api::ResourceLimits::default(),
            std::time::Instant::now(),
        )
        .unwrap()
    }

    fn completed_checkpoint(trace_id: &str) -> AgentCheckpoint {
        let mut checkpoint = sample_checkpoint(trace_id, 1);
        checkpoint.phase = AgentCheckpointPhase::Completed;
        checkpoint.final_response = Some("done".to_string());
        checkpoint
    }

    async fn wait_for_contention(manager: &CheckpointManager) {
        tokio::time::timeout(
            Duration::from_secs(5),
            manager.wait_for_completed_lock_contention(),
        )
        .await
        .expect("completed checkpoint did not encounter the operation lock");
    }

    async fn test_manager() -> CheckpointManager {
        CheckpointManager::new("sqlite::memory:")
            .await
            .expect("failed to create checkpoint manager")
    }

    #[test]
    fn database_path_parser_excludes_memory_and_query_parameters() {
        assert_eq!(
            database_path_from_url("sqlite://C:/runtime/state.db?mode=rwc"),
            Some(PathBuf::from("C:/runtime/state.db"))
        );
        assert_eq!(database_path_from_url("sqlite::memory:"), None);
        assert_eq!(database_path_from_url("sqlite://named?mode=memory"), None);
        assert_eq!(
            database_path_from_url("sqlite://named?%6dode=%6demory"),
            None
        );
        assert_eq!(
            database_path_from_url("sqlite://C:/runtime/my%20db.sqlite"),
            Some(PathBuf::from("C:/runtime/my db.sqlite"))
        );
        assert_eq!(
            database_path_from_url("sqlite://C:/runtime/my%3Fdb%23.sqlite"),
            Some(PathBuf::from("C:/runtime/my?db#.sqlite"))
        );
        assert_eq!(database_path_from_url("postgres://localhost/state"), None);
    }

    fn sample_checkpoint(trace_id: &str, iteration: u32) -> AgentCheckpoint {
        AgentCheckpoint {
            tool_call: None,
            skill_invocations: None,
            version: AGENT_CHECKPOINT_VERSION,
            trace_id: trace_id.to_string(),
            user_message: "test query".to_string(),
            input_parts: Vec::new(),
            messages: vec![Message {
                role: Role::User,
                content: "hello".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }],
            iteration,
            tool_calls_received: 0,
            phase: AgentCheckpointPhase::BeforeProvider,
            pending_tool_calls: Vec::new(),
            final_response: None,
            saved_at: "2026-01-01T00:00:00Z".to_string(),
            estimated_tokens: 100,
        }
    }

    #[tokio::test]
    async fn completed_waits_for_operation_before_reserving_storage() {
        let (directory, manager, counts) = file_manager().await;
        let exclusive = hold_operation(&directory).await;
        let budget = task_budget();
        let checkpoint = completed_checkpoint("wait-for-lock");
        let (signal, receiver) = watch::channel(false);
        drop(signal);
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .save_completed_with_budget(&checkpoint, &budget, Some(receiver))
                    .await
            }
        });
        wait_for_contention(&manager).await;
        assert!(!worker.is_finished());
        assert_eq!(counts.reserved.load(Ordering::Acquire), 0);
        drop(exclusive);
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .expect("completed save did not finish")
            .unwrap()
            .unwrap();
        let saved = manager.load("wait-for-lock").await.unwrap().unwrap();
        assert_eq!(saved.phase, AgentCheckpointPhase::Completed);
        assert_eq!(saved.final_response.as_deref(), Some("done"));
        assert_eq!(counts.reserved.load(Ordering::Acquire), 1);
        assert_eq!(counts.committed.load(Ordering::Acquire), 1);
        assert_eq!(counts.released.load(Ordering::Acquire), 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn completed_wait_cancelled_by_budget_or_watch_has_no_reservation() {
        for watch_cancel in [false, true] {
            let (directory, manager, counts) = file_manager().await;
            let exclusive = hold_operation(&directory).await;
            let budget = task_budget();
            let (signal, receiver) = watch::channel(false);
            let worker = tokio::spawn({
                let manager = Arc::clone(&manager);
                let budget = budget.clone();
                async move {
                    manager
                        .save_completed_with_budget(
                            &completed_checkpoint("cancel-wait"),
                            &budget,
                            watch_cancel.then_some(receiver),
                        )
                        .await
                }
            });
            wait_for_contention(&manager).await;
            if watch_cancel {
                signal.send_replace(true);
            } else {
                budget.cancel();
            }
            let error = tokio::time::timeout(Duration::from_secs(5), worker)
                .await
                .expect("cancelled checkpoint kept waiting")
                .unwrap()
                .unwrap_err();
            assert!(matches!(error, ClawError::Agent(ref text) if text == "run cancelled"));
            assert_eq!(counts.reserved.load(Ordering::Acquire), 0);
            assert!(manager.load("cancel-wait").await.unwrap().is_none());
            drop(exclusive);
            manager.close().await;
        }
    }

    #[tokio::test]
    async fn completed_wait_stops_at_original_recovery_deadline() {
        let (directory, manager, counts) = file_manager().await;
        let exclusive = hold_operation(&directory).await;
        let mut limits = claw_api::ResourceLimits::default();
        limits.run.max_duration_ms = 2_000;
        limits.recovery_reserved_ms = 1_000;
        let budget = claw_api::TaskBudget::new(limits, std::time::Instant::now()).unwrap();
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .save_completed_with_budget(&completed_checkpoint("deadline"), &budget, None)
                    .await
            }
        });
        wait_for_contention(&manager).await;
        let error = tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .expect("checkpoint wait exceeded its deadline")
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error,
            ClawError::ResourceLimit(ref text) if text == "checkpoint lock deadline expired"
        ));
        assert_eq!(counts.reserved.load(Ordering::Acquire), 0);
        assert!(manager.load("deadline").await.unwrap().is_none());
        drop(exclusive);
        manager.close().await;
    }

    #[tokio::test]
    async fn completed_wait_uses_recovery_deadline_and_rejects_other_phases() {
        let (_directory, manager, counts) = file_manager().await;
        let limits = claw_api::ResourceLimits {
            recovery_reserved_ms: 30_000,
            ..Default::default()
        };
        let received = std::time::Instant::now()
            .checked_sub(Duration::from_secs(6))
            .unwrap();
        let recovery = claw_api::TaskBudget::new(limits.clone(), received).unwrap();
        assert!(
            recovery
                .remaining(claw_api::BudgetPhase::Ordinary)
                .is_zero()
        );
        assert!(
            !recovery
                .remaining(claw_api::BudgetPhase::Recovery)
                .is_zero()
        );
        manager
            .save_completed_with_budget(&completed_checkpoint("recovery-time"), &recovery, None)
            .await
            .unwrap();
        let received = std::time::Instant::now()
            .checked_sub(Duration::from_secs(36))
            .unwrap();
        let expired = claw_api::TaskBudget::new(limits, received).unwrap();
        assert!(matches!(
            manager
                .save_completed_with_budget(&completed_checkpoint("expired"), &expired, None)
                .await,
            Err(ClawError::ResourceLimit(ref error)) if error == "checkpoint lock deadline expired"
        ));
        assert!(matches!(
            manager
                .save_completed_with_budget(&sample_checkpoint("not-completed", 0), &task_budget(), None)
                .await,
            Err(ClawError::Agent(ref error)) if error == "completed checkpoint required"
        ));
        let (_signal, cancelled) = watch::channel(true);
        assert!(matches!(
            manager
                .save_completed_with_budget(
                    &completed_checkpoint("already-cancelled"),
                    &task_budget(),
                    Some(cancelled),
                )
                .await,
            Err(ClawError::Agent(ref error)) if error == "run cancelled"
        ));
        assert_eq!(counts.reserved.load(Ordering::Acquire), 1);
        assert!(manager.load("expired").await.unwrap().is_none());
        assert!(manager.load("not-completed").await.unwrap().is_none());
        assert!(manager.load("already-cancelled").await.unwrap().is_none());
        manager.close().await;
    }

    #[tokio::test]
    async fn cancelled_after_reservation_releases_it_before_sql() {
        let (_directory, manager, counts) = file_manager().await;
        let gate = manager.write_gate.lock().await;
        let budget = task_budget();
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            let budget = budget.clone();
            async move {
                manager
                    .save_completed_with_budget(
                        &completed_checkpoint("cancel-reserved"),
                        &budget,
                        None,
                    )
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), counts.reserved_notify.notified())
            .await
            .expect("storage was not reserved");
        budget.cancel();
        drop(gate);
        let error = tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .expect("cancelled checkpoint did not finish")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(&error, ClawError::Agent(text) if text == "run cancelled"),
            "unexpected cancellation error: {error:?}"
        );
        assert_eq!(counts.reserved.load(Ordering::Acquire), 1);
        assert_eq!(counts.released.load(Ordering::Acquire), 1);
        assert_eq!(counts.committed.load(Ordering::Acquire), 0);
        assert!(manager.load("cancel-reserved").await.unwrap().is_none());
        manager.close().await;
    }

    #[tokio::test]
    async fn completed_wait_returns_non_busy_io_error() {
        let (directory, manager, counts) = file_manager().await;
        std::fs::create_dir(
            directory
                .path()
                .join("checkpoint.sqlite3.claw-operations.lock"),
        )
        .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            manager.save_completed_with_budget(
                &completed_checkpoint("io-error"),
                &task_budget(),
                None,
            ),
        )
        .await
        .expect("non-Busy error was retried");
        assert!(matches!(result, Err(ClawError::Io(_))));
        assert_eq!(counts.reserved.load(Ordering::Acquire), 0);
        assert!(manager.load("io-error").await.unwrap().is_none());
        manager.close().await;
    }

    #[tokio::test]
    async fn ordinary_save_still_fails_immediately_when_operation_is_locked() {
        let (directory, manager, counts) = file_manager().await;
        let exclusive = hold_operation(&directory).await;
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            manager.save(&completed_checkpoint("ordinary-save")),
        )
        .await
        .expect("ordinary save unexpectedly waited");
        assert!(
            matches!(&result, Err(ClawError::Busy { scope, .. }) if scope == "database_lock"),
            "unexpected operation-lock result: {result:?}"
        );
        assert_eq!(counts.reserved.load(Ordering::Acquire), 1);
        assert_eq!(counts.released.load(Ordering::Acquire), 1);
        assert!(manager.load("ordinary-save").await.unwrap().is_none());
        drop(exclusive);
        manager.close().await;
    }

    #[tokio::test]
    async fn checkpoint_sql_error_keeps_unknown_reservation() {
        let (_directory, manager, counts) = file_manager().await;
        sqlx::query(
            "CREATE TRIGGER reject_checkpoint BEFORE INSERT ON checkpoints \
             BEGIN SELECT RAISE(ABORT, 'checkpoint test failure'); END",
        )
        .execute(&manager.pool)
        .await
        .unwrap();
        let error = manager
            .save(&completed_checkpoint("sql-error"))
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            ClawError::Execution(message)
                if message.contains("write outcome is uncertain")
                    && message.contains("checkpoint test failure")
        ));
        assert_eq!(counts.reserved.load(Ordering::Acquire), 1);
        assert_eq!(counts.released.load(Ordering::Acquire), 0);
        assert_eq!(counts.committed.load(Ordering::Acquire), 0);
        assert!(manager.load("sql-error").await.unwrap().is_none());
        manager.close().await;
    }

    #[tokio::test]
    async fn completed_wait_respects_operation_lock_in_another_process() {
        const DATABASE_ENV: &str = "CLAW_COMPLETED_CHECKPOINT_TEST_DATABASE";
        const READY: &str = "completed-checkpoint-exclusive-ready";
        if let Some(database) = std::env::var_os(DATABASE_ENV) {
            use std::io::Write;
            let _exclusive =
                FileLock::for_database(std::path::Path::new(&database), LockKind::Operations)
                    .unwrap()
                    .try_exclusive()
                    .await
                    .unwrap()
                    .expect("child operation lock");
            println!("{READY}");
            std::io::stdout().flush().unwrap();
            let mut release = String::new();
            std::io::stdin().read_line(&mut release).unwrap();
            return;
        }

        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (directory, manager, counts) = file_manager().await;
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "checkpoint::tests::completed_wait_respects_operation_lock_in_another_process",
                "--nocapture",
            ])
            .env(DATABASE_ENV, directory.path().join("checkpoint.sqlite3"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert_ne!(output.read_line(&mut line).await.unwrap(), 0);
                if line.contains(READY) {
                    break;
                }
            }
        })
        .await
        .expect("child did not acquire the operation lock");
        let worker = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .save_completed_with_budget(
                        &completed_checkpoint("cross-process"),
                        &task_budget(),
                        None,
                    )
                    .await
            }
        });
        wait_for_contention(&manager).await;
        assert!(!worker.is_finished());
        assert_eq!(counts.reserved.load(Ordering::Acquire), 0);
        assert!(manager.load("cross-process").await.unwrap().is_none());
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"release\n")
            .await
            .unwrap();
        drop(child.stdin.take());
        tokio::time::timeout(Duration::from_secs(10), worker)
            .await
            .expect("completed save did not finish after child release")
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(10), child.wait())
                .await
                .expect("child did not exit")
                .unwrap()
                .success()
        );
        assert!(manager.load("cross-process").await.unwrap().is_some());
        assert_eq!(counts.committed.load(Ordering::Acquire), 1);
        manager.close().await;
    }

    #[tokio::test]
    async fn test_save_and_load() {
        let mgr = test_manager().await;
        let cp = sample_checkpoint("trace-1", 3);
        mgr.save(&cp).await.unwrap();

        let loaded = mgr.load("trace-1").await.unwrap().unwrap();
        assert_eq!(loaded.trace_id, "trace-1");
        assert_eq!(loaded.iteration, 3);
        assert_eq!(loaded.messages.len(), 1);
    }

    #[tokio::test]
    async fn test_load_nonexistent() {
        let mgr = test_manager().await;
        let result = mgr.load("nonexistent").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_overwrite_checkpoint() {
        let mgr = test_manager().await;
        mgr.save(&sample_checkpoint("trace-1", 1)).await.unwrap();
        mgr.save(&sample_checkpoint("trace-1", 5)).await.unwrap();

        let loaded = mgr.load("trace-1").await.unwrap().unwrap();
        assert_eq!(loaded.iteration, 5);
    }

    #[tokio::test]
    async fn test_has_checkpoint() {
        let mgr = test_manager().await;
        assert!(!mgr.has_checkpoint("trace-1").await.unwrap());

        mgr.save(&sample_checkpoint("trace-1", 0)).await.unwrap();
        assert!(mgr.has_checkpoint("trace-1").await.unwrap());
    }

    #[tokio::test]
    async fn test_clear() {
        let mgr = test_manager().await;
        mgr.save(&sample_checkpoint("trace-1", 0)).await.unwrap();
        assert!(mgr.has_checkpoint("trace-1").await.unwrap());

        mgr.clear("trace-1").await.unwrap();
        assert!(!mgr.has_checkpoint("trace-1").await.unwrap());
    }

    #[tokio::test]
    async fn test_clear_nonexistent() {
        let mgr = test_manager().await;
        // Should not error
        mgr.clear("nonexistent").await.unwrap();
    }

    #[tokio::test]
    async fn test_clear_all() {
        let mgr = test_manager().await;
        mgr.save(&sample_checkpoint("a", 0)).await.unwrap();
        mgr.save(&sample_checkpoint("b", 1)).await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 2);

        mgr.clear_all().await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_list() {
        let mgr = test_manager().await;
        mgr.save(&sample_checkpoint("trace-1", 0)).await.unwrap();
        mgr.save(&sample_checkpoint("trace-2", 1)).await.unwrap();

        let list = mgr.list().await.unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.contains(&"trace-1".to_string()));
        assert!(list.contains(&"trace-2".to_string()));
    }

    #[tokio::test]
    async fn list_pending_returns_recoverable_payloads() {
        let mgr = test_manager().await;
        mgr.save(&sample_checkpoint("cli-first", 0)).await.unwrap();
        mgr.save(&sample_checkpoint("gui-second", 1)).await.unwrap();

        let pending = mgr.list_pending().await.unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().any(|item| item.trace_id == "cli-first"));
        assert!(pending.iter().any(|item| item.trace_id == "gui-second"));
    }

    #[tokio::test]
    async fn completed_tombstones_are_not_reported_as_pending() {
        let mgr = test_manager().await;
        let mut completed = sample_checkpoint("completed", 1);
        completed.phase = AgentCheckpointPhase::Completed;
        completed.final_response = Some("done".to_string());
        mgr.save(&completed).await.unwrap();
        mgr.save(&sample_checkpoint("pending", 0)).await.unwrap();

        let pending = mgr.list_pending().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].trace_id, "pending");
        assert!(mgr.load("completed").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn only_completed_checkpoints_can_be_acknowledged() {
        let mgr = test_manager().await;
        mgr.save(&sample_checkpoint("pending", 0)).await.unwrap();
        let error = mgr.acknowledge_completed("pending").await.unwrap_err();
        assert!(matches!(error, ClawError::Agent(_)));
        assert!(mgr.has_checkpoint("pending").await.unwrap());

        let mut completed = sample_checkpoint("completed", 1);
        completed.phase = AgentCheckpointPhase::Completed;
        completed.final_response = Some("done".to_string());
        mgr.save(&completed).await.unwrap();
        assert!(mgr.acknowledge_completed("completed").await.unwrap());
        assert!(!mgr.acknowledge_completed("completed").await.unwrap());
    }

    #[tokio::test]
    async fn exact_recovery_lookup_is_indexed_and_message_scoped() {
        let mgr = test_manager().await;
        let mut first = sample_checkpoint("gui-first", 0);
        first.user_message = "first request".to_string();
        mgr.save(&first).await.unwrap();
        let mut second = sample_checkpoint("gui-second", 1);
        second.user_message = "second request".to_string();
        mgr.save(&second).await.unwrap();

        let found = mgr
            .find_recovery_candidate("gui-", "first request")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.trace_id, "gui-first");
        assert!(
            mgr.find_recovery_candidate("tui-", "first request")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn corrupt_legacy_row_blocks_ambiguous_recovery_without_deletion() {
        let mgr = test_manager().await;
        let mut valid = sample_checkpoint("gui-valid", 0);
        valid.user_message = "recover me".to_string();
        mgr.save(&valid).await.unwrap();
        sqlx::query(
            "UPDATE checkpoints SET phase = NULL, user_message_hash = NULL WHERE trace_id = ?",
        )
        .bind("gui-valid")
        .execute(&mgr.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checkpoints (trace_id, data, phase, user_message_hash, updated_at) VALUES (?, ?, NULL, NULL, CURRENT_TIMESTAMP)")
            .bind("gui-corrupt")
            .bind(b"not-json".as_slice())
            .execute(&mgr.pool)
            .await
            .unwrap();

        assert!(matches!(
            mgr.find_recovery_candidate("gui-", "recover me").await,
            Err(ClawError::Serialization(_))
        ));
        assert!(matches!(
            mgr.load("gui-corrupt").await,
            Err(ClawError::Serialization(_))
        ));
        assert!(mgr.load("gui-valid").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn legacy_recovery_page_limit_preserves_every_record() {
        let mgr = test_manager().await;
        for index in 0..17 {
            let mut checkpoint = sample_checkpoint(&format!("gui-legacy-{index:02}"), 0);
            checkpoint.user_message = format!("message-{index}");
            mgr.save(&checkpoint).await.unwrap();
            sqlx::query(
                "UPDATE checkpoints SET phase = NULL, user_message_hash = NULL WHERE trace_id = ?",
            )
            .bind(&checkpoint.trace_id)
            .execute(&mgr.pool)
            .await
            .unwrap();
        }
        assert!(matches!(
            mgr.find_recovery_candidate("gui-", "not-present").await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(mgr.count().await.unwrap(), 17);
        for index in 0..17 {
            assert!(
                mgr.load(&format!("gui-legacy-{index:02}"))
                    .await
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[tokio::test]
    async fn unacknowledged_completion_receipts_are_not_pruned() {
        let mgr = test_manager().await;
        for index in 0..=128 {
            let mut completed = sample_checkpoint(&format!("completed-{index}"), 1);
            completed.phase = AgentCheckpointPhase::Completed;
            completed.final_response = Some("done".to_string());
            mgr.save(&completed).await.unwrap();
        }
        assert_eq!(mgr.count().await.unwrap(), 129);
        assert!(mgr.load("completed-0").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn test_count() {
        let mgr = test_manager().await;
        assert_eq!(mgr.count().await.unwrap(), 0);

        mgr.save(&sample_checkpoint("a", 0)).await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 1);

        mgr.save(&sample_checkpoint("b", 0)).await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 2);

        mgr.clear("a").await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn test_checkpoint_preserves_tool_calls() {
        let mgr = test_manager().await;
        let cp = AgentCheckpoint {
            tool_call: None,
            skill_invocations: None,
            version: AGENT_CHECKPOINT_VERSION,
            trace_id: "trace-tc".to_string(),
            user_message: "do something".to_string(),
            input_parts: Vec::new(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "run ls".to_string().into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                },
                Message {
                    role: Role::Assistant,
                    content: String::default().into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: Some(vec![claw_api::ToolCall {
                        id: "call_1".to_string(),
                        function: claw_api::FunctionCall {
                            name: "bash".to_string(),
                            arguments: r#"{"cmd":"ls"}"#.to_string(),
                        },
                    }]),
                },
            ],
            iteration: 1,
            tool_calls_received: 1,
            phase: AgentCheckpointPhase::BeforeProvider,
            pending_tool_calls: Vec::new(),
            final_response: None,
            saved_at: "2026-01-01T00:00:00Z".to_string(),
            estimated_tokens: 200,
        };

        mgr.save(&cp).await.unwrap();
        let loaded = mgr.load("trace-tc").await.unwrap().unwrap();
        assert_eq!(loaded.tool_calls_received, 1);
        assert_eq!(loaded.messages.len(), 2);
        let tool_calls = loaded.messages[1].tool_calls.as_ref().unwrap();
        assert_eq!(tool_calls[0].function.name, "bash");
    }

    #[tokio::test]
    async fn test_checkpoint_serde_roundtrip() {
        let cp = sample_checkpoint("trace-rt", 7);
        let data = serde_json::to_vec(&cp).unwrap();
        let restored: AgentCheckpoint = serde_json::from_slice(&data).unwrap();
        assert_eq!(restored.trace_id, "trace-rt");
        assert_eq!(restored.iteration, 7);
        assert_eq!(restored.messages.len(), 1);
    }

    #[test]
    fn legacy_checkpoint_defaults_to_safe_before_provider_boundary() {
        let legacy = serde_json::json!({
            "trace_id": "legacy-trace",
            "user_message": "test query",
            "messages": [],
            "iteration": 2,
            "tool_calls_received": 0,
            "saved_at": "2026-01-01T00:00:00Z",
            "estimated_tokens": 0
        });

        let restored: AgentCheckpoint = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.version, 1);
        assert_eq!(restored.phase, AgentCheckpointPhase::BeforeProvider);
        assert!(restored.pending_tool_calls.is_empty());
    }

    #[tokio::test]
    async fn test_save_incremental_merges_messages() {
        let mgr = test_manager().await;

        // Initial checkpoint with 1 message
        let initial = sample_checkpoint("trace-inc", 0);
        mgr.save(&initial).await.unwrap();

        // Delta with 2 new messages
        let delta = CheckpointDelta {
            trace_id: "trace-inc".to_string(),
            new_messages: vec![
                Message {
                    role: Role::Assistant,
                    content: "response".to_string().into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                },
                Message {
                    role: Role::User,
                    content: "follow up".to_string().into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                },
            ],
            iteration: 1,
            tool_calls_received: 0,
            estimated_tokens: 300,
            saved_at: "2026-01-01T00:01:00Z".to_string(),
        };

        mgr.save_incremental(&initial, &delta).await.unwrap();

        let loaded = mgr.load("trace-inc").await.unwrap().unwrap();
        // Should have 3 messages: 1 original + 2 from delta
        assert_eq!(loaded.messages.len(), 3);
        assert_eq!(loaded.iteration, 1);
        assert_eq!(loaded.estimated_tokens, 300);
        assert_eq!(loaded.messages[2].content, "follow up".into());
    }
}
