use super::{
    ACK_TOMBSTONE_PREFIX, GraphGc, RetentionCandidateMetadata, RetentionContext, RetentionOutcome,
    RuntimeCompactionRow, SessionManager, acknowledged_payload_digest,
    delete_finished_dependency_work_bounded, delete_finished_ecc_bounded,
    delete_runtime_events_bounded, memory_storage_demands, request_input_digest_with_tool,
    retention_row_matches, with_memory_reservation,
};
use crate::GraphOwner;
use crate::checkpoint::{CollectionBudget, GraphCollectionGuards};
use crate::file_lock::MaintenanceGuard;
use claw_api::ClawError;
use claw_api::storage_budget::WalWriteScope;
use claw_api::storage_budget::{StorageClass, StorageLimiter, WalDatabase};
use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};
use claw_memory::sqlite_vfs::WalVfsDatabase;
use sqlx::{Connection, Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Mutex;

struct RetentionWorker {
    context: RetentionContext,
    pool: SqlitePool,
    write_gate: Arc<Mutex<()>>,
    cursor: Arc<AtomicUsize>,
    limiter: Option<Arc<dyn StorageLimiter>>,
    vfs: Option<WalVfsDatabase>,
    limits: Option<claw_api::budget::StorageLimits>,
}

struct RetentionCycle<'a> {
    worker: &'a RetentionWorker,
    namespace: &'a str,
    cutoff: &'a str,
    offset: i64,
    budget: CollectionBudget,
    snapshots: Vec<SqliteConnection>,
    maintenance: Arc<MaintenanceGuard>,
    operation: Arc<File>,
}

struct PendingRequest {
    owner: GraphOwner,
    run_id: String,
    progress: GraphGc,
}

enum OwnerStep {
    Deferred,
    Continue(GraphGc),
    Removed,
}

enum TransactionDirective<T> {
    Commit(T),
    Rollback(T),
}

enum RetentionTransactionOutcome<T> {
    Committed(T),
    RolledBack(Result<T, ClawError>),
    Uncertain(ClawError),
}

async fn finish_retention_transaction<T>(
    tx: Transaction<'_, Sqlite>,
    result: Result<TransactionDirective<T>, ClawError>,
) -> RetentionTransactionOutcome<T> {
    match result {
        Ok(TransactionDirective::Commit(value)) => match tx.commit().await {
            Ok(()) => RetentionTransactionOutcome::Committed(value),
            Err(error) => {
                RetentionTransactionOutcome::Uncertain(ClawError::Database(error.to_string()))
            }
        },
        Ok(TransactionDirective::Rollback(value)) => match tx.rollback().await {
            Ok(()) => RetentionTransactionOutcome::RolledBack(Ok(value)),
            Err(error) => {
                RetentionTransactionOutcome::Uncertain(ClawError::Database(error.to_string()))
            }
        },
        Err(error) => match tx.rollback().await {
            Ok(()) => RetentionTransactionOutcome::RolledBack(Err(error)),
            Err(rollback) => RetentionTransactionOutcome::Uncertain(ClawError::Execution(format!(
                "{error}; retention rollback failed: {rollback}"
            ))),
        },
    }
}

struct RetentionDatabase {
    pool: SqlitePool,
    legacy: Option<sqlx::pool::PoolConnection<Sqlite>>,
    limiter: Option<Arc<dyn StorageLimiter>>,
    vfs: Option<WalVfsDatabase>,
    limits: Option<claw_api::budget::StorageLimits>,
}

enum RetentionConnection<'a> {
    Legacy(&'a mut SqliteConnection),
    Managed(ManagedWalConnection),
}

impl RetentionDatabase {
    async fn new(worker: &RetentionWorker) -> Result<Self, ClawError> {
        let legacy = if worker.vfs.is_none() {
            Some(
                worker
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?,
            )
        } else {
            None
        };
        Ok(Self {
            pool: worker.pool.clone(),
            legacy,
            limiter: worker.limiter.clone(),
            vfs: worker.vfs.clone(),
            limits: worker.limits,
        })
    }

    async fn open(&mut self) -> Result<RetentionConnection<'_>, ClawError> {
        let Some(vfs) = self.vfs.clone() else {
            let connection = self.legacy.as_deref_mut().ok_or_else(|| {
                ClawError::Execution("legacy retention connection is unavailable".to_string())
            })?;
            return Ok(RetentionConnection::Legacy(connection));
        };
        let limits = self.limits.ok_or_else(|| {
            ClawError::Execution("managed retention limits are unavailable".to_string())
        })?;
        let limiter = self.limiter.as_ref().ok_or_else(|| {
            ClawError::Execution("managed retention accounting is unavailable".to_string())
        })?;
        let mut demands = memory_storage_demands(1024 * 1024, true, false);
        for demand in &mut demands {
            if demand.class == StorageClass::MemoryWalRecovery {
                demand.bytes = limits.wal_transaction_growth_bytes;
            }
        }
        let guard = limiter
            .reserve_wal_write(WalWriteScope::Independent, &demands)
            .await?;
        let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None)
            .await
            .map_err(|error| {
                ClawError::Execution(format!("retention WAL allocation is uncertain: {error}"))
            })?;
        let mut connection =
            ManagedWalConnection::bind(self.pool.clone(), vfs, reservation).await?;
        let verification = match connection.parts() {
            Ok((connection, _)) => verify_page_limit(connection, limits.memory_db_bytes).await,
            Err(error) => Err(error),
        };
        if let Err(error) = verification {
            connection.finish(ManagedWalOutcome::RolledBack).await?;
            return Err(error);
        }
        Ok(RetentionConnection::Managed(connection))
    }
}

async fn verify_page_limit(connection: &mut SqliteConnection, limit: u64) -> Result<(), ClawError> {
    let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| {
            ClawError::Execution(format!(
                "managed retention page limit is unavailable: {error}"
            ))
        })?;
    let max_pages: i64 = sqlx::query_scalar("PRAGMA max_page_count")
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| {
            ClawError::Execution(format!(
                "managed retention page limit is unavailable: {error}"
            ))
        })?;
    let page_size = u64::try_from(page_size)
        .ok()
        .filter(|size| *size != 0)
        .ok_or_else(|| {
            ClawError::Execution("managed retention page limit is unavailable".to_string())
        })?;
    if u64::try_from(max_pages).ok() != Some(limit / page_size) || limit / page_size == 0 {
        return Err(ClawError::Execution(
            "managed retention page limit is unavailable or differs from configured storage"
                .to_string(),
        ));
    }
    Ok(())
}

impl RetentionConnection<'_> {
    fn connection(&mut self) -> Result<&mut SqliteConnection, ClawError> {
        match self {
            Self::Legacy(connection) => Ok(connection),
            Self::Managed(connection) => connection.parts().map(|(connection, _)| connection),
        }
    }

    async fn finish<T>(self, outcome: RetentionTransactionOutcome<T>) -> Result<T, ClawError> {
        match self {
            Self::Legacy(_) => match outcome {
                RetentionTransactionOutcome::Committed(value) => Ok(value),
                RetentionTransactionOutcome::RolledBack(result) => result,
                RetentionTransactionOutcome::Uncertain(error) => Err(error),
            },
            Self::Managed(connection) => match outcome {
                RetentionTransactionOutcome::Committed(value) => {
                    connection.finish(ManagedWalOutcome::Committed).await?;
                    Ok(value)
                }
                RetentionTransactionOutcome::RolledBack(result) => {
                    connection.finish(ManagedWalOutcome::RolledBack).await?;
                    result
                }
                RetentionTransactionOutcome::Uncertain(error) => {
                    Err(connection.discard(error).await)
                }
            },
        }
    }
}

impl SessionManager {
    /// Apply terminal TTL and quantity limits while retaining recovery records.
    pub async fn maintain_runtime_retention(
        &self,
        namespace: &str,
        retention_days: u32,
        max_terminal_requests: usize,
    ) -> Result<usize, ClawError> {
        Ok(self
            .maintain_runtime_retention_report(
                namespace,
                retention_days,
                max_terminal_requests,
                None,
            )
            .await?
            .deleted)
    }

    pub(crate) async fn maintain_runtime_retention_guarded(
        &self,
        namespace: &str,
        retention_days: u32,
        max_terminal_requests: usize,
        guard: Arc<MaintenanceGuard>,
    ) -> Result<RetentionOutcome, ClawError> {
        self.maintain_runtime_retention_report(
            namespace,
            retention_days,
            max_terminal_requests,
            Some(guard),
        )
        .await
    }

    pub(super) async fn maintain_runtime_retention_report(
        &self,
        namespace: &str,
        retention_days: u32,
        max_terminal_requests: usize,
        guard: Option<Arc<MaintenanceGuard>>,
    ) -> Result<RetentionOutcome, ClawError> {
        let context = self.retention.get().ok_or_else(|| {
            ClawError::Execution("runtime retention requires the shared graph store".to_string())
        })?;
        let cutoff =
            (chrono::Utc::now() - chrono::Duration::days(i64::from(retention_days))).to_rfc3339();
        let offset = i64::try_from(max_terminal_requests).unwrap_or(i64::MAX);
        let (oversized,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM runtime_requests WHERE namespace = ? AND graph_gc IS NOT NULL AND length(CAST(graph_gc AS BLOB)) > 262144)")
            .bind(namespace).fetch_one(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if oversized != 0 {
            tracing::warn!(
                namespace,
                "retaining request with a collection manifest over 256 KiB"
            );
        }
        let (due,): (i64,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM runtime_requests WHERE namespace = ? AND graph_gc IS NOT NULL AND dedupe_expires_at IS NOT NULL AND length(CAST(graph_gc AS BLOB)) <= 262144 AND json_extract(graph_gc, '$.store_id') = ? AND lifecycle_state = 'completed' AND ack_required = 0 AND recovery_action IS NULL AND (json_extract(graph_gc, '$.stage') != 'tracking' OR updated_at < ?)) OR (SELECT COUNT(*) FROM runtime_requests WHERE namespace = ? AND lifecycle_state IN ('cancelled', 'completed_pending_ack', 'completed', 'failed')) > ?",
        ).bind(namespace).bind(&context.store_id).bind(&cutoff).bind(namespace).bind(offset).fetch_one(&self.pool).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if due == 0 {
            return Ok(RetentionOutcome::default());
        }
        let maintenance = match guard {
            Some(guard) => guard,
            None => match context.maintenance.try_start().await? {
                Some(guard) => guard,
                None => {
                    return Ok(RetentionOutcome {
                        busy: true,
                        ..RetentionOutcome::default()
                    });
                }
            },
        };
        let Some(operation) = context.store.try_collection_lock().await? else {
            return Ok(RetentionOutcome {
                busy: true,
                ..RetentionOutcome::default()
            });
        };
        let worker = RetentionWorker {
            context: context.clone(),
            pool: self.pool.clone(),
            write_gate: Arc::clone(&self.runtime_write_gate),
            cursor: Arc::clone(&self.retention_cursor),
            limiter: self.storage_limiter.get().cloned(),
            vfs: self.wal_vfs.get().cloned(),
            limits: self.storage.get().map(|binding| binding.limits),
        };
        if worker.vfs.is_some() {
            // ResourceLimits::validate sets this absolute ceiling, not the
            // active request's potentially smaller limit.
            if namespace.len() > 256 * 1024 {
                return Err(ClawError::ResourceLimit(
                    "retention namespace is too large".to_string(),
                ));
            }
            let namespace = namespace.to_string();
            let operation = Arc::new(operation);
            return tokio::spawn(async move {
                worker
                    .run(&namespace, &cutoff, offset, maintenance, Some(operation))
                    .await
            })
            .await
            .map_err(|error| ClawError::Execution(format!("retention worker failed: {error}")))?;
        }
        drop(operation);
        // The maintenance permit must cover the reservation's settlement too:
        // with_storage_reservation commits after `run` has returned, and `run`
        // owns the last guard otherwise, so the gate would drop before the
        // settlement completes.
        let settle_gate = Arc::clone(&maintenance);
        let outcome = with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            1024 * 1024,
            true,
            false,
            worker.run(namespace, &cutoff, offset, maintenance, None),
        )
        .await;
        drop(settle_gate);
        outcome
    }
}

impl RetentionWorker {
    async fn run(
        &self,
        namespace: &str,
        cutoff: &str,
        offset: i64,
        maintenance: Arc<MaintenanceGuard>,
        operation: Option<Arc<File>>,
    ) -> Result<RetentionOutcome, ClawError> {
        let operation = match operation {
            Some(operation) => operation,
            None => match self.context.store.try_collection_lock().await? {
                Some(operation) => Arc::new(operation),
                None => {
                    return Ok(RetentionOutcome {
                        busy: true,
                        ..RetentionOutcome::default()
                    });
                }
            },
        };
        let mut budget = CollectionBudget::new();
        let (databases, used) = self
            .context
            .backups
            .verify_recovery_snapshots_bounded(
                budget.bytes,
                Arc::clone(&maintenance),
                Arc::clone(&operation),
            )
            .await?;
        if !budget.consume_bytes(used) {
            return Err(ClawError::Execution(
                "backup verification exceeded its batch limit".to_string(),
            ));
        }
        let Some(databases) = databases else {
            return Ok(RetentionOutcome {
                deferred: true,
                ..RetentionOutcome::default()
            });
        };
        let snapshots = self
            .context
            .backups
            .open_verified_recovery_snapshots(&databases)
            .await?;
        let _write_gate = self.write_gate.lock().await;
        let mut database = RetentionDatabase::new(self).await?;
        let mut cycle = RetentionCycle {
            worker: self,
            namespace,
            cutoff,
            offset,
            budget,
            snapshots,
            maintenance,
            operation,
        };
        let mut connection = database.open().await?;
        let outcome = match connection.connection() {
            Ok(connection) => cycle.prepare(connection).await,
            Err(error) => RetentionTransactionOutcome::Uncertain(error),
        };
        let pending = connection.finish(outcome).await?;
        let mut deleted = 0;
        for mut request in pending {
            let (store_id, run_ids) = match &request.progress {
                GraphGc::BatchPrepared { store_id, run_ids }
                | GraphGc::BatchCollected { store_id, run_ids }
                | GraphGc::LegacyPrepared {
                    store_id, run_ids, ..
                }
                | GraphGc::LegacyCollected {
                    store_id, run_ids, ..
                } => (store_id.clone(), run_ids.clone()),
                _ => continue,
            };
            if store_id != cycle.worker.context.store_id
                || run_ids.windows(2).any(|pair| pair[0] >= pair[1])
            {
                return Err(ClawError::Serialization(
                    "invalid prepared graph ownership or list".to_string(),
                ));
            }
            let guards = Arc::new(GraphCollectionGuards::new(
                Arc::clone(&cycle.operation),
                Arc::clone(&cycle.maintenance),
                cycle.worker.context.graph.lock_runs(&run_ids).await,
            ));
            loop {
                let mut connection = database.open().await?;
                let outcome = match connection.connection() {
                    Ok(connection) => {
                        cycle
                            .advance(connection, &request, Arc::clone(&guards))
                            .await
                    }
                    Err(error) => RetentionTransactionOutcome::Uncertain(error),
                };
                match connection.finish(outcome).await? {
                    OwnerStep::Deferred => break,
                    OwnerStep::Continue(progress) => request.progress = progress,
                    OwnerStep::Removed => {
                        deleted += 1;
                        break;
                    }
                }
            }
        }
        Ok(RetentionOutcome {
            deleted,
            ..RetentionOutcome::default()
        })
    }
}

impl RetentionCycle<'_> {
    async fn prepare(
        &mut self,
        connection: &mut SqliteConnection,
    ) -> RetentionTransactionOutcome<Vec<PendingRequest>> {
        let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => {
                return RetentionTransactionOutcome::Uncertain(ClawError::Database(
                    error.to_string(),
                ));
            }
        };
        let result: Result<TransactionDirective<Vec<PendingRequest>>, ClawError> = async {
            const CANDIDATES: &str = "SELECT rowid, length(CAST(thread_id AS BLOB)), length(CAST(request_id AS BLOB)), length(CAST(trace_id AS BLOB)), length(CAST(run_id AS BLOB)), length(CAST(graph_gc AS BLOB)) FROM runtime_requests WHERE namespace = ? AND graph_gc IS NOT NULL AND dedupe_expires_at IS NOT NULL AND length(CAST(graph_gc AS BLOB)) <= 262144 AND json_extract(graph_gc, '$.store_id') = ? AND lifecycle_state = 'completed' AND ack_required = 0 AND recovery_action IS NULL AND NOT EXISTS (SELECT 1 FROM runtime_dependency_work WHERE runtime_dependency_work.namespace = runtime_requests.namespace AND runtime_dependency_work.thread_id = runtime_requests.thread_id AND runtime_dependency_work.request_id = runtime_requests.request_id AND (runtime_dependency_work.status IS NULL OR runtime_dependency_work.status != 'completed')) AND NOT EXISTS (SELECT 1 FROM ecc_cycles WHERE ecc_cycles.namespace = runtime_requests.namespace AND ecc_cycles.run_id = runtime_requests.run_id AND (ecc_cycles.review_status IS NULL OR ecc_cycles.review_status NOT IN ('approved', 'rejected', 'not_required') OR ecc_cycles.stage IS NULL OR ecc_cycles.stage NOT IN ('observed', 'corrected', 'verified', 'closed'))) AND (json_extract(graph_gc, '$.stage') != 'tracking' OR updated_at < ? OR (thread_id, request_id) IN (SELECT thread_id, request_id FROM runtime_requests WHERE namespace = ? AND lifecycle_state IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') AND NOT EXISTS (SELECT 1 FROM ecc_cycles WHERE ecc_cycles.namespace = runtime_requests.namespace AND ecc_cycles.run_id = runtime_requests.run_id AND (ecc_cycles.review_status IS NULL OR ecc_cycles.review_status NOT IN ('approved', 'rejected', 'not_required') OR ecc_cycles.stage IS NULL OR ecc_cycles.stage NOT IN ('observed', 'corrected', 'verified', 'closed'))) ORDER BY updated_at DESC, rowid DESC LIMIT -1 OFFSET ?)) ORDER BY CASE WHEN json_extract(graph_gc, '$.stage') != 'tracking' THEN 0 ELSE 1 END, updated_at, thread_id, request_id LIMIT 16 OFFSET ?";
            let context = &self.worker.context;
            let mut cursor = self.worker.cursor.load(Ordering::Relaxed);
            let mut metadata: Vec<RetentionCandidateMetadata> = sqlx::query_as(CANDIDATES)
                .bind(self.namespace).bind(&context.store_id).bind(self.cutoff).bind(self.namespace).bind(self.offset)
                .bind(i64::try_from(cursor).unwrap_or(i64::MAX)).fetch_all(&mut *tx).await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            if metadata.is_empty() && cursor != 0 {
                cursor = 0;
                metadata = sqlx::query_as(CANDIDATES).bind(self.namespace).bind(&context.store_id)
                    .bind(self.cutoff).bind(self.namespace).bind(self.offset).bind(0_i64)
                    .fetch_all(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            }
            self.worker.cursor.store(cursor.saturating_add(metadata.len()), Ordering::Relaxed);
            if metadata.is_empty() { return Ok(TransactionDirective::Commit(Vec::new())); }
            let mut candidates = Vec::new();
            for (rowid, a, b, c, d, e) in metadata {
                let lengths = [a, b, c, d, e];
                if lengths.iter().any(|length| !(0..=262_144).contains(length)) {
                    tracing::warn!(rowid, "retaining request with a collection field over 256 KiB");
                    continue;
                }
                let bytes = usize::try_from(lengths.into_iter().sum::<i64>())
                    .map_err(|_| ClawError::Serialization("invalid request field size".to_string()))?;
                if !self.budget.consume_bytes(bytes) { break; }
                let row: (String, String, String, String, String) = sqlx::query_as("SELECT thread_id, request_id, trace_id, run_id, graph_gc FROM runtime_requests WHERE rowid = ?")
                    .bind(rowid).fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
                candidates.push(row);
            }
            let mut pending = Vec::new();
            for (thread_id, request_id, trace_id, run_id, progress) in candidates {
                let owner = GraphOwner { namespace: self.namespace.to_string(), thread_id, request_id, trace_id };
                if context.store.has_pending_agent_checkpoint(&owner.trace_id, &mut self.budget).await?
                    || crate::StateBackupManager::snapshots_protect_request(&mut self.snapshots, &owner, &mut self.budget).await?
                { continue; }
                let original_progress = progress;
                let mut progress: GraphGc = serde_json::from_str(&original_progress)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                match progress {
                    GraphGc::Tracking { ref store_id } => {
                        let next = match context.store.next_owned_run(&owner, &mut self.budget).await {
                            Ok(next) => next,
                            Err(ClawError::ResourceLimit(reason)) => {
                                tracing::warn!(%reason, request_id = %owner.request_id, "retaining oversized or deferred graph");
                                continue;
                            }
                            Err(error) => return Err(error),
                        };
                        progress = GraphGc::BatchPrepared { store_id: store_id.clone(), run_ids: next.into_iter().collect() };
                    }
                    GraphGc::Prepared { ref store_id, ref run_ids } => {
                        match context.store.verify_owned_runs_exact(&owner, run_ids).await {
                            Ok(()) => {}
                            Err(ClawError::ResourceLimit(reason)) => {
                                tracing::warn!(%reason, request_id = %owner.request_id, "retaining legacy prepared graph list");
                                continue;
                            }
                            Err(error) => return Err(error),
                        }
                        progress = GraphGc::LegacyPrepared { store_id: store_id.clone(), run_ids: run_ids.clone(), next_index: 0 };
                    }
                    GraphGc::Collected { ref store_id, ref run_ids } => {
                        if run_ids.len() > 16 || run_ids.iter().any(|id| id.len() > 256 * 1024) {
                            tracing::warn!(request_id = %owner.request_id, "retaining oversized legacy collected graph list");
                            continue;
                        }
                        progress = GraphGc::LegacyCollected { store_id: store_id.clone(), run_ids: run_ids.clone(), next_index: 0 };
                    }
                    _ => {}
                }
                let encoded = serde_json::to_string(&progress).map_err(|error| ClawError::Serialization(error.to_string()))?;
                if encoded != original_progress {
                    if !self.budget.consume_bytes(encoded.len()) { continue; }
                    sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND graph_gc = ?")
                        .bind(encoded).bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(original_progress)
                        .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
                }
                pending.push(PendingRequest { owner, run_id, progress });
            }
            Ok(TransactionDirective::Commit(pending))
        }.await;
        finish_retention_transaction(tx, result).await
    }

    async fn advance(
        &mut self,
        connection: &mut SqliteConnection,
        request: &PendingRequest,
        guards: Arc<GraphCollectionGuards>,
    ) -> RetentionTransactionOutcome<OwnerStep> {
        let expected = match serde_json::to_string(&request.progress) {
            Ok(expected) => expected,
            Err(error) => {
                return RetentionTransactionOutcome::RolledBack(Err(ClawError::Serialization(
                    error.to_string(),
                )));
            }
        };
        let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => {
                return RetentionTransactionOutcome::Uncertain(ClawError::Database(
                    error.to_string(),
                ));
            }
        };
        let result: Result<TransactionDirective<OwnerStep>, ClawError> = async {
            let context = &self.worker.context;
            let owner = &request.owner;
            let run_id = &request.run_id;
            if !retention_row_matches(&mut tx, owner, run_id, &expected).await? {
                return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
            }
            // Retire acknowledged request payload references before graph purge.
            // Media GC still checks history, active requests and recovery evidence.
            let compacted_digest = if matches!(request.progress, GraphGc::BatchCollected { .. } | GraphGc::LegacyCollected { .. }) {
                match delete_runtime_events_bounded(&mut tx, self.namespace, &owner.thread_id, &owner.request_id, &mut self.budget).await {
                    Ok(true) => {}
                    Ok(false) => return Ok(TransactionDirective::Commit(OwnerStep::Deferred)),
                    Err(ClawError::ResourceLimit(reason)) => {
                        tracing::warn!(%reason, request_id = %owner.request_id, "retaining oversized request details");
                        return Ok(TransactionDirective::Rollback(OwnerStep::Deferred));
                    }
                    Err(error) => return Err(error),
                }
                let lengths: Option<(i64, i64, i64, i64, i64)> = sqlx::query_as("SELECT length(CAST(user_message AS BLOB)), length(CAST(input_parts AS BLOB)), length(CAST(tool_profile AS BLOB)), length(CAST(messages AS BLOB)), coalesce(length(CAST(budget_json AS BLOB)),0) FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND dedupe_expires_at IS NOT NULL")
                    .bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id).fetch_optional(&mut *tx).await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                let Some((a, b, c, d, e)) = lengths else {
                    return Err(ClawError::Execution("collected request is missing its deduplication expiry".to_string()));
                };
                let lengths = [a, b, c, d, e];
                if lengths.iter().any(|length| !(0..=262_144).contains(length)) {
                    tracing::warn!(request_id = %owner.request_id, "retaining request whose fields exceed 256 KiB");
                    return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                }
                let field_bytes = usize::try_from(lengths.into_iter().sum::<i64>())
                    .map_err(|_| ClawError::Serialization("invalid request field size".to_string()))?;
                if !self.budget.consume_bytes(field_bytes.saturating_mul(2)) {
                    return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                }
                let original: Option<RuntimeCompactionRow> = sqlx::query_as(
                    "SELECT user_message, input_parts, tool_profile, messages, recovery_action FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND dedupe_expires_at IS NOT NULL AND length(CAST(user_message AS BLOB)) <= 262144 AND length(CAST(input_parts AS BLOB)) <= 262144 AND length(CAST(tool_profile AS BLOB)) <= 262144 AND length(CAST(messages AS BLOB)) <= 262144",
                ).bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id)
                    .fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
                let Some((user_message, input_parts_json, tool_profile_json, messages_json, recovery_action)) = original else {
                    tracing::warn!(thread_id = %owner.thread_id, request_id = %owner.request_id, "retaining request whose fields exceed the collection limit");
                    return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                };
                let (input_parts, skill_invocations, tool_call) = super::decode_request_input(&input_parts_json)?;
                let already_compact = input_parts.is_empty() && skill_invocations.is_none() && tool_call.is_none() && tool_profile_json == "{}" && messages_json == "[]"
                    && recovery_action.is_none() && acknowledged_payload_digest(&user_message).is_some();
                let digest = if already_compact {
                    user_message
                } else {
                    format!("{ACK_TOMBSTONE_PREFIX}{}", request_input_digest_with_tool(&user_message, &input_parts, skill_invocations.as_deref(), tool_call.as_ref())?)
                };
                if !already_compact {
                    let changed = sqlx::query("UPDATE runtime_requests SET user_message = ?, input_parts = '[]', tool_profile = '{}', messages = '[]' WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND run_id = ? AND graph_gc = ?")
                        .bind(&digest).bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&owner.trace_id).bind(run_id).bind(&expected)
                        .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
                    if changed.rows_affected() != 1 {
                        return Err(ClawError::Execution("request changed before media-safe compaction".to_string()));
                    }
                }
                Some(digest)
            } else {
                None
            };
            let next = match &request.progress {
                GraphGc::BatchPrepared { store_id, run_ids } => {
                    if run_ids.len() > 1 {
                        return Err(ClawError::Serialization("invalid batch graph list".to_string()));
                    }
                    if let Some(graph_id) = run_ids.first() {
                        match context.store.collect_owned_run_bounded_guarded(
                            owner, graph_id, &mut self.budget, Arc::clone(&guards),
                        ).await {
                            Ok(true) => {}
                            Ok(false) => return Ok(TransactionDirective::Commit(OwnerStep::Deferred)),
                            Err(ClawError::ResourceLimit(reason)) => {
                                tracing::warn!(%reason, request_id = %owner.request_id, "retaining oversized graph");
                                return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Some(GraphGc::BatchCollected { store_id: store_id.clone(), run_ids: run_ids.clone() })
                }
                GraphGc::LegacyPrepared { store_id, run_ids, next_index } => {
                    if *next_index > run_ids.len() {
                        return Err(ClawError::Serialization("invalid legacy prepared progress".to_string()));
                    }
                    if let Some(graph_id) = run_ids.get(*next_index) {
                        match context.store.collect_owned_run_bounded_guarded(
                            owner, graph_id, &mut self.budget, Arc::clone(&guards),
                        ).await {
                            Ok(true) => {}
                            Ok(false) => return Ok(TransactionDirective::Commit(OwnerStep::Deferred)),
                            Err(ClawError::ResourceLimit(reason)) => {
                                tracing::warn!(%reason, request_id = %owner.request_id, "retaining oversized legacy graph");
                                return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                            }
                            Err(error) => return Err(error),
                        }
                        Some(GraphGc::LegacyPrepared {
                            store_id: store_id.clone(), run_ids: run_ids.clone(), next_index: next_index + 1,
                        })
                    } else {
                        context.store.verify_owned_runs_exact(owner, run_ids).await?;
                        Some(GraphGc::LegacyCollected { store_id: store_id.clone(), run_ids: run_ids.clone(), next_index: 0 })
                    }
                }
                GraphGc::BatchCollected { store_id, run_ids } => {
                    if run_ids.len() > 1 {
                        return Err(ClawError::Serialization("invalid collected batch list".to_string()));
                    }
                    if let Some(graph_id) = run_ids.first()
                        && !context.store.purge_collected_run_bounded_guarded(
                            owner, graph_id, &mut self.budget, Arc::clone(&guards),
                        ).await?
                    {
                        return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                    }
                    if context.store.has_owned_runs(owner).await? {
                        Some(GraphGc::Tracking { store_id: store_id.clone() })
                    } else {
                        None
                    }
                }
                GraphGc::LegacyCollected { store_id, run_ids, next_index } => {
                    if *next_index > run_ids.len() {
                        return Err(ClawError::Serialization("invalid legacy collected progress".to_string()));
                    }
                    if let Some(graph_id) = run_ids.get(*next_index) {
                        if !context.store.purge_collected_run_bounded_guarded(
                            owner, graph_id, &mut self.budget, Arc::clone(&guards),
                        ).await? {
                            return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                        }
                        Some(GraphGc::LegacyCollected {
                            store_id: store_id.clone(), run_ids: run_ids.clone(), next_index: next_index + 1,
                        })
                    } else if context.store.has_owned_runs(owner).await? {
                        return Err(ClawError::Execution("owned graph remains outside the legacy collected list".to_string()));
                    } else {
                        None
                    }
                }
                _ => return Ok(TransactionDirective::Commit(OwnerStep::Deferred)),
            };
            if let Some(next) = next {
                let encoded = serde_json::to_string(&next).map_err(|error| ClawError::Serialization(error.to_string()))?;
                if !self.budget.consume_bytes(encoded.len()) {
                    return Ok(TransactionDirective::Commit(OwnerStep::Deferred));
                }
                let result = sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND graph_gc = ?")
                    .bind(&encoded).bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&expected)
                    .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
                if result.rows_affected() != 1 {
                    return Err(ClawError::Execution("request collection progress changed".to_string()));
                }
                let step = if matches!(next, GraphGc::Tracking { .. }) { OwnerStep::Deferred } else { OwnerStep::Continue(next) };
                return Ok(TransactionDirective::Commit(step));
            }

            let cleanup = async {
                if !delete_runtime_events_bounded(&mut tx, self.namespace, &owner.thread_id, &owner.request_id, &mut self.budget).await? {
                    return Ok(false);
                }
                if !delete_finished_ecc_bounded(&mut tx, self.namespace, run_id, &mut self.budget).await? {
                    return Ok(false);
                }
                delete_finished_dependency_work_bounded(&mut tx, owner, &mut self.budget).await
            }.await;
            match cleanup {
                Ok(true) => {}
                Ok(false) => return Ok(TransactionDirective::Commit(OwnerStep::Deferred)),
                Err(ClawError::ResourceLimit(reason)) => {
                    tracing::warn!(%reason, request_id = %owner.request_id, "retaining oversized request details");
                    return Ok(TransactionDirective::Rollback(OwnerStep::Deferred));
                }
                Err(error) => return Err(error),
            }
            let Some(digest) = compacted_digest else {
                return Err(ClawError::Execution("collected request has no compact payload".to_string()));
            };
            sqlx::query("INSERT INTO runtime_request_receipts (namespace, thread_id, request_id, payload_digest, trace_id, snapshot_fingerprint, agent_id, run_id, lifecycle_state, last_sequence, accepted_at, completed_at, expires_at, budget_json, runtime_error_json) SELECT namespace, thread_id, request_id, ?, trace_id, snapshot_fingerprint, agent_id, run_id, lifecycle_state, last_sequence, created_at, updated_at, dedupe_expires_at, budget_json, runtime_error_json FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND dedupe_expires_at IS NOT NULL")
                .bind(digest).bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id)
                .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let result = sqlx::query("DELETE FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND graph_gc = ?")
                .bind(self.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&owner.trace_id).bind(&expected)
                .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if result.rows_affected() != 1 {
                return Err(ClawError::Execution("collected request changed before removal".to_string()));
            }
            Ok(TransactionDirective::Commit(OwnerStep::Removed))
        }.await;
        finish_retention_transaction(tx, result).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CheckpointStore;
    use crate::session::tests::{retention_completed_request, retention_graph};
    use claw_api::budget::StorageLimits;
    use claw_api::storage_budget::{
        StorageDemand, StorageReservation, WalAllocation, WalAllocationReceipt,
    };
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Notify;

    struct RetentionTestLimiter {
        ledger: Arc<crate::storage_budget::StorageBudget>,
        graph_demands: std::sync::Mutex<Vec<u64>>,
        fail_memory_once: AtomicBool,
        fail_graph_once: AtomicBool,
        block_graph_once: AtomicBool,
        reserve_entered: Notify,
        reserve_release: Notify,
        settlement_entered: Arc<Notify>,
        settlement_release: Arc<Notify>,
    }

    struct BlockingReservation {
        inner: Box<dyn StorageReservation>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl StorageReservation for BlockingReservation {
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
            receipt: &WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.entered.notify_one();
            self.release.notified().await;
            self.inner.commit_with_wal_receipt(receipt).await
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.inner.release_with_wal_receipt(receipt).await
        }
    }

    #[async_trait::async_trait]
    impl StorageLimiter for RetentionTestLimiter {
        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> Result<Box<dyn StorageReservation>, ClawError> {
            if demands
                .iter()
                .any(|demand| demand.class == StorageClass::MemoryWalRecovery)
                && self.fail_memory_once.swap(false, Ordering::AcqRel)
            {
                return Err(ClawError::ResourceLimit(
                    "test memory reservation interrupted".to_string(),
                ));
            }
            let graph = demands
                .iter()
                .find(|demand| demand.class == StorageClass::GraphWalRecovery);
            if let Some(demand) = graph {
                self.graph_demands.lock().unwrap().push(demand.bytes);
                if self.fail_graph_once.swap(false, Ordering::AcqRel) {
                    return Err(ClawError::ResourceLimit(
                        "test graph reservation interrupted".to_string(),
                    ));
                }
            }
            let block = graph.is_some() && self.block_graph_once.swap(false, Ordering::AcqRel);
            if block {
                self.reserve_entered.notify_one();
                self.reserve_release.notified().await;
            }
            let reservation = self.ledger.reserve(demands).await?;
            if block {
                Ok(Box::new(BlockingReservation {
                    inner: reservation,
                    entered: Arc::clone(&self.settlement_entered),
                    release: Arc::clone(&self.settlement_release),
                }))
            } else {
                Ok(reservation)
            }
        }
    }

    struct ManagedRetentionFixture {
        _directory: tempfile::TempDir,
        memory: claw_memory::SqliteMemory,
        manager: Arc<SessionManager>,
        checkpoints: crate::CheckpointManager,
        store: Arc<crate::SqliteCheckpointStore>,
        graph: Arc<crate::GraphRunner>,
        limiter: Arc<RetentionTestLimiter>,
        memory_vfs: WalVfsDatabase,
        limits: StorageLimits,
        requests: Vec<(GraphOwner, String)>,
    }

    #[derive(Default)]
    struct FixtureSeed {
        seed_collected: bool,
        backup_first: bool,
        unowned_first: bool,
        reject_collected_progress: bool,
    }

    async fn managed_retention_fixture(
        phases: &[crate::ToolActionPhase],
        seed_collected: bool,
    ) -> ManagedRetentionFixture {
        managed_retention_fixture_with(
            phases,
            FixtureSeed {
                seed_collected,
                ..FixtureSeed::default()
            },
        )
        .await
    }

    async fn managed_retention_fixture_with(
        phases: &[crate::ToolActionPhase],
        seed: FixtureSeed,
    ) -> ManagedRetentionFixture {
        const MIB: u64 = 1024 * 1024;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory_path = root.join("memory.sqlite3");
        let graph_path = root.join("graph.sqlite3");
        let memory_backups = root.join("memory-backups");
        let graph_backups = root.join("graph-backups");
        let logs = root.join("logs");
        for path in [&memory_backups, &graph_backups, &logs] {
            std::fs::create_dir(path).unwrap();
        }
        let memory_backups = std::fs::canonicalize(memory_backups).unwrap();
        let limits = StorageLimits {
            memory_db_bytes: 8 * MIB,
            graph_db_bytes: 8 * MIB,
            wal_soft_bytes: 4 * MIB,
            wal_reserve_bytes: 4 * MIB,
            wal_per_database_soft_bytes: 2 * MIB,
            wal_per_database_hard_bytes: 4 * MIB,
            wal_transaction_growth_bytes: 256 * 1024,
            ..StorageLimits::default()
        };
        let graph_url = format!(
            "sqlite://{}",
            graph_path.to_string_lossy().replace('\\', "/")
        );
        std::fs::File::create(&graph_path).unwrap();
        let seed_checkpoints = crate::CheckpointManager::new(&graph_url).await.unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
            .fetch_one(&seed_checkpoints.shared_pool())
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        let seed_store = Arc::new(crate::SqliteCheckpointStore::new(&graph_url).await.unwrap());
        let seed_graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            seed_store.clone(),
        ));
        let seed_memory = claw_memory::SqliteMemory::open(&memory_path, 1)
            .await
            .unwrap();
        let seed_manager = SessionManager::open(&memory_path).await.unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
            .fetch_one(&seed_manager.pool)
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        seed_manager.bind_storage_limits(limits, 30).await.unwrap();
        seed_manager
            .bind_storage_layout(seed_store.database_identity().unwrap(), &memory_backups)
            .await
            .unwrap();
        let seed_backups = Arc::new(crate::StateBackupManager::new(
            memory_path.clone(),
            memory_backups.clone(),
            3,
        ));
        seed_manager
            .bind_retention(
                seed_graph,
                Arc::clone(&seed_store),
                Arc::clone(&seed_backups),
            )
            .unwrap();
        let mut requests = Vec::new();
        for (index, phase) in phases.iter().enumerate() {
            let owner = retention_completed_request(&seed_manager, index).await;
            let run_id = retention_graph(&seed_store, &owner, *phase).await;
            if index == 0 && seed.backup_first {
                // The snapshot contains a still-running request, as it can in production.
                sqlx::query(
                    "UPDATE runtime_requests SET lifecycle_state = 'running' WHERE thread_id = ?",
                )
                .bind(&owner.thread_id)
                .execute(&seed_manager.pool)
                .await
                .unwrap();
                seed_backups.create(&seed_memory).await.unwrap();
                sqlx::query(
                    "UPDATE runtime_requests SET lifecycle_state = 'completed' WHERE thread_id = ?",
                )
                .bind(&owner.thread_id)
                .execute(&seed_manager.pool)
                .await
                .unwrap();
            }
            if index == 0 && seed.unowned_first {
                let mut checkpoint = seed_store.load(&run_id).await.unwrap().unwrap();
                checkpoint.owner = None;
                sqlx::query("UPDATE graph_runs SET owner_namespace = NULL, owner_trace_id = NULL, data = ? WHERE run_id = ?")
                    .bind(serde_json::to_vec(&checkpoint).unwrap())
                    .bind(&run_id)
                    .execute(&seed_checkpoints.shared_pool())
                    .await
                    .unwrap();
                sqlx::query("UPDATE runtime_requests SET graph_gc = NULL WHERE thread_id = ?")
                    .bind(&owner.thread_id)
                    .execute(&seed_manager.pool)
                    .await
                    .unwrap();
            }
            if seed.seed_collected {
                let run_ids = vec![run_id.clone()];
                seed_store
                    .collect_owned_runs(&owner, &run_ids)
                    .await
                    .unwrap();
                let progress = serde_json::to_string(&GraphGc::Collected {
                    store_id: seed_store.database_identity().unwrap().to_string(),
                    run_ids,
                })
                .unwrap();
                sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
                    .bind(progress)
                    .bind(&owner.thread_id)
                    .execute(&seed_manager.pool)
                    .await
                    .unwrap();
            }
            requests.push((owner, run_id));
        }
        if seed.reject_collected_progress {
            sqlx::query(
                "CREATE TRIGGER test_reject_collected_progress BEFORE UPDATE OF graph_gc ON runtime_requests WHEN json_extract(NEW.graph_gc, '$.stage') = 'batch_collected' BEGIN SELECT RAISE(ABORT, 'test interrupted progress'); END",
            )
            .execute(&seed_manager.pool)
            .await
            .unwrap();
        }
        seed_manager.close().await;
        seed_memory.close().await;
        seed_store.close().await;
        seed_checkpoints.close().await;

        let ledger = crate::storage_budget::StorageBudget::new(
            root,
            &memory_path,
            &graph_path,
            &memory_backups,
            &graph_backups,
            &logs,
            limits,
        )
        .unwrap();
        let limiter = Arc::new(RetentionTestLimiter {
            ledger,
            graph_demands: std::sync::Mutex::new(Vec::new()),
            fail_memory_once: AtomicBool::new(false),
            fail_graph_once: AtomicBool::new(false),
            block_graph_once: AtomicBool::new(false),
            reserve_entered: Notify::new(),
            reserve_release: Notify::new(),
            settlement_entered: Arc::new(Notify::new()),
            settlement_release: Arc::new(Notify::new()),
        });
        let storage: Arc<dyn StorageLimiter> = limiter.clone();
        let lifecycle = Arc::new(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.join("managed-memory.lifecycle.lock"))
                .unwrap(),
        );
        lifecycle.lock_shared().unwrap();
        let memory_vfs = WalVfsDatabase::register(
            &memory_path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let memory = claw_memory::SqliteMemory::open_with_managed_storage(
            &memory_path,
            2,
            &limits,
            Arc::clone(&storage),
            lifecycle,
            memory_vfs.clone(),
        )
        .await
        .unwrap();
        let memory_pool = memory.runtime_shared_pool().await.unwrap();
        let mut first = memory_pool.acquire().await.unwrap();
        let mut second = memory_pool.acquire().await.unwrap();
        for connection in [&mut first, &mut second] {
            let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            let max_pages: i64 = sqlx::query_scalar("PRAGMA max_page_count")
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert_eq!(mode, "wal");
            assert_eq!(max_pages as u64, limits.memory_db_bytes / page_size as u64);
        }
        second.close().await.unwrap();
        let mut reconnected = memory_pool.acquire().await.unwrap();
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&mut *reconnected)
            .await
            .unwrap();
        let max_pages: i64 = sqlx::query_scalar("PRAGMA max_page_count")
            .fetch_one(&mut *reconnected)
            .await
            .unwrap();
        assert_eq!(max_pages as u64, limits.memory_db_bytes / page_size as u64);
        drop(reconnected);
        drop(first);
        let manager = Arc::new(
            SessionManager::from_shared_pool(
                memory_pool,
                &limits,
                Arc::clone(&storage),
                Some(memory_vfs.clone()),
            )
            .await
            .unwrap(),
        );
        manager.bind_storage_limits(limits, 30).await.unwrap();

        let graph_vfs = WalVfsDatabase::register(
            &graph_path,
            WalDatabase::Graph,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let checkpoints = crate::CheckpointManager::open_with_managed_storage(
            &graph_path,
            &limits,
            Arc::clone(&storage),
            graph_vfs.clone(),
        )
        .await
        .unwrap();
        let graph_pool = checkpoints.shared_pool();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&graph_pool)
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        let store = Arc::new(
            crate::SqliteCheckpointStore::from_shared_pool(
                graph_pool,
                &graph_path,
                &limits,
                storage,
                Some(graph_vfs),
            )
            .await
            .unwrap(),
        );
        let graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        ));
        manager
            .bind_storage_layout(store.database_identity().unwrap(), &memory_backups)
            .await
            .unwrap();
        manager
            .bind_retention(
                Arc::clone(&graph),
                Arc::clone(&store),
                Arc::new(crate::StateBackupManager::new(
                    memory_path,
                    memory_backups,
                    3,
                )),
            )
            .unwrap();
        ManagedRetentionFixture {
            _directory: directory,
            memory,
            manager,
            checkpoints,
            store,
            graph,
            limiter,
            memory_vfs,
            limits,
            requests,
        }
    }

    #[tokio::test]
    async fn managed_retention_collects_and_purges_with_small_transaction_cap() {
        let phases = vec![crate::ToolActionPhase::Committed; 20];
        let fixture = managed_retention_fixture(&phases, false).await;
        let mut previous = 20;
        let mut rounds = 0;
        while previous > 2 && rounds < 10 {
            let deleted = fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 2)
                .await
                .unwrap();
            assert!(deleted > 0, "each completed round must remove requests");
            let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_requests")
                .fetch_one(&fixture.manager.pool)
                .await
                .unwrap();
            assert_eq!(remaining, previous - deleted as i64);
            previous = remaining;
            rounds += 1;
        }
        assert_eq!(previous, 2);
        assert!(
            rounds > 1,
            "the test must cover consecutive collection rounds"
        );
        for (index, (_, run_id)) in fixture.requests.iter().enumerate() {
            assert_eq!(
                fixture.store.load(run_id).await.unwrap().is_some(),
                index >= 18
            );
        }
        {
            let demands = fixture.limiter.graph_demands.lock().unwrap();
            assert!(
                demands.len() >= 2,
                "collect and purge must both reserve WAL"
            );
            assert!(
                demands
                    .iter()
                    .all(|bytes| *bytes == fixture.limits.wal_transaction_growth_bytes),
                "every graph transaction must reserve its configured cap: {demands:?}"
            );
        }
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn managed_retention_purges_with_other_graph_wal_reserved() {
        let fixture = managed_retention_fixture(&[crate::ToolActionPhase::Committed], true).await;
        let mut held = fixture
            .limiter
            .ledger
            .reserve(&[StorageDemand {
                class: StorageClass::GraphWalRecovery,
                bytes: 2 * 1024 * 1024,
            }])
            .await
            .unwrap();
        assert!(
            fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .unwrap()
                .collected
        );
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            1
        );
        assert!(
            fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .is_none()
        );
        {
            let demands = fixture.limiter.graph_demands.lock().unwrap();
            assert!(
                !demands.is_empty(),
                "purge must reserve a real Graph WAL grant"
            );
            assert!(
                demands
                    .iter()
                    .all(|bytes| *bytes == fixture.limits.wal_transaction_growth_bytes),
                "purge must reserve its configured cap: {demands:?}"
            );
        }
        held.release().await.unwrap();
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    async fn stored_progress(fixture: &ManagedRetentionFixture) -> GraphGc {
        let encoded: String = sqlx::query_scalar(
            "SELECT graph_gc FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(&fixture.requests[0].0.namespace)
        .bind(&fixture.requests[0].0.thread_id)
        .bind(&fixture.requests[0].0.request_id)
        .fetch_one(&fixture.manager.pool)
        .await
        .unwrap();
        serde_json::from_str(&encoded).unwrap()
    }

    async fn request_row_exists(fixture: &ManagedRetentionFixture) -> bool {
        let owner = &fixture.requests[0].0;
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?)",
        )
        .bind(&owner.namespace)
        .bind(&owner.thread_id)
        .bind(&owner.request_id)
        .fetch_one(&fixture.manager.pool)
        .await
        .unwrap();
        exists != 0
    }

    #[tokio::test]
    async fn managed_retention_retries_interrupted_memory_and_graph_reservations() {
        let fixture = managed_retention_fixture(&[crate::ToolActionPhase::Committed], false).await;
        fixture
            .limiter
            .fail_memory_once
            .store(true, Ordering::Release);
        assert!(matches!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert!(matches!(
            stored_progress(&fixture).await,
            GraphGc::Tracking { .. }
        ));
        assert!(
            !fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .unwrap()
                .collected
        );
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );

        fixture
            .limiter
            .fail_graph_once
            .store(true, Ordering::Release);
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            0
        );
        assert!(matches!(
            stored_progress(&fixture).await,
            GraphGc::BatchPrepared { .. }
        ));
        assert!(
            !fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .unwrap()
                .collected
        );
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );

        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            1
        );
        assert!(
            fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .is_none()
        );
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_request_receipts")
            .fetch_one(&fixture.manager.pool)
            .await
            .unwrap();
        assert_eq!(receipts, 1);
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn managed_retention_retries_after_graph_commit_and_memory_rollback() {
        let fixture = managed_retention_fixture_with(
            &[crate::ToolActionPhase::Committed],
            FixtureSeed {
                reject_collected_progress: true,
                ..FixtureSeed::default()
            },
        )
        .await;
        let result = fixture
            .manager
            .maintain_runtime_retention("runtime", 30, 0)
            .await;
        assert!(matches!(&result, Err(ClawError::Database(_))), "{result:?}");
        assert!(matches!(
            stored_progress(&fixture).await,
            GraphGc::BatchPrepared { .. }
        ));
        assert!(
            fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .unwrap()
                .collected
        );
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );

        let guard = fixture
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MemoryWalRecovery,
                bytes: fixture.limits.wal_transaction_growth_bytes,
            }])
            .await
            .unwrap();
        let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None)
            .await
            .unwrap();
        let mut connection = ManagedWalConnection::bind(
            fixture.manager.pool.clone(),
            fixture.memory_vfs.clone(),
            reservation,
        )
        .await
        .unwrap();
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("DROP TRIGGER test_reject_collected_progress")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            1
        );
        assert!(
            fixture
                .store
                .load(&fixture.requests[0].1)
                .await
                .unwrap()
                .is_none()
        );
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_request_receipts")
            .fetch_one(&fixture.manager.pool)
            .await
            .unwrap();
        assert_eq!(receipts, 1);
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn managed_retention_preserves_pending_actions_and_legacy_ownership() {
        for phase in [
            crate::ToolActionPhase::Prepared,
            crate::ToolActionPhase::Uncertain,
        ] {
            let fixture = managed_retention_fixture(&[phase], false).await;
            assert!(
                fixture
                    .manager
                    .maintain_runtime_retention("runtime", 30, 0)
                    .await
                    .is_err()
            );
            let (owner, run_id) = &fixture.requests[0];
            assert!(
                fixture
                    .manager
                    .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(request_row_exists(&fixture).await);
            assert!(!fixture.store.load(run_id).await.unwrap().unwrap().collected);
            assert_eq!(
                fixture
                    .store
                    .load_action(run_id, "call")
                    .await
                    .unwrap()
                    .unwrap()
                    .phase,
                phase
            );
            assert_eq!(
                fixture.limiter.ledger.status().await.unwrap().reservations,
                0
            );
            fixture.manager.close().await;
            fixture.memory.close().await;
            fixture.store.close().await;
            fixture.checkpoints.close().await;
        }
        let fixture = managed_retention_fixture_with(
            &[crate::ToolActionPhase::Committed],
            FixtureSeed {
                unowned_first: true,
                ..FixtureSeed::default()
            },
        )
        .await;
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            0
        );
        let (owner, run_id) = &fixture.requests[0];
        assert!(
            fixture
                .store
                .load(run_id)
                .await
                .unwrap()
                .unwrap()
                .owner
                .is_none()
        );
        assert!(
            fixture
                .manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(request_row_exists(&fixture).await);
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn managed_retention_preserves_request_referenced_by_backup() {
        let fixture = managed_retention_fixture_with(
            &[crate::ToolActionPhase::Committed],
            FixtureSeed {
                backup_first: true,
                ..FixtureSeed::default()
            },
        )
        .await;
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            0
        );
        let (owner, run_id) = &fixture.requests[0];
        assert!(fixture.store.load(run_id).await.unwrap().is_some());
        assert!(
            fixture
                .manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(request_row_exists(&fixture).await);
        assert!(matches!(
            stored_progress(&fixture).await,
            GraphGc::Tracking { .. }
        ));
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn cancelled_managed_retention_holds_locks_until_graph_receipt_settles() {
        use std::time::Duration;

        let fixture = managed_retention_fixture(&[crate::ToolActionPhase::Committed], false).await;
        fixture
            .limiter
            .block_graph_once
            .store(true, Ordering::Release);
        let manager = Arc::clone(&fixture.manager);
        let waiter =
            tokio::spawn(async move { manager.maintain_runtime_retention("runtime", 30, 0).await });
        tokio::time::timeout(
            Duration::from_secs(5),
            fixture.limiter.reserve_entered.notified(),
        )
        .await
        .expect("the graph writer must reach the reservation");
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        let maintenance = fixture.manager.retention.get().unwrap().maintenance.clone();
        assert!(maintenance.try_start().await.unwrap().is_none());
        assert!(fixture.store.try_collection_lock().await.unwrap().is_none());
        let run_ids = vec![fixture.requests[0].1.clone()];
        let mut run_waiter = Box::pin(fixture.graph.lock_runs(&run_ids));
        assert!(futures::poll!(run_waiter.as_mut()).is_pending());

        fixture.limiter.reserve_release.notify_one();
        tokio::time::timeout(
            Duration::from_secs(10),
            fixture.limiter.settlement_entered.notified(),
        )
        .await
        .expect("the graph commit must reach receipt settlement");
        assert!(
            fixture
                .store
                .load(&run_ids[0])
                .await
                .unwrap()
                .unwrap()
                .collected
        );
        assert!(fixture.limiter.ledger.status().await.unwrap().reservations >= 2);
        assert!(maintenance.try_start().await.unwrap().is_none());
        assert!(fixture.store.try_collection_lock().await.unwrap().is_none());
        assert!(futures::poll!(run_waiter.as_mut()).is_pending());

        fixture.limiter.settlement_release.notify_one();
        let run_guards = tokio::time::timeout(Duration::from_secs(10), run_waiter)
            .await
            .expect("the run lock must outlive actual receipt settlement");
        let (maintenance_guard, operation_guard) =
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if let Some(maintenance_guard) = maintenance.try_start().await.unwrap()
                        && let Some(operation_guard) =
                            fixture.store.try_collection_lock().await.unwrap()
                    {
                        break (maintenance_guard, operation_guard);
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the worker must release maintenance and operation locks");
        drop(run_guards);
        drop(maintenance_guard);
        drop(operation_guard);
        assert!(fixture.store.load(&run_ids[0]).await.unwrap().is_none());
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn managed_retention_releases_media_payload_references_before_graph_purge() {
        use sha2::{Digest, Sha256};

        let fixture = managed_retention_fixture(&[crate::ToolActionPhase::Committed], true).await;
        let (owner, run_id) = &fixture.requests[0];
        let root = fixture._directory.path();
        let graph_path = root.join("graph.sqlite3");
        let graph_vfs = WalVfsDatabase::register(
            &graph_path,
            WalDatabase::Graph,
            fixture.limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let limiter: Arc<dyn StorageLimiter> = fixture.limiter.ledger.clone();
        let media = crate::media::MediaStore::open(
            fixture.checkpoints.shared_pool(),
            graph_vfs.clone(),
            limiter,
            root,
            &graph_path,
            fixture.limits,
        )
        .await
        .unwrap();
        let id = "12345678901234567890123456789012";
        let missing_run_id = "23456789012345678901234567890123";
        let data = vec![42_u8; 80 * 1024];
        let digest = format!("{:x}", Sha256::digest(&data));
        let reference = claw_api::media::MediaRef {
            id: id.into(),
            mime_type: "image/png".into(),
            length: data.len() as u64,
            sha256: digest.clone(),
        };
        let mut file_guard = fixture
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: data.len() as u64 * 2,
            }])
            .await
            .unwrap();
        for object in [id, missing_run_id] {
            std::fs::write(root.join("media").join(format!("{object}.bin")), &data).unwrap();
        }
        claw_api::storage_budget::commit_storage_reservation(file_guard.as_mut())
            .await
            .unwrap();
        let guard = fixture
            .limiter
            .reserve(&[
                StorageDemand {
                    class: StorageClass::GraphDatabase,
                    bytes: 16 * 1024,
                },
                StorageDemand {
                    class: StorageClass::GraphWalRecovery,
                    bytes: fixture.limits.wal_transaction_growth_bytes,
                },
            ])
            .await
            .unwrap();
        let reservation = ManagedWalReservation::new(guard, WalDatabase::Graph, None)
            .await
            .unwrap();
        let mut connection =
            ManagedWalConnection::bind(fixture.checkpoints.shared_pool(), graph_vfs, reservation)
                .await
                .unwrap();
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            for (object, graph_run) in [
                (id, run_id.as_str()),
                (missing_run_id, "missing-historical-run"),
            ] {
                sqlx::query("INSERT INTO media_objects (id, mime_type, length, sha256, namespace, thread_id, request_id, trace_id, run_id, action_id, source, inline_data, created_at) VALUES (?, 'image/png', ?, ?, ?, ?, ?, ?, ?, 'capture', 'test-camera', NULL, '2026-11-20')")
                    .bind(object).bind(data.len() as i64).bind(&digest).bind(&owner.namespace).bind(&owner.thread_id)
                    .bind(&owner.request_id).bind(&owner.trace_id).bind(graph_run)
                    .execute(&mut *tx).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();

        let input_parts = vec![claw_api::ContentPart::ImageUrl {
            url: format!("https://example.invalid/{id}.png"),
            detail: None,
        }];
        let legacy_input = serde_json::to_string(&input_parts).unwrap();
        let original_request = fixture
            .manager
            .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
            .await
            .unwrap()
            .unwrap();
        let original_updated_at: String =
            sqlx::query_scalar("SELECT updated_at FROM runtime_requests WHERE request_id = ?")
                .bind(&owner.request_id)
                .fetch_one(&fixture.manager.pool)
                .await
                .unwrap();
        let guard = fixture
            .limiter
            .reserve(&[StorageDemand {
                class: StorageClass::MemoryWalRecovery,
                bytes: fixture.limits.wal_transaction_growth_bytes,
            }])
            .await
            .unwrap();
        let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None)
            .await
            .unwrap();
        let mut connection = ManagedWalConnection::bind(
            fixture.manager.pool.clone(),
            fixture.memory_vfs.clone(),
            reservation,
        )
        .await
        .unwrap();
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("UPDATE runtime_requests SET input_parts = ?, messages = ?, last_sequence = 256 WHERE request_id = ?")
                .bind(&legacy_input)
                .bind(serde_json::to_string(&vec![claw_api::Message {
                    role: claw_api::Role::User,
                    content: format!("Observed {id}").into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }]).unwrap())
                .bind(&owner.request_id)
                .execute(&mut *tx).await.unwrap();
            for sequence in 0_i64..257 {
                let event = claw_api::RuntimeEvent {
                    thread_id: owner.thread_id.clone(),
                    request_id: owner.request_id.clone(),
                    trace_id: owner.trace_id.clone(),
                    run_id: Some(original_request.run_id.clone()),
                    agent_id: Some(original_request.agent_id.clone()),
                    sequence: u64::try_from(sequence).unwrap(),
                    snapshot_fingerprint: original_request.snapshot_fingerprint.clone(),
                    state: claw_api::RunLifecycleState::Completed,
                    kind: claw_api::RuntimeEventKind::Token {
                        content: if sequence == 256 { id } else { "unrelated" }.into(),
                    },
                };
                sqlx::query("INSERT INTO runtime_events (namespace, thread_id, request_id, sequence, event, created_at) VALUES (?, ?, ?, ?, ?, '2026-11-20')")
                    .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(sequence).bind(serde_json::to_string(&event).unwrap())
                    .execute(&mut *tx).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        fixture
            .manager
            .ensure_session(&owner.thread_id, "Media history")
            .await
            .unwrap();
        fixture
            .manager
            .save_messages(
                &owner.thread_id,
                &[claw_api::Message {
                    role: claw_api::Role::User,
                    content: format!("Keep {id}").into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
            )
            .await
            .unwrap();

        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            0
        );
        let event_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_events")
            .fetch_one(&fixture.manager.pool)
            .await
            .unwrap();
        assert_eq!(
            event_count, 1,
            "a sweep must retire no more than 256 events"
        );
        assert!(fixture.store.load(run_id).await.unwrap().is_some());
        let pending = fixture
            .manager
            .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            pending.input_parts, input_parts,
            "an incomplete event sweep must not compact the payload"
        );

        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            0
        );
        let compact = fixture
            .manager
            .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
            .await
            .unwrap()
            .unwrap();
        assert!(acknowledged_payload_digest(&compact.user_message).is_some());
        assert!(compact.input_parts.is_empty());
        assert!(compact.messages.is_empty());
        assert!(super::super::request_payload_matches(
            &compact,
            &original_request.user_message,
            &input_parts
        ));
        assert!(!super::super::request_payload_matches(
            &compact,
            "changed request",
            &input_parts
        ));
        let updated_at: String =
            sqlx::query_scalar("SELECT updated_at FROM runtime_requests WHERE request_id = ?")
                .bind(&owner.request_id)
                .fetch_one(&fixture.manager.pool)
                .await
                .unwrap();
        assert_eq!(
            updated_at, original_updated_at,
            "compaction must preserve retention age"
        );
        assert_eq!(
            media
                .collect(&fixture.manager)
                .await
                .unwrap()
                .removed_objects,
            0
        );
        assert_eq!(
            media
                .read(&reference, &owner.namespace, &owner.thread_id)
                .await
                .unwrap(),
            data
        );

        fixture
            .limiter
            .fail_graph_once
            .store(true, Ordering::Release);
        let failed = fixture
            .manager
            .maintain_runtime_retention("runtime", 30, 0)
            .await;
        assert!(
            matches!(&failed, Err(ClawError::ResourceLimit(_))),
            "{failed:?}"
        );
        let after_failure = fixture
            .manager
            .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after_failure.user_message, compact.user_message,
            "retry must not hash an existing digest again"
        );
        assert!(fixture.store.load(run_id).await.unwrap().is_some());
        assert_eq!(
            media
                .read(&reference, &owner.namespace, &owner.thread_id)
                .await
                .unwrap(),
            data
        );
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            0
        );

        fixture
            .manager
            .save_messages(&owner.thread_id, &[])
            .await
            .unwrap();
        let report = media.collect(&fixture.manager).await.unwrap();
        assert_eq!(report.removed_objects, 1);
        assert_eq!(report.removed_file_bytes, data.len() as u64);
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            1
        );
        assert!(fixture.store.load(run_id).await.unwrap().is_none());
        assert!(!request_row_exists(&fixture).await);
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_request_receipts")
            .fetch_one(&fixture.manager.pool)
            .await
            .unwrap();
        assert_eq!(receipts, 1);
        for _ in 0..2 {
            assert_eq!(
                media
                    .collect(&fixture.manager)
                    .await
                    .unwrap()
                    .removed_objects,
                0
            );
        }
        let retained: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_objects WHERE id = ?")
            .bind(missing_run_id)
            .fetch_one(&fixture.checkpoints.shared_pool())
            .await
            .unwrap();
        assert_eq!(
            retained, 1,
            "a missing historical owner is not evidence that media may be deleted"
        );
        assert!(
            root.join("media")
                .join(format!("{missing_run_id}.bin"))
                .is_file()
        );
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        drop(media);
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    async fn independent_review_memory_connection(
        fixture: &ManagedRetentionFixture,
    ) -> ManagedWalConnection {
        let guard = fixture
            .limiter
            .reserve(&[
                StorageDemand {
                    class: StorageClass::MemoryDatabase,
                    bytes: 256 * 1024,
                },
                StorageDemand {
                    class: StorageClass::MemoryWalRecovery,
                    bytes: fixture.limits.wal_transaction_growth_bytes,
                },
            ])
            .await
            .unwrap();
        let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None)
            .await
            .unwrap();
        ManagedWalConnection::bind(
            fixture.manager.pool.clone(),
            fixture.memory_vfs.clone(),
            reservation,
        )
        .await
        .unwrap()
    }

    async fn independent_review_request_payload(
        fixture: &ManagedRetentionFixture,
    ) -> (String, String, String, String, String, String, i64) {
        sqlx::query_as(
            "SELECT user_message, input_parts, tool_profile, messages, graph_gc, lifecycle_state, ack_required FROM runtime_requests WHERE thread_id = ? AND request_id = ?",
        )
        .bind(&fixture.requests[0].0.thread_id)
        .bind(&fixture.requests[0].0.request_id)
        .fetch_one(&fixture.manager.pool)
        .await
        .unwrap()
    }

    async fn independent_review_events_and_receipts(
        fixture: &ManagedRetentionFixture,
    ) -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM runtime_events), (SELECT COUNT(*) FROM runtime_request_receipts)",
        )
        .fetch_one(&fixture.manager.pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn independent_review_retention_preserves_unacknowledged_media_request() {
        let fixture = managed_retention_fixture(&[crate::ToolActionPhase::Committed], true).await;
        let (owner, run_id) = &fixture.requests[0];
        let mut connection = independent_review_memory_connection(&fixture).await;
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query(
                "UPDATE runtime_requests SET messages = ?, lifecycle_state = 'completed_pending_ack', ack_required = 1 WHERE thread_id = ? AND request_id = ?",
            )
            .bind(serde_json::to_string(&[claw_api::Message {
                role: claw_api::Role::Assistant,
                content: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }]).unwrap())
            .bind(&owner.thread_id)
            .bind(&owner.request_id)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO runtime_events (namespace, thread_id, request_id, sequence, event, created_at) VALUES (?, ?, ?, 1, ?, '2026-11-29')",
            )
            .bind(&owner.namespace)
            .bind(&owner.thread_id)
            .bind(&owner.request_id)
            .bind(r#"{"media_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        let before = independent_review_request_payload(&fixture).await;
        for _ in 0..3 {
            assert_eq!(
                fixture
                    .manager
                    .maintain_runtime_retention("runtime", 30, 0)
                    .await
                    .unwrap(),
                0
            );
        }
        assert_eq!(independent_review_request_payload(&fixture).await, before);
        assert_eq!(
            independent_review_events_and_receipts(&fixture).await,
            (1, 0)
        );
        assert!(fixture.store.load(run_id).await.unwrap().unwrap().collected);
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }

    #[tokio::test]
    async fn independent_review_retention_compaction_rolls_back_before_graph_purge() {
        let fixture = managed_retention_fixture(&[crate::ToolActionPhase::Committed], true).await;
        let (owner, run_id) = &fixture.requests[0];
        let has_media_table: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'media_objects')",
        )
        .fetch_one(&fixture.checkpoints.shared_pool())
        .await
        .unwrap();
        assert!(
            !has_media_table,
            "this fixture must exercise legacy stores without media storage"
        );
        let mut connection = independent_review_memory_connection(&fixture).await;
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query(
            "UPDATE runtime_requests SET messages = ?, graph_gc = ? WHERE thread_id = ? AND request_id = ?",
        )
        .bind(
            serde_json::to_string(&[claw_api::Message {
                role: claw_api::Role::Assistant,
                content: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            }])
            .unwrap(),
        )
        .bind(serde_json::to_string(&GraphGc::BatchCollected {
            store_id: fixture.store.database_identity().unwrap().to_string(),
            run_ids: vec![run_id.clone()],
        }).unwrap())
        .bind(&owner.thread_id)
        .bind(&owner.request_id)
        .execute(&mut *tx)
        .await
        .unwrap();
            sqlx::query(
                "INSERT INTO runtime_events (namespace, thread_id, request_id, sequence, event, created_at) VALUES (?, ?, ?, 1, ?, '2026-11-29')",
            )
            .bind(&owner.namespace)
            .bind(&owner.thread_id)
            .bind(&owner.request_id)
            .bind(r#"{"media_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "CREATE TRIGGER review_reject_compaction BEFORE UPDATE OF user_message ON runtime_requests BEGIN SELECT RAISE(ABORT, 'review compaction rollback'); END",
            )
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        let before = independent_review_request_payload(&fixture).await;
        let result = fixture
            .manager
            .maintain_runtime_retention("runtime", 30, 0)
            .await;
        assert!(
            matches!(&result, Err(ClawError::Database(reason)) if reason.contains("review compaction rollback")),
            "{result:?}"
        );
        assert!(fixture.store.load(run_id).await.unwrap().unwrap().collected);
        let after = independent_review_request_payload(&fixture).await;
        assert_eq!(
            (&after.0, &after.1, &after.2, &after.3, &after.5, after.6),
            (
                &before.0, &before.1, &before.2, &before.3, &before.5, before.6
            )
        );
        assert_eq!(
            independent_review_events_and_receipts(&fixture).await,
            (1, 0)
        );
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );

        let mut connection = independent_review_memory_connection(&fixture).await;
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("DROP TRIGGER review_reject_compaction")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "CREATE TRIGGER review_reject_receipt BEFORE INSERT ON runtime_request_receipts BEGIN SELECT RAISE(ABORT, 'review receipt rollback'); END",
            ).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        let result = fixture
            .manager
            .maintain_runtime_retention("runtime", 30, 0)
            .await;
        assert!(
            matches!(&result, Err(ClawError::Database(reason)) if reason.contains("review receipt rollback")),
            "{result:?}"
        );
        assert!(
            fixture.store.load(run_id).await.unwrap().is_none(),
            "graph purge must commit independently before the memory receipt fault"
        );
        let after = independent_review_request_payload(&fixture).await;
        assert_eq!(
            (&after.0, &after.1, &after.2, &after.3, &after.5, after.6),
            (
                &before.0, &before.1, &before.2, &before.3, &before.5, before.6
            )
        );
        assert_eq!(
            independent_review_events_and_receipts(&fixture).await,
            (1, 0)
        );
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );

        let mut connection = independent_review_memory_connection(&fixture).await;
        {
            let (connection, _) = connection.parts().unwrap();
            let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("DROP TRIGGER review_reject_receipt")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        connection
            .finish(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        assert_eq!(
            fixture
                .manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            independent_review_events_and_receipts(&fixture).await,
            (0, 1)
        );
        assert!(!request_row_exists(&fixture).await);
        let replay = fixture
            .manager
            .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
            .await
            .unwrap()
            .unwrap();
        assert!(super::super::request_payload_matches(
            &replay,
            "request",
            &[]
        ));
        assert!(!super::super::request_payload_matches(
            &replay,
            "different request",
            &[]
        ));
        assert_eq!(
            fixture.limiter.ledger.status().await.unwrap().reservations,
            0
        );
        fixture.manager.close().await;
        fixture.memory.close().await;
        fixture.store.close().await;
        fixture.checkpoints.close().await;
    }
}
