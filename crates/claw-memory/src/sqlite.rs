#![cfg(feature = "sqlite")]

use async_trait::async_trait;
use claw_api::storage_budget::WalWriteScope;
use claw_api::{Memory, MemoryCapacityStatus, MemoryEntry, MemoryMetadata, Result, SearchResult};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, Sqlite, SqliteConnection, SqlitePool};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, warn};

/// 批量插入的记录类型
type MemoryInsertTuple = (String, String, String, String, String, f64);
const MAX_SEARCH_RESULTS: usize = 1_000;
const WAL_SETTLEMENT_PENDING: &str = "WAL reservation settlement remains pending:";

/// R18 记忆衰减半衰期（天）：`2^(-age_days/τ)`，τ=30 天。
const DECAY_HALF_LIFE_DAYS: f64 = 30.0;

/// 豁免年龄衰减的记忆标签（策展/晋升/长期记忆；前向兼容字面 pinned/curated）。
/// 豁免行只按相关度与重要性加权，不乘时间衰减因子。
const EXEMPT_DECAY_TAGS: [&str; 5] = [
    "promoted",
    "long-term",
    "approved_candidate",
    "pinned",
    "curated",
];
const MEMORY_SCHEMA: &[&str] = &[
    r"
    CREATE TABLE IF NOT EXISTS memories (
        id TEXT PRIMARY KEY,
        content TEXT NOT NULL,
        metadata TEXT NOT NULL,
        embedding BLOB,
        created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
        source TEXT DEFAULT '',
        timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
        importance REAL DEFAULT 0.0
    )
    ",
    r"
    CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
        content,
        content='memories',
        content_rowid='rowid'
    )
    ",
    r"
    CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
        INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
    END
    ",
    r"
    CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
        INSERT INTO memories_fts(memories_fts, rowid, content) VALUES('delete', old.rowid, old.content);
    END
    ",
    r"
    CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
        INSERT INTO memories_fts(memories_fts, rowid, content) VALUES('delete', old.rowid, old.content);
        INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
    END
    ",
];

enum MemoryWriteFailure {
    NotCommitted(claw_api::ClawError),
    Unknown(claw_api::ClawError),
}

type MemoryWriteResult<T> = std::result::Result<T, MemoryWriteFailure>;

struct RequestMemoryWait {
    work: claw_api::WorkReservation,
    finished: bool,
}

impl Drop for RequestMemoryWait {
    fn drop(&mut self) {
        if !self.finished {
            self.work.mark_retained();
        }
    }
}

/// SQLite transaction outcome established by the actual writer.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ManagedWalOutcome {
    /// The writer observed a successful commit.
    Committed,
    /// The writer observed a successful rollback or proved no write began.
    RolledBack,
}

struct ManagedWalEntry {
    allocation_id: String,
    guard: Box<dyn claw_api::storage_budget::StorageReservation>,
    settled: bool,
}

/// Detect a confirmed SQLite outcome whose WAL receipt still needs settlement.
#[doc(hidden)]
#[must_use]
pub fn is_managed_wal_settlement_pending(error: &claw_api::ClawError) -> bool {
    matches!(error, claw_api::ClawError::Execution(message) if message.contains(WAL_SETTLEMENT_PENDING))
}

async fn discard_managed_connection(
    connection: sqlx::pool::PoolConnection<Sqlite>,
    reason: String,
) -> claw_api::ClawError {
    match connection.close().await {
        Ok(()) => claw_api::ClawError::Execution(reason),
        Err(error) => claw_api::ClawError::Execution(format!(
            "{reason}; closing the SQLite connection failed: {error}"
        )),
    }
}

/// Own ledger guards and their VFS receipts for one SQLite transaction.
#[doc(hidden)]
pub struct ManagedWalReservation {
    grant: Arc<crate::sqlite_vfs::WalGrant>,
    entries: Vec<ManagedWalEntry>,
    receipts: Option<crate::sqlite_vfs::WalReceipts>,
    outcome: Option<ManagedWalOutcome>,
    never_started: bool,
}

impl ManagedWalReservation {
    /// Mark the first durable guard for VFS receipt settlement.
    pub async fn new(
        mut guard: Box<dyn claw_api::storage_budget::StorageReservation>,
        database: claw_api::storage_budget::WalDatabase,
        request_trace_id: Option<&str>,
    ) -> Result<Self> {
        let allocation = guard.wal_allocation().await?;
        if allocation.database() != database || allocation.request_trace_id() != request_trace_id {
            return Err(claw_api::ClawError::Execution(
                "WAL allocation does not match its database or request owner".to_string(),
            ));
        }
        let allocation_id = allocation.allocation_id().to_string();
        let grant = crate::sqlite_vfs::WalGrant::new(allocation)?;
        Ok(Self {
            grant,
            entries: vec![ManagedWalEntry {
                allocation_id,
                guard,
                settled: false,
            }],
            receipts: None,
            outcome: None,
            never_started: false,
        })
    }

    /// Add a second already-reserved guard before the SQLite write needs it.
    pub async fn add(
        &mut self,
        mut guard: Box<dyn claw_api::storage_budget::StorageReservation>,
    ) -> Result<()> {
        if self.outcome.is_some() {
            return Err(claw_api::ClawError::Execution(
                "cannot add a WAL allocation after settlement started".to_string(),
            ));
        }
        let allocation = guard.wal_allocation().await?;
        let allocation_id = allocation.allocation_id().to_string();
        self.grant.add_allocation(allocation)?;
        self.entries.push(ManagedWalEntry {
            allocation_id,
            guard,
            settled: false,
        });
        Ok(())
    }

    /// Return the grant that the same worker binds to its SQLite connection.
    #[must_use]
    pub fn grant(&self) -> Arc<crate::sqlite_vfs::WalGrant> {
        Arc::clone(&self.grant)
    }

    /// Establish zero growth only when no SQLite worker ever claimed the grant.
    pub fn finish_unbound(&mut self) -> Result<()> {
        self.grant.finish_unbound()?;
        self.never_started = true;
        Ok(())
    }

    /// Settle after the writer stopped and the VFS detached its connection.
    ///
    /// Receipts and any unsettled guards remain available if this returns an
    /// error, so the owner may retry the same confirmed outcome.
    pub async fn settle(&mut self, outcome: ManagedWalOutcome) -> Result<()> {
        if self.never_started && outcome == ManagedWalOutcome::Committed {
            return Err(claw_api::ClawError::Execution(
                "unstarted WAL transaction cannot be marked committed".to_string(),
            ));
        }
        if self.outcome.is_some_and(|previous| previous != outcome) {
            return Err(claw_api::ClawError::Execution(
                "WAL transaction outcome changed during settlement".to_string(),
            ));
        }
        self.outcome = Some(outcome);
        if self.receipts.is_none() {
            self.receipts = Some(self.grant.take_receipts()?);
        }
        let receipts = self.receipts.as_ref().ok_or_else(|| {
            claw_api::ClawError::Execution("WAL receipts are unavailable".to_string())
        })?;
        if receipts.receipts.len() != self.entries.len()
            || self
                .entries
                .iter()
                .zip(&receipts.receipts)
                .any(|(entry, receipt)| entry.allocation_id != receipt.allocation_id())
        {
            return Err(claw_api::ClawError::Execution(
                "WAL receipts do not match their allocations".to_string(),
            ));
        }
        for (entry, receipt) in self.entries.iter_mut().zip(&receipts.receipts) {
            if entry.settled {
                continue;
            }
            for attempt in 0..3 {
                let result = match outcome {
                    ManagedWalOutcome::Committed => {
                        entry.guard.commit_with_wal_receipt(receipt).await
                    }
                    ManagedWalOutcome::RolledBack => {
                        entry.guard.release_with_wal_receipt(receipt).await
                    }
                };
                match result {
                    Ok(()) => {
                        entry.settled = true;
                        break;
                    }
                    Err(claw_api::ClawError::Busy { scope, .. })
                        if scope == "storage_accounting" && attempt < 2 =>
                    {
                        tokio::time::sleep(Duration::from_millis(25 * (1_u64 << attempt))).await;
                    }
                    Err(error) => {
                        return Err(claw_api::ClawError::Execution(format!(
                            "{WAL_SETTLEMENT_PENDING} {error}"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

/// One pooled connection bound to one persisted WAL reservation.
///
/// The caller owns this guard, its SQLite transaction and any work permit in
/// an existing owned task. `finish` requires a confirmed commit or rollback;
/// an unknown outcome must use `discard` and retain the ledger allocation.
#[doc(hidden)]
pub struct ManagedWalConnection {
    connection: Option<sqlx::pool::PoolConnection<Sqlite>>,
    vfs: crate::sqlite_vfs::WalVfsDatabase,
    reservation: ManagedWalReservation,
}

impl ManagedWalConnection {
    /// Bind the reservation before beginning any SQLite transaction.
    pub async fn bind(
        pool: SqlitePool,
        vfs: crate::sqlite_vfs::WalVfsDatabase,
        mut reservation: ManagedWalReservation,
    ) -> Result<Self> {
        let connection = match pool.acquire().await {
            Ok(connection) => connection,
            Err(error) => {
                reservation.finish_unbound()?;
                reservation.settle(ManagedWalOutcome::RolledBack).await?;
                return Err(claw_api::ClawError::Database(error.to_string()));
            }
        };
        let mut owner = Self {
            connection: Some(connection),
            vfs,
            reservation,
        };
        let grant = owner.reservation.grant();
        let result = match owner.connection.as_mut() {
            Some(connection) => owner.vfs.bind(connection, grant).await,
            None => Err(claw_api::ClawError::Execution(
                "managed SQLite connection is unavailable".to_string(),
            )),
        };
        if let Err(error) = result {
            let reason = format!("could not bind managed WAL grant: {error}");
            let error = match owner.connection.take() {
                Some(connection) => discard_managed_connection(connection, reason).await,
                None => claw_api::ClawError::Execution(reason),
            };
            if owner.reservation.finish_unbound().is_ok() {
                owner
                    .reservation
                    .settle(ManagedWalOutcome::RolledBack)
                    .await?;
            }
            return Err(error);
        }
        Ok(owner)
    }

    /// Borrow this connection and its reservation without changing ownership.
    pub fn parts(&mut self) -> Result<(&mut SqliteConnection, &mut ManagedWalReservation)> {
        let connection = self.connection.as_deref_mut().ok_or_else(|| {
            claw_api::ClawError::Execution("managed SQLite connection is unavailable".to_string())
        })?;
        Ok((connection, &mut self.reservation))
    }

    /// Detach and settle after the actual transaction's outcome is confirmed.
    pub async fn finish(mut self, outcome: ManagedWalOutcome) -> Result<()> {
        let grant = self.reservation.grant();
        let result = match self.connection.as_mut() {
            Some(connection) => self.vfs.unbind(connection, grant).await,
            None => Err(claw_api::ClawError::Execution(
                "managed SQLite connection is unavailable".to_string(),
            )),
        };
        if let Err(error) = result {
            return Err(self.discard(error).await);
        }
        let result = self.reservation.settle(outcome).await;
        // The transaction is finished and the grant is detached even if the
        // ledger still needs settlement, so this connection is safe to reuse.
        drop(self.connection.take());
        result
    }

    /// Await connection closure and keep the allocation when outcome is unknown.
    pub async fn discard(mut self, error: claw_api::ClawError) -> claw_api::ClawError {
        match self.connection.take() {
            Some(connection) => discard_managed_connection(connection, error.to_string()).await,
            None => claw_api::ClawError::Execution(error.to_string()),
        }
    }
}

impl Drop for ManagedWalConnection {
    fn drop(&mut self) {
        // A caller must explicitly finish or discard. This is only a fallback
        // if that owner itself is unexpectedly dropped.
        if let Some(connection) = self.connection.as_mut() {
            connection.close_on_drop();
        }
    }
}

/// Set WAL mode with a maintenance grant for the selected database.
///
/// The caller must keep its startup database reservation and lifecycle guard
/// in the owned task until this operation and any required close finish.
#[doc(hidden)]
pub async fn set_managed_journal_mode(
    pool: SqlitePool,
    wal_vfs: crate::sqlite_vfs::WalVfsDatabase,
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    database: claw_api::storage_budget::WalDatabase,
    transaction_growth_bytes: u64,
) -> Result<()> {
    use claw_api::storage_budget::{StorageClass, StorageDemand, WalDatabase};
    let wal_class = match database {
        WalDatabase::Memory => StorageClass::MemoryWal,
        WalDatabase::Graph => StorageClass::GraphWal,
    };
    let guard = limiter
        .reserve_wal_write(
            WalWriteScope::Independent,
            &[StorageDemand {
                class: wal_class,
                bytes: transaction_growth_bytes,
            }],
        )
        .await?;
    let reservation = ManagedWalReservation::new(guard, database, None).await?;
    let mut owner = ManagedWalConnection::bind(pool, wal_vfs, reservation).await?;
    let mode = match owner.parts() {
        Ok((connection, _)) => sqlx::query_scalar::<_, String>("PRAGMA journal_mode=WAL")
            .fetch_one(connection)
            .await
            .map_err(|error| {
                claw_api::ClawError::Execution(format!(
                    "SQLite journal mode outcome is unknown: {error}"
                ))
            }),
        Err(error) => Err(error),
    };
    match mode {
        Ok(mode) => {
            owner.finish(ManagedWalOutcome::Committed).await?;
            if mode.eq_ignore_ascii_case("wal") {
                Ok(())
            } else {
                Err(claw_api::ClawError::Database(format!(
                    "SQLite did not enable WAL mode: {mode}"
                )))
            }
        }
        Err(error) => Err(owner.discard(error).await),
    }
}

/// A trusted, compile-time schema statement or guarded column migration.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum ManagedSchemaStep {
    /// Execute one static schema statement.
    Statement(&'static str),
    /// Check and add a column while the same SQLite transaction is held.
    AddColumnIfMissing {
        /// Table inspected through SQLite's schema metadata.
        table: &'static str,
        /// Column whose absence permits the statement.
        column: &'static str,
        /// Trusted ALTER statement for the missing column.
        statement: &'static str,
    },
}

/// Preserve whether the original schema transaction was deferred or immediate.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum ManagedSchemaBegin {
    /// Match an original `BEGIN` transaction.
    Deferred,
    /// Match an original `BEGIN IMMEDIATE` transaction.
    Immediate,
}

/// Execute one schema statement with its own managed SQLite transaction.
///
/// This is for the host's static initialization and migration statements;
/// an existing multi-statement transaction must keep its original boundary.
#[doc(hidden)]
pub async fn execute_managed_schema_statement(
    pool: SqlitePool,
    vfs: crate::sqlite_vfs::WalVfsDatabase,
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    database: claw_api::storage_budget::WalDatabase,
    transaction_growth_bytes: u64,
    statement: &'static str,
) -> Result<()> {
    execute_managed_schema_transaction(
        pool,
        vfs,
        limiter,
        database,
        transaction_growth_bytes,
        ManagedSchemaBegin::Immediate,
        vec![ManagedSchemaStep::Statement(statement)],
    )
    .await
}

/// Execute trusted, compile-time schema steps in one managed transaction.
///
/// Column checks and their ALTER statements use the same SQLite transaction.
/// The owned worker retains the connection and reservation through completion.
#[doc(hidden)]
// Keep the database and original transaction boundary explicit at each caller.
#[allow(clippy::too_many_arguments)]
pub async fn execute_managed_schema_transaction(
    pool: SqlitePool,
    vfs: crate::sqlite_vfs::WalVfsDatabase,
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    database: claw_api::storage_budget::WalDatabase,
    transaction_growth_bytes: u64,
    begin: ManagedSchemaBegin,
    steps: Vec<ManagedSchemaStep>,
) -> Result<()> {
    use claw_api::storage_budget::{StorageClass, StorageDemand, WalDatabase};
    use sqlx::Connection;

    if transaction_growth_bytes == 0
        || steps.iter().any(|step| match step {
            ManagedSchemaStep::Statement(statement)
            | ManagedSchemaStep::AddColumnIfMissing { statement, .. } => {
                statement.len() > 256 * 1024
            }
        })
    {
        return Err(claw_api::ClawError::ResourceLimit(
            "invalid managed schema statement or WAL limit".to_string(),
        ));
    }
    let (database_class, wal_class) = match database {
        WalDatabase::Memory => (StorageClass::MemoryDatabase, StorageClass::MemoryWal),
        WalDatabase::Graph => (StorageClass::GraphDatabase, StorageClass::GraphWal),
    };
    tokio::spawn(async move {
        let guard = limiter
            .reserve_wal_write(
                WalWriteScope::Independent,
                &[
                    StorageDemand {
                        class: database_class,
                        bytes: 1024 * 1024,
                    },
                    StorageDemand {
                        class: wal_class,
                        bytes: transaction_growth_bytes,
                    },
                ],
            )
            .await?;
        let reservation = ManagedWalReservation::new(guard, database, None).await?;
        let mut owner = ManagedWalConnection::bind(pool, vfs, reservation).await?;
        use claw_api::storage_budget::StorageWriteOutcome;
        let outcome = async {
            let (connection, _) = match owner.parts() {
                Ok(parts) => parts,
                Err(error) => return StorageWriteOutcome::Uncertain(error),
            };
            let begin_sql = match begin {
                ManagedSchemaBegin::Deferred => "BEGIN",
                ManagedSchemaBegin::Immediate => "BEGIN IMMEDIATE",
            };
            let mut transaction = match connection.begin_with(begin_sql).await {
                Ok(transaction) => transaction,
                Err(error) => {
                    return StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                        format!("schema transaction outcome is unknown: {error}"),
                    ));
                }
            };
            let result: std::result::Result<(), sqlx::Error> = async {
                for step in steps {
                    match step {
                        ManagedSchemaStep::Statement(statement) => {
                            sqlx::query(statement).execute(&mut *transaction).await?;
                        }
                        ManagedSchemaStep::AddColumnIfMissing {
                            table,
                            column,
                            statement,
                        } => {
                            let count: i64 = sqlx::query_scalar(
                                "SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?",
                            )
                            .bind(table)
                            .bind(column)
                            .fetch_one(&mut *transaction)
                            .await?;
                            if count == 0 {
                                sqlx::query(statement).execute(&mut *transaction).await?;
                            }
                        }
                    }
                }
                Ok(())
            }
            .await;
            match result {
                Ok(()) => match transaction.commit().await {
                    Ok(()) => StorageWriteOutcome::Committed(()),
                    Err(error) => StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                        format!("schema commit outcome is unknown: {error}"),
                    )),
                },
                Err(error) => {
                    let full = error
                        .as_database_error()
                        .and_then(|error| error.code())
                        .is_some_and(|code| code == "13");
                    match transaction.rollback().await {
                        Ok(()) if full => StorageWriteOutcome::RolledBack(
                            claw_api::ClawError::ResourceLimit(error.to_string()),
                        ),
                        Ok(()) => StorageWriteOutcome::RolledBack(claw_api::ClawError::Database(
                            error.to_string(),
                        )),
                        Err(rollback) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "schema rollback outcome is unknown: {error}; {rollback}"
                            )))
                        }
                    }
                }
            }
        }
        .await;
        match outcome {
            StorageWriteOutcome::Committed(()) => owner.finish(ManagedWalOutcome::Committed).await,
            StorageWriteOutcome::RolledBack(error) => {
                owner.finish(ManagedWalOutcome::RolledBack).await?;
                Err(error)
            }
            StorageWriteOutcome::Uncertain(error) => Err(owner.discard(error).await),
        }
    })
    .await
    .map_err(|error| {
        claw_api::ClawError::Execution(format!("schema SQLite worker failed: {error}"))
    })?
}

fn memory_write_demands(payload_bytes: usize) -> [claw_api::storage_budget::StorageDemand; 2] {
    use claw_api::storage_budget::{StorageClass, StorageDemand};
    let payload = u64::try_from(payload_bytes).unwrap_or(u64::MAX);
    [
        StorageDemand {
            class: StorageClass::MemoryDatabase,
            bytes: payload.saturating_mul(4).saturating_add(256 * 1024),
        },
        StorageDemand {
            class: StorageClass::MemoryWal,
            bytes: payload.saturating_mul(8).saturating_add(512 * 1024),
        },
    ]
}

fn memory_metadata_size(metadata: &MemoryMetadata) -> Result<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("memory metadata size overflow"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, metadata)
        .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
    Ok(counter.0)
}

fn memory_delete_payload<'a>(ids: impl IntoIterator<Item = &'a str>) -> Result<usize> {
    let mut count = 0_usize;
    let mut bytes = 0_usize;
    for id in ids {
        count = count.checked_add(1).ok_or_else(|| {
            claw_api::ClawError::ResourceLimit("memory delete input is too large".to_string())
        })?;
        bytes = bytes.checked_add(id.len()).ok_or_else(|| {
            claw_api::ClawError::ResourceLimit("memory delete input is too large".to_string())
        })?;
    }
    let retained = count
        .checked_mul(std::mem::size_of::<String>())
        .and_then(|overhead| bytes.checked_add(overhead))
        .ok_or_else(|| {
            claw_api::ClawError::ResourceLimit("memory delete input is too large".to_string())
        })?;
    if retained > claw_api::ResourceLimits::default().max_retained_bytes {
        return Err(claw_api::ClawError::ResourceLimit(
            "memory delete input exceeds retained byte limit".to_string(),
        ));
    }
    Ok(bytes)
}

fn memory_write_outcome<T>(
    result: MemoryWriteResult<T>,
) -> claw_api::storage_budget::StorageWriteOutcome<T> {
    use claw_api::storage_budget::StorageWriteOutcome;
    match result {
        Ok(value) => StorageWriteOutcome::Committed(value),
        Err(MemoryWriteFailure::NotCommitted(error)) => StorageWriteOutcome::RolledBack(error),
        Err(MemoryWriteFailure::Unknown(error)) => StorageWriteOutcome::Uncertain(error),
    }
}

async fn rollback_memory_transaction(
    tx: sqlx::Transaction<'_, Sqlite>,
    error: claw_api::ClawError,
) -> MemoryWriteFailure {
    match tx.rollback().await {
        Ok(()) => MemoryWriteFailure::NotCommitted(error),
        Err(rollback) => MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(format!(
            "{error}; rollback failed: {rollback}"
        ))),
    }
}

async fn settle_memory_reservations(
    mut base: Option<Box<dyn claw_api::storage_budget::StorageReservation>>,
    mut extra: Option<Box<dyn claw_api::storage_budget::StorageReservation>>,
    result: MemoryWriteResult<()>,
) -> Result<()> {
    use claw_api::storage_budget::{StorageWriteOutcome, settle_storage_write_outcome};
    match result {
        Ok(()) => {
            let extra_result = if let Some(mut guard) = extra.take() {
                let settled = settle_storage_write_outcome(
                    Some(guard.as_mut()),
                    StorageWriteOutcome::Committed(()),
                )
                .await;
                drop(guard);
                settled
            } else {
                Ok(())
            };
            let base_result = if let Some(mut guard) = base.take() {
                let settled = settle_storage_write_outcome(
                    Some(guard.as_mut()),
                    StorageWriteOutcome::Committed(()),
                )
                .await;
                drop(guard);
                settled
            } else {
                Ok(())
            };
            match (extra_result, base_result) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
                (Err(extra), Err(base)) => Err(claw_api::ClawError::Execution(format!(
                    "{extra}; base reservation settlement failed: {base}"
                ))),
            }
        }
        Err(MemoryWriteFailure::NotCommitted(error)) => {
            let extra_result = if let Some(mut guard) = extra.take() {
                let settled = settle_storage_write_outcome::<()>(
                    Some(guard.as_mut()),
                    StorageWriteOutcome::RolledBack(error),
                )
                .await;
                drop(guard);
                settled
            } else {
                Err(error)
            };
            let error = match extra_result {
                Err(error) => error,
                Ok(()) => {
                    return Err(claw_api::ClawError::Execution(
                        "rollback settlement unexpectedly returned success".to_string(),
                    ));
                }
            };
            if let Some(mut guard) = base.take() {
                let settled = settle_storage_write_outcome(
                    Some(guard.as_mut()),
                    StorageWriteOutcome::RolledBack(error),
                )
                .await;
                drop(guard);
                settled
            } else {
                Err(error)
            }
        }
        Err(MemoryWriteFailure::Unknown(error)) => {
            settle_storage_write_outcome(None, StorageWriteOutcome::Uncertain(error)).await
        }
    }
}

/// Apply a live SQLite database size limit to one writer connection.
///
/// The limit covers database pages, not WAL or backup files. Every writer
/// connection for the same database must apply the same limit.
pub async fn enforce_database_page_limit(
    connection: &mut SqliteConnection,
    limit_bytes: u64,
) -> std::result::Result<(), sqlx::Error> {
    let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(&mut *connection)
        .await?;
    let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&mut *connection)
        .await?;
    let page_size = u64::try_from(page_size)
        .ok()
        .filter(|size| *size != 0)
        .ok_or_else(|| sqlx::Error::Configuration("invalid SQLite page size".into()))?;
    let max_pages = limit_bytes / page_size;
    let page_count = u64::try_from(page_count)
        .map_err(|_| sqlx::Error::Configuration("invalid SQLite page count".into()))?;
    if max_pages == 0 || page_count > max_pages {
        return Err(sqlx::Error::Configuration(
            "SQLite database exceeds its configured page limit".into(),
        ));
    }
    let applied: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "PRAGMA max_page_count = {max_pages}"
    )))
    .fetch_one(&mut *connection)
    .await?;
    if u64::try_from(applied).ok() != Some(max_pages) {
        return Err(sqlx::Error::Configuration(
            "SQLite could not apply its configured page limit".into(),
        ));
    }
    Ok(())
}

/// Keep the storage writer lease alive until SQLite closes the connection.
///
/// The private collation is never used by SQL. SQLite owns its closure until
/// the real connection closes, even if an async query future is cancelled.
/// shortcut: replace this holder when SQLx provides a connection lifetime hook.
#[doc(hidden)]
pub fn with_sqlite_lifetime_guard<T: Send + Sync + 'static + ?Sized>(
    options: SqliteConnectOptions,
    name: &'static str,
    guard: Arc<T>,
) -> SqliteConnectOptions {
    options.collation(name, move |left, right| {
        let _lifetime = &guard;
        left.cmp(right)
    })
}

/// Query-only projection of a connection validated and owned by the runtime.
///
/// This type does not establish offline stability or OS read-only guarantees.
/// Its caller must open the existing database read-only, validate recovery and
/// layout under the existing lifecycle locks, and bind those locks to the real
/// connection lifetime before transferring ownership here.
#[doc(hidden)]
pub struct OfflineMemoryReader {
    connection: SqliteConnection,
}

impl OfflineMemoryReader {
    /// Transfer an already validated read-only connection without initializing it.
    #[must_use]
    pub fn from_connection(connection: SqliteConnection) -> Self {
        Self { connection }
    }

    /// Count persisted rows using the same query as the writable store.
    pub async fn count(&mut self) -> Result<usize> {
        memory_count_query(&mut self.connection).await
    }

    /// List persisted rows with the original ordering and metadata decoder.
    pub async fn list(&mut self, limit: usize) -> Result<Vec<MemoryEntry>> {
        filtered_memory_query(&mut self.connection, None, None, limit).await
    }

    /// Search persisted rows with the original literal FTS and score semantics.
    pub async fn search(&mut self, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
        search_literal_query(&mut self.connection, query, limit, false).await
    }

    /// Close the actual SQLite connection before releasing its lifetime guards.
    pub async fn close(self) -> Result<()> {
        use sqlx::Connection;
        self.connection
            .close()
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))
    }
}

async fn memory_count_query<'e, E>(executor: E) -> Result<usize>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM memories")
        .fetch_one(executor)
        .await
        .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
    usize::try_from(row.0).map_err(|_| claw_api::ClawError::Memory("invalid count".to_string()))
}

/// R18：依据标签判定是否豁免年龄衰减（策展/晋升/长期记忆，前向兼容 pinned/curated）。
fn is_exempt_from_decay(tags: &[String]) -> bool {
    tags.iter()
        .any(|tag| EXEMPT_DECAY_TAGS.contains(&tag.to_ascii_lowercase().as_str()))
}

/// R18 重要性乘子：importance ∈ [0,1] 映射到 [0.5,1.0]。
/// 低重要性保留半权、高重要性满权，不归零、不超 1。
fn importance_weight(importance: f32) -> f32 {
    let clamped = importance.clamp(0.0, 1.0);
    0.5 + 0.5 * clamped
}

/// R18 时间衰减因子：`2^(-age_days/τ)`，τ=30 天；年龄负值按 0 处理。
fn age_decay_factor(age_days: f64) -> f32 {
    let age = age_days.max(0.0);
    2f64.powf(-age / DECAY_HALF_LIFE_DAYS) as f32
}

/// R18 重排得分：`score0 × importance_factor ×（豁免 ? 1 : 2^(-age/τ)）`，结果保持 [0,1] 有限。
fn rerank_score(score0: f32, importance: f32, age_days: f64, exempt: bool) -> f32 {
    let base = score0 * importance_weight(importance);
    if exempt {
        base
    } else {
        base * age_decay_factor(age_days)
    }
}

async fn search_literal_query<'e, E>(
    executor: E,
    query: &str,
    limit: usize,
    reviewed_only: bool,
) -> Result<Vec<SearchResult>>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let query = query
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ");
    if query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, String, String, f64, f64)> = sqlx::query_as(
        r"
        SELECT m.id, m.content, m.metadata, bm25(memories_fts) as rank,
               julianday('now') - julianday(m.created_at) AS age_days
        FROM memories_fts
        JOIN memories m ON m.rowid = memories_fts.rowid
        WHERE memories_fts MATCH ?
          AND (? = 0 OR CASE WHEN json_valid(m.metadata) THEN
            json_type(m.metadata, '$.tags') = 'array'
            AND NOT EXISTS (
              SELECT 1 FROM json_each(m.metadata, '$.tags') AS tag
              WHERE tag.type != 'text'
                 OR lower(tag.value) IN ('review_required', 'rejected_candidate')
            )
          ELSE 0 END)
        ORDER BY rank
        LIMIT ?
        ",
    )
    .bind(&query)
    .bind(reviewed_only)
    .bind(i64::try_from(limit.min(MAX_SEARCH_RESULTS)).unwrap_or(i64::MAX))
    .fetch_all(executor)
    .await
    .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;

    let mut results = Vec::with_capacity(rows.len());
    for (id, content, metadata_json, rank, age_days) in rows {
        let metadata = match serde_json::from_str::<MemoryMetadata>(&metadata_json) {
            Ok(metadata) => metadata,
            Err(_) if reviewed_only => {
                return Err(claw_api::ClawError::Memory(format!(
                    "stored memory metadata is invalid: {id}"
                )));
            }
            Err(_) => continue,
        };
        // SQLite bm25 is negative; retain relevance before routing clamps the score.
        let relevance = -rank;
        #[allow(clippy::cast_possible_truncation)]
        let score0 = (relevance / (1.0 + relevance)) as f32;
        // R18：top-K 召回后按相关度 × 重要性 × 时间衰减重排；豁免标签不乘衰减因子。
        let exempt = is_exempt_from_decay(&metadata.tags);
        let score = rerank_score(score0, metadata.importance, age_days, exempt);
        results.push(SearchResult {
            entry: MemoryEntry {
                id,
                content,
                metadata,
                embedding: None,
            },
            score,
        });
    }
    // R18：召回 top-K 之后按重排得分降序；同分按 id 稳定次序。
    results.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.entry.id.cmp(&right.entry.id))
    });
    Ok(results)
}

async fn filtered_memory_query<'e, E>(
    executor: E,
    source: Option<&str>,
    min_importance: Option<f32>,
    limit: usize,
) -> Result<Vec<MemoryEntry>>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let mut query = String::from("SELECT id, content, metadata FROM memories WHERE 1=1");

    if source.is_some() {
        query.push_str(" AND source = ?");
    }
    if min_importance.is_some() {
        query.push_str(" AND importance >= ?");
    }

    query.push_str(" ORDER BY timestamp DESC LIMIT ?");

    let mut q = sqlx::query_as(AssertSqlSafe(query));

    if let Some(src) = source {
        q = q.bind(src);
    }
    if let Some(imp) = min_importance {
        q = q.bind(f64::from(imp));
    }
    q = q.bind(i64::try_from(limit).unwrap_or(i64::MAX));

    let rows: Vec<(String, String, String)> = q
        .fetch_all(executor)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

    SqliteMemory::rows_to_entries(rows)
}

/// `SQLite`-backed memory store with full-text search and batch operations.
///
/// Uses FTS5 for full-text search and supports batch inserts/deletes via
/// transaction-wrapped chunked operations for high throughput.
pub struct SqliteMemory {
    pool: RwLock<Option<SqlitePool>>,
    #[cfg(windows)]
    database_path: Option<PathBuf>,
    write_gate: Arc<Mutex<()>>,
    max_entries: usize,
    capacity_skips: AtomicU64,
    storage_limiter: Option<Arc<dyn claw_api::storage_budget::StorageLimiter>>,
    wal_vfs: Option<crate::sqlite_vfs::WalVfsDatabase>,
}

impl SqliteMemory {
    /// Create a new `SQLite` memory store with default pool size.
    ///
    /// # Errors
    ///
    /// Returns an error if the database connection or schema initialization fails.
    pub async fn new(database_url: &str) -> Result<Self> {
        Self::with_pool_size(database_url, 4).await
    }

    /// Create a new `SQLite` memory store with a specific pool size.
    /// Use a small pool (2-4) for embedded devices to reduce memory usage.
    ///
    /// # Errors
    ///
    /// Returns an error if the database connection or schema initialization fails.
    pub async fn with_pool_size(database_url: &str, max_connections: u32) -> Result<Self> {
        let max_connections = max_connections.clamp(1, 8);
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .connect_with(options)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::initialize(pool, None).await
    }

    /// Open a file-backed memory database without constructing a SQLite URL.
    /// This preserves spaces and URL-significant characters in platform paths.
    pub async fn open(database_path: &Path, max_connections: u32) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections.clamp(1, 8))
            .connect_with(options)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::initialize(pool, Some(database_path)).await
    }

    /// Open a file-backed store with a per-connection SQLite page limit.
    pub async fn open_with_storage_limits(
        database_path: &Path,
        max_connections: u32,
        limits: &claw_api::budget::StorageLimits,
    ) -> Result<Self> {
        Self::open_with_storage_limits_inner(database_path, max_connections, limits, None, None)
            .await
    }

    async fn open_with_storage_limits_inner(
        database_path: &Path,
        max_connections: u32,
        limits: &claw_api::budget::StorageLimits,
        limiter: Option<Arc<dyn claw_api::storage_budget::StorageLimiter>>,
        lifecycle_guard: Option<Arc<std::fs::File>>,
    ) -> Result<Self> {
        let pool = Self::connect_with_storage_limits(
            database_path,
            max_connections,
            limits,
            limiter,
            lifecycle_guard,
            None,
        )
        .await?;
        Self::initialize(pool, Some(database_path)).await
    }

    async fn connect_with_storage_limits(
        database_path: &Path,
        max_connections: u32,
        limits: &claw_api::budget::StorageLimits,
        limiter: Option<Arc<dyn claw_api::storage_budget::StorageLimiter>>,
        lifecycle_guard: Option<Arc<std::fs::File>>,
        wal_vfs: Option<&crate::sqlite_vfs::WalVfsDatabase>,
    ) -> Result<SqlitePool> {
        limits.validate().map_err(claw_api::ClawError::Config)?;
        let max_bytes = limits.memory_db_bytes;
        let mut options = SqliteConnectOptions::new()
            .filename(database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        if let Some(limiter) = limiter {
            options =
                with_sqlite_lifetime_guard(options, "__claw_storage_writer_lifetime", limiter);
        }
        if let Some(guard) = lifecycle_guard {
            options = with_sqlite_lifetime_guard(options, "__claw_database_lifetime", guard);
        }
        if let Some(wal_vfs) = wal_vfs {
            options = wal_vfs.options(options);
        }
        SqlitePoolOptions::new()
            .max_connections(max_connections.clamp(1, 2))
            .after_connect(move |connection, _| {
                Box::pin(enforce_database_page_limit(connection, max_bytes))
            })
            .connect_with(options)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))
    }

    /// Open and initialize the database under the host's storage reservation.
    pub async fn open_with_storage_limits_and_limiter(
        database_path: &Path,
        max_connections: u32,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        lifecycle_guard: Arc<std::fs::File>,
    ) -> Result<Self> {
        Self::open_reserved(
            database_path,
            max_connections,
            limits,
            limiter,
            lifecycle_guard,
            None,
        )
        .await
    }

    /// Open with the host's storage limiter and its registered WAL VFS.
    #[doc(hidden)]
    pub async fn open_with_managed_storage(
        database_path: &Path,
        max_connections: u32,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        lifecycle_guard: Arc<std::fs::File>,
        wal_vfs: crate::sqlite_vfs::WalVfsDatabase,
    ) -> Result<Self> {
        Self::open_reserved(
            database_path,
            max_connections,
            limits,
            limiter,
            lifecycle_guard,
            Some(wal_vfs),
        )
        .await
    }

    async fn open_reserved(
        database_path: &Path,
        max_connections: u32,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        lifecycle_guard: Arc<std::fs::File>,
        wal_vfs: Option<crate::sqlite_vfs::WalVfsDatabase>,
    ) -> Result<Self> {
        use claw_api::storage_budget::{StorageClass, StorageDemand, WalDatabase};
        limits.validate().map_err(claw_api::ClawError::Config)?;
        let database_path = database_path.to_path_buf();
        let limits = *limits;
        tokio::spawn(async move {
            let mut demands = vec![StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 1024 * 1024,
            }];
            if wal_vfs.is_none() {
                demands.push(StorageDemand {
                    class: StorageClass::MemoryWal,
                    bytes: 1024 * 1024,
                });
            }
            let mut startup = limiter.reserve(&demands).await?;
            if let Some(wal_vfs) = wal_vfs {
                let pool = Self::connect_with_storage_limits(
                    &database_path,
                    max_connections,
                    &limits,
                    Some(Arc::clone(&limiter)),
                    Some(lifecycle_guard),
                    Some(&wal_vfs),
                )
                .await
                .map_err(|error| {
                    claw_api::ClawError::Execution(format!(
                        "memory startup connection outcome is unknown: {error}"
                    ))
                })?;
                if let Err(error) = set_managed_journal_mode(
                    pool.clone(),
                    wal_vfs.clone(),
                    Arc::clone(&limiter),
                    WalDatabase::Memory,
                    limits.wal_transaction_growth_bytes,
                )
                .await
                {
                    pool.close().await;
                    return Err(error);
                }
                if let Err(error) =
                    claw_api::storage_budget::commit_storage_reservation(startup.as_mut()).await
                {
                    pool.close().await;
                    return Err(error);
                }
                let memory = Self::initialize_managed(
                    pool,
                    &database_path,
                    wal_vfs,
                    Arc::clone(&limiter),
                    limits.wal_transaction_growth_bytes,
                )
                .await?;
                Ok(memory.with_storage_limiter(limiter))
            } else {
                let result = Self::open_with_storage_limits_inner(
                    &database_path,
                    max_connections,
                    &limits,
                    Some(Arc::clone(&limiter)),
                    Some(lifecycle_guard),
                )
                .await;
                match result {
                    Ok(memory) => {
                        if let Err(error) =
                            claw_api::storage_budget::commit_storage_reservation(startup.as_mut())
                                .await
                        {
                            memory.close().await;
                            return Err(error);
                        }
                        Ok(memory.with_storage_limiter(limiter))
                    }
                    Err(error) => Err(claw_api::ClawError::Execution(format!(
                        "memory startup outcome is unknown: {error}"
                    ))),
                }
            }
        })
        .await
        .map_err(|error| {
            claw_api::ClawError::Execution(format!("memory startup worker failed: {error}"))
        })?
    }

    async fn initialize(pool: SqlitePool, database_path: Option<&Path>) -> Result<Self> {
        let initialization: Result<()> = async {
            for pragma in [
                "PRAGMA journal_mode=WAL",
                "PRAGMA synchronous=FULL",
                "PRAGMA busy_timeout=5000",
                "PRAGMA foreign_keys=ON",
            ] {
                sqlx::query(pragma)
                    .execute(&pool)
                    .await
                    .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
            }

            for statement in MEMORY_SCHEMA {
                sqlx::query(*statement)
                    .execute(&pool)
                    .await
                    .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
            }

            Self::run_migrations(&pool).await?;
            Ok(())
        }
        .await;

        if let Err(error) = initialization {
            // Dropping a SQLx pool only starts background close. Await it so a
            // failed open never leaves the database locked during recovery on
            // Windows.
            pool.close().await;
            return Err(error);
        }

        Ok(Self::from_initialized_pool(pool, database_path, None))
    }

    async fn initialize_managed(
        pool: SqlitePool,
        database_path: &Path,
        wal_vfs: crate::sqlite_vfs::WalVfsDatabase,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        transaction_growth_bytes: u64,
    ) -> Result<Self> {
        use claw_api::storage_budget::WalDatabase;
        let initialization: Result<()> = async {
            for pragma in [
                "PRAGMA synchronous=FULL",
                "PRAGMA busy_timeout=5000",
                "PRAGMA foreign_keys=ON",
            ] {
                sqlx::query(pragma)
                    .execute(&pool)
                    .await
                    .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
            }
            for statement in MEMORY_SCHEMA {
                execute_managed_schema_statement(
                    pool.clone(),
                    wal_vfs.clone(),
                    Arc::clone(&limiter),
                    WalDatabase::Memory,
                    transaction_growth_bytes,
                    statement,
                )
                .await?;
            }
            for migration in crate::schema::MEMORY_MIGRATIONS {
                match execute_managed_schema_statement(
                    pool.clone(),
                    wal_vfs.clone(),
                    Arc::clone(&limiter),
                    WalDatabase::Memory,
                    transaction_growth_bytes,
                    migration,
                )
                .await
                {
                    Ok(()) => {}
                    Err(claw_api::ClawError::Database(error))
                        if error.contains("duplicate column name") =>
                    {
                        debug!("列已存在，跳过迁移: {}", error);
                    }
                    Err(claw_api::ClawError::Database(error)) => {
                        warn!("迁移警告: {}", error);
                    }
                    Err(error) => return Err(error),
                }
            }
            match execute_managed_schema_statement(
                pool.clone(),
                wal_vfs.clone(),
                Arc::clone(&limiter),
                WalDatabase::Memory,
                transaction_growth_bytes,
                crate::schema::MEMORY_BACKFILL,
            )
            .await
            {
                Ok(()) => {}
                Err(claw_api::ClawError::Database(error)) => {
                    warn!("数据回填警告（非致命）: {}", error);
                }
                Err(error) => return Err(error),
            }
            for index in crate::schema::MEMORY_INDEXES {
                match execute_managed_schema_statement(
                    pool.clone(),
                    wal_vfs.clone(),
                    Arc::clone(&limiter),
                    WalDatabase::Memory,
                    transaction_growth_bytes,
                    index,
                )
                .await
                {
                    Ok(()) => {}
                    Err(claw_api::ClawError::Database(error)) => {
                        debug!("索引创建跳过（可能已存在）: {}", error);
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = initialization {
            pool.close().await;
            return Err(error);
        }
        Ok(Self::from_initialized_pool(
            pool,
            Some(database_path),
            Some(wal_vfs),
        ))
    }

    fn from_initialized_pool(
        pool: SqlitePool,
        database_path: Option<&Path>,
        wal_vfs: Option<crate::sqlite_vfs::WalVfsDatabase>,
    ) -> Self {
        #[cfg(not(windows))]
        let _ = database_path;
        Self {
            pool: RwLock::new(Some(pool)),
            #[cfg(windows)]
            database_path: database_path.map(Path::to_path_buf),
            write_gate: Arc::new(Mutex::new(())),
            max_entries: usize::MAX,
            capacity_skips: AtomicU64::new(0),
            storage_limiter: None,
            wal_vfs,
        }
    }

    /// Limit new entries without removing or preventing updates to existing entries.
    ///
    /// A limit of zero rejects all new entries. Existing constructors retain
    /// their previous behavior until this limit is explicitly configured.
    #[must_use]
    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Bind the host's shared storage accounting before admitting writes.
    #[must_use]
    pub fn with_storage_limiter(
        mut self,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    ) -> Self {
        self.storage_limiter = Some(limiter);
        self
    }

    async fn with_write_reservation<T>(
        &self,
        payload_bytes: usize,
        operation: impl std::future::Future<Output = MemoryWriteResult<T>>,
    ) -> Result<T> {
        let demands = memory_write_demands(payload_bytes);
        claw_api::storage_budget::with_storage_reservation_outcome(
            self.storage_limiter.as_deref(),
            &demands,
            async { memory_write_outcome(operation.await) },
        )
        .await
    }

    async fn active_pool(&self) -> Result<SqlitePool> {
        self.pool
            .read()
            .await
            .clone()
            .ok_or_else(|| claw_api::ClawError::Memory("SQLite memory is closed".to_string()))
    }

    /// Share the host-owned pool with the runtime session ledger.
    /// Closing any clone closes the pool for both owners.
    #[doc(hidden)]
    pub async fn runtime_shared_pool(&self) -> Result<SqlitePool> {
        self.active_pool().await
    }

    /// Return the managed WAL registration associated with the shared pool.
    ///
    /// Unmanaged constructors have no registration and return `None`.
    #[doc(hidden)]
    #[must_use]
    pub fn runtime_wal_vfs(&self) -> Option<crate::sqlite_vfs::WalVfsDatabase> {
        self.wal_vfs.clone()
    }

    /// Read current entry and page capacity without changing stored memory.
    pub async fn capacity_status(&self) -> Result<MemoryCapacityStatus> {
        let pool = self.active_pool().await?;
        let mut connection = pool
            .acquire()
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let free_pages: i64 = sqlx::query_scalar("PRAGMA freelist_count")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let max_pages: i64 = sqlx::query_scalar("PRAGMA max_page_count")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let entries = usize::try_from(entries)
            .map_err(|_| claw_api::ClawError::Memory("invalid memory count".to_string()))?;
        let page_count = u64::try_from(page_count)
            .map_err(|_| claw_api::ClawError::Memory("invalid SQLite page count".to_string()))?;
        let page_size = u64::try_from(page_size)
            .map_err(|_| claw_api::ClawError::Memory("invalid SQLite page size".to_string()))?;
        let free_pages = u64::try_from(free_pages).map_err(|_| {
            claw_api::ClawError::Memory("invalid SQLite free page count".to_string())
        })?;
        let max_pages = u64::try_from(max_pages)
            .map_err(|_| claw_api::ClawError::Memory("invalid SQLite page limit".to_string()))?;
        Ok(MemoryCapacityStatus {
            entries,
            max_entries: self.max_entries,
            can_add: entries < self.max_entries && (page_count < max_pages || free_pages > 0),
            page_count,
            page_size,
            free_pages,
            max_pages,
        })
    }

    /// Run SQLite's bounded integrity check.
    pub async fn quick_check(&self) -> Result<()> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String,)> = sqlx::query_as("PRAGMA quick_check")
            .fetch_all(&pool)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        if rows.len() == 1 && rows[0].0.eq_ignore_ascii_case("ok") {
            Ok(())
        } else {
            Err(claw_api::ClawError::Memory(format!(
                "SQLite quick_check failed: {}",
                rows.into_iter()
                    .map(|row| row.0)
                    .collect::<Vec<_>>()
                    .join("; ")
            )))
        }
    }

    /// Create a transactionally consistent standalone SQLite image.
    pub async fn consistent_copy(&self, destination: &Path) -> Result<()> {
        let _write_gate = self.write_gate.lock().await;
        if destination.exists() {
            return Err(claw_api::ClawError::Io(format!(
                "backup destination already exists: {}",
                destination.display()
            )));
        }
        let destination = destination.to_str().ok_or_else(|| {
            claw_api::ClawError::Io("backup destination is not valid UTF-8".to_string())
        })?;
        let pool = self.active_pool().await?;
        if let Err(error) = sqlx::query("VACUUM INTO ?")
            .bind(destination)
            .execute(&pool)
            .await
        {
            let _ = std::fs::remove_file(destination);
            return Err(claw_api::ClawError::Memory(format!(
                "create consistent SQLite backup: {error}"
            )));
        }
        Ok(())
    }

    async fn search_literal(
        &self,
        query: &str,
        limit: usize,
        reviewed_only: bool,
    ) -> Result<Vec<SearchResult>> {
        let pool = self.active_pool().await?;
        search_literal_query(&pool, query, limit, reviewed_only).await
    }

    /// Close all pooled connections so the database can be replaced on Windows.
    pub async fn close(&self) {
        let _write_gate = self.write_gate.lock().await;
        if let Some(pool) = self.pool.write().await.take() {
            pool.close().await;
            pool.set_connect_options(SqliteConnectOptions::new());
        }
        #[cfg(windows)]
        if let Some(path) = &self.database_path {
            wait_for_windows_file_release(path).await;
        }
    }

    /// 运行数据库迁移
    /// 为现有表添加新的结构化列（如果不存在）
    async fn run_migrations(pool: &SqlitePool) -> Result<()> {
        for migration in crate::schema::MEMORY_MIGRATIONS {
            if let Err(e) = sqlx::query(*migration).execute(pool).await {
                if e.to_string().contains("duplicate column name") {
                    debug!("列已存在，跳过迁移: {}", e);
                } else {
                    warn!("迁移警告: {}", e);
                }
            }
        }

        if let Err(e) = sqlx::query(crate::schema::MEMORY_BACKFILL)
            .execute(pool)
            .await
        {
            warn!("数据回填警告（非致命）: {}", e);
        }

        for index in crate::schema::MEMORY_INDEXES {
            if let Err(e) = sqlx::query(*index).execute(pool).await {
                debug!("索引创建跳过（可能已存在）: {}", e);
            }
        }

        Ok(())
    }

    fn prepare_insert_tuple(
        content: String,
        metadata: MemoryMetadata,
    ) -> Result<MemoryInsertTuple> {
        let id = uuid::Uuid::new_v4().to_string();
        let metadata_json = serde_json::to_string(&metadata)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
        if content.len() > 256 * 1024 || metadata_json.len() > 256 * 1024 {
            return Err(claw_api::ClawError::ResourceLimit(
                "memory field exceeds 256 KiB".to_string(),
            ));
        }

        let source = metadata.source.clone();
        let timestamp = metadata.timestamp.to_rfc3339();
        let importance = f64::from(metadata.importance);

        Ok((id, content, metadata_json, source, timestamp, importance))
    }

    async fn insert_chunk(
        tx: &mut sqlx::Transaction<'_, Sqlite>,
        chunk: Vec<MemoryInsertTuple>,
    ) -> Result<()> {
        let mut query_builder = sqlx::QueryBuilder::new(
            "INSERT INTO memories (id, content, metadata, source, timestamp, importance) ",
        );

        query_builder.push_values(
            chunk,
            |mut b, (id, content, metadata_json, source, timestamp, importance)| {
                b.push_bind(id)
                    .push_bind(content)
                    .push_bind(metadata_json)
                    .push_bind(source)
                    .push_bind(timestamp)
                    .push_bind(importance);
            },
        );

        query_builder
            .build()
            .execute(&mut **tx)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    async fn delete_chunk(tx: &mut sqlx::Transaction<'_, Sqlite>, chunk: &[String]) -> Result<()> {
        let placeholders: Vec<&str> = chunk.iter().map(|_| "?").collect();
        let sql = format!(
            "DELETE FROM memories WHERE id IN ({})",
            placeholders.join(",")
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for id in chunk {
            query = query.bind(id);
        }
        query
            .execute(&mut **tx)
            .await
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Ok(())
    }

    async fn clear_payload(tx: &mut sqlx::Transaction<'_, Sqlite>) -> Result<usize> {
        let bytes: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(\
             COALESCE(length(CAST(id AS BLOB)), 0) + \
             COALESCE(length(CAST(content AS BLOB)), 0) + \
             COALESCE(length(CAST(metadata AS BLOB)), 0) + \
             COALESCE(length(embedding), 0) + \
             COALESCE(length(CAST(created_at AS BLOB)), 0) + \
             COALESCE(length(CAST(source AS BLOB)), 0) + \
             COALESCE(length(CAST(timestamp AS BLOB)), 0) + \
             COALESCE(length(CAST(importance AS BLOB)), 0) + 8), 0) FROM memories",
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        usize::try_from(bytes).map_err(|_| {
            claw_api::ClawError::ResourceLimit(
                "memory clear size cannot be represented".to_string(),
            )
        })
    }

    /// # Errors
    ///
    /// Returns an error if the batch exceeds the configured limit or the
    /// database transaction or insert operations fail.
    pub async fn batch_insert(&self, items: Vec<(String, MemoryMetadata)>) -> Result<Vec<String>> {
        if items.is_empty() {
            return Ok(vec![]);
        }
        let payload = items
            .iter()
            .try_fold(0_usize, |size, (content, metadata)| {
                let metadata = memory_metadata_size(metadata)?;
                Ok::<_, claw_api::ClawError>(
                    size.saturating_add(content.len()).saturating_add(metadata),
                )
            })?;
        if self.wal_vfs.is_some() {
            return self.managed_batch_insert(items, payload).await;
        }
        self.with_write_reservation(payload, self.batch_insert_inner(items))
            .await
    }

    async fn managed_batch_insert(
        &self,
        items: Vec<(String, MemoryMetadata)>,
        payload: usize,
    ) -> Result<Vec<String>> {
        use claw_api::storage_budget::{StorageWriteOutcome, WalDatabase};
        use sqlx::Connection;

        let limiter = self.storage_limiter.as_ref().cloned().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no storage limiter".to_string())
        })?;
        let vfs = self.wal_vfs.clone().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no WAL VFS".to_string())
        })?;
        let gate = Arc::clone(&self.write_gate).lock_owned().await;
        let pool = self.active_pool().await?;
        let max_entries = self.max_entries;
        tokio::spawn(async move {
            let _gate = gate;
            let guard = limiter
                .reserve_wal_write(WalWriteScope::Independent, &memory_write_demands(payload))
                .await?;
            let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None).await?;
            let mut owner = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let outcome = async {
                let (connection, _) = match owner.parts() {
                    Ok(parts) => parts,
                    Err(error) => return StorageWriteOutcome::Uncertain(error),
                };
                let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
                    Ok(tx) => tx,
                    Err(error) => {
                        return StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("memory batch transaction outcome is unknown: {error}"),
                        ));
                    }
                };
                let inserted = Self::insert_items(&mut tx, items, max_entries).await;
                match inserted {
                    Ok(ids) => match tx.commit().await {
                        Ok(()) => StorageWriteOutcome::Committed(ids),
                        Err(error) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory batch commit outcome is unknown: {error}"
                            )))
                        }
                    },
                    Err(error) => match tx.rollback().await {
                        Ok(()) => StorageWriteOutcome::RolledBack(error),
                        Err(rollback) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory batch rollback outcome is unknown: {error}; {rollback}"
                            )))
                        }
                    },
                }
            }
            .await;
            match outcome {
                StorageWriteOutcome::Committed(ids) => {
                    owner.finish(ManagedWalOutcome::Committed).await?;
                    Ok(ids)
                }
                StorageWriteOutcome::RolledBack(error) => {
                    owner.finish(ManagedWalOutcome::RolledBack).await?;
                    Err(error)
                }
                StorageWriteOutcome::Uncertain(error) => Err(owner.discard(error).await),
            }
        })
        .await
        .map_err(|error| {
            claw_api::ClawError::Execution(format!("memory batch worker failed: {error}"))
        })?
    }

    async fn managed_update(
        &self,
        id: &str,
        content: String,
        metadata: MemoryMetadata,
    ) -> Result<()> {
        use claw_api::storage_budget::{StorageWriteOutcome, WalDatabase};
        use sqlx::Connection;

        if id.len() > 256 * 1024
            || content.len() > 256 * 1024
            || metadata.source.len() > 256 * 1024
            || metadata.tags.len() > 128 * 1024
            || metadata
                .tags
                .iter()
                .try_fold(metadata.source.len(), |size, tag| {
                    size.checked_add(tag.len())
                })
                .is_none_or(|size| size > 256 * 1024)
        {
            return Err(claw_api::ClawError::ResourceLimit(
                "memory field exceeds 256 KiB".to_string(),
            ));
        }
        let limiter = self.storage_limiter.as_ref().cloned().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no storage limiter".to_string())
        })?;
        let vfs = self.wal_vfs.clone().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no WAL VFS".to_string())
        })?;
        let gate = Arc::clone(&self.write_gate).lock_owned().await;
        let pool = self.active_pool().await?;
        let metadata_json = serde_json::to_string(&metadata)
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        if metadata_json.len() > 256 * 1024 {
            return Err(claw_api::ClawError::ResourceLimit(
                "memory field exceeds 256 KiB".to_string(),
            ));
        }
        let payload = id
            .len()
            .saturating_add(content.len())
            .saturating_add(metadata_json.len());
        let id = id.to_string();
        let source = metadata.source;
        let timestamp = metadata.timestamp.to_rfc3339();
        let importance = f64::from(metadata.importance);
        tokio::spawn(async move {
            let _gate = gate;
            let guard = limiter.reserve_wal_write(WalWriteScope::Independent, &memory_write_demands(payload)).await?;
            let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None).await?;
            let mut owner = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let outcome = async {
                let (connection, _) = match owner.parts() {
                    Ok(parts) => parts,
                    Err(error) => return StorageWriteOutcome::Uncertain(error),
                };
                let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
                    Ok(tx) => tx,
                    Err(error) => {
                        return StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("memory update transaction outcome is unknown: {error}"),
                        ));
                    }
                };
                let update = sqlx::query("UPDATE memories SET content = ?, metadata = ?, source = ?, timestamp = ?, importance = ? WHERE id = ?")
                    .bind(&content)
                    .bind(&metadata_json)
                    .bind(&source)
                    .bind(&timestamp)
                    .bind(importance)
                    .bind(&id)
                    .execute(&mut *tx)
                    .await;
                match update {
                    Ok(_) => match tx.commit().await {
                        Ok(()) => StorageWriteOutcome::Committed(()),
                        Err(error) => StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("memory update commit outcome is unknown: {error}"),
                        )),
                    },
                    Err(error) => match tx.rollback().await {
                        Ok(()) => StorageWriteOutcome::RolledBack(claw_api::ClawError::Memory(
                            error.to_string(),
                        )),
                        Err(rollback) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory update rollback outcome is unknown: {error}; {rollback}"
                            )))
                        }
                    },
                }
            }
            .await;
            match outcome {
                StorageWriteOutcome::Committed(()) => owner.finish(ManagedWalOutcome::Committed).await,
                StorageWriteOutcome::RolledBack(error) => {
                    owner.finish(ManagedWalOutcome::RolledBack).await?;
                    Err(error)
                }
                StorageWriteOutcome::Uncertain(error) => Err(owner.discard(error).await),
            }
        })
        .await
        .map_err(|error| {
            claw_api::ClawError::Execution(format!("memory update worker failed: {error}"))
        })?
    }

    async fn managed_clear(&self) -> Result<()> {
        use claw_api::storage_budget::{StorageWriteOutcome, WalDatabase};
        use sqlx::Connection;

        let limiter = self.storage_limiter.as_ref().cloned().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no storage limiter".to_string())
        })?;
        let vfs = self.wal_vfs.clone().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no WAL VFS".to_string())
        })?;
        let gate = Arc::clone(&self.write_gate).lock_owned().await;
        let pool = self.active_pool().await?;
        tokio::spawn(async move {
            let _gate = gate;
            let base_demands = memory_write_demands(0);
            let guard = limiter
                .reserve_wal_write(WalWriteScope::Independent, &base_demands)
                .await?;
            let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None).await?;
            let mut owner = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let outcome = async {
                let (connection, reservation) = match owner.parts() {
                    Ok(parts) => parts,
                    Err(error) => return StorageWriteOutcome::Uncertain(error),
                };
                let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
                    Ok(tx) => tx,
                    Err(error) => {
                        return StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("memory clear transaction outcome is unknown: {error}"),
                        ));
                    }
                };
                let deleted: Result<()> = async {
                    let payload = Self::clear_payload(&mut tx).await?;
                    if payload != 0 {
                        let mut extra_demands = memory_write_demands(payload);
                        for (extra, initial) in extra_demands.iter_mut().zip(base_demands) {
                            extra.bytes = extra.bytes.saturating_sub(initial.bytes);
                        }
                        let extra = limiter
                            .reserve_wal_write(WalWriteScope::Independent, &extra_demands)
                            .await?;
                        reservation.add(extra).await.map_err(|error| {
                            claw_api::ClawError::Execution(format!(
                                "memory clear extra allocation remains unsettled: {error}"
                            ))
                        })?;
                    }
                    sqlx::query("DELETE FROM memories")
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
                    Ok(())
                }
                .await;
                match deleted {
                    Ok(()) => match tx.commit().await {
                        Ok(()) => StorageWriteOutcome::Committed(()),
                        Err(error) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory clear commit outcome is unknown: {error}"
                            )))
                        }
                    },
                    Err(error) => match tx.rollback().await {
                        Ok(()) => StorageWriteOutcome::RolledBack(error),
                        Err(rollback) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory clear rollback outcome is unknown: {error}; {rollback}"
                            )))
                        }
                    },
                }
            }
            .await;
            match outcome {
                StorageWriteOutcome::Committed(()) => {
                    owner.finish(ManagedWalOutcome::Committed).await
                }
                StorageWriteOutcome::RolledBack(error) => {
                    owner.finish(ManagedWalOutcome::RolledBack).await?;
                    Err(error)
                }
                StorageWriteOutcome::Uncertain(error) => Err(owner.discard(error).await),
            }
        })
        .await
        .map_err(|error| {
            claw_api::ClawError::Execution(format!("memory clear worker failed: {error}"))
        })?
    }

    async fn managed_delete_ids(&self, ids: &[String]) -> Result<()> {
        let payload = memory_delete_payload(ids.iter().map(String::as_str))?;
        let limiter = self.storage_limiter.as_ref().cloned().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no storage limiter".to_string())
        })?;
        let vfs = self.wal_vfs.clone().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no WAL VFS".to_string())
        })?;
        let gate = Arc::clone(&self.write_gate).lock_owned().await;
        let pool = self.active_pool().await?;
        let ids = ids.to_vec();
        Self::managed_delete_owned(pool, limiter, vfs, gate, ids, payload).await
    }

    async fn managed_delete_one(&self, id: &str) -> Result<()> {
        let payload = memory_delete_payload(std::iter::once(id))?;
        let limiter = self.storage_limiter.as_ref().cloned().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no storage limiter".to_string())
        })?;
        let vfs = self.wal_vfs.clone().ok_or_else(|| {
            claw_api::ClawError::Execution("managed memory has no WAL VFS".to_string())
        })?;
        let gate = Arc::clone(&self.write_gate).lock_owned().await;
        let pool = self.active_pool().await?;
        let ids = vec![id.to_string()];
        Self::managed_delete_owned(pool, limiter, vfs, gate, ids, payload).await
    }

    async fn managed_delete_owned(
        pool: SqlitePool,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        vfs: crate::sqlite_vfs::WalVfsDatabase,
        gate: tokio::sync::OwnedMutexGuard<()>,
        ids: Vec<String>,
        payload: usize,
    ) -> Result<()> {
        use claw_api::storage_budget::{StorageWriteOutcome, WalDatabase};
        use sqlx::Connection;

        tokio::spawn(async move {
            let _gate = gate;
            let guard = limiter
                .reserve_wal_write(WalWriteScope::Independent, &memory_write_demands(payload))
                .await?;
            let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None).await?;
            let mut owner = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let outcome = async {
                let (connection, _) = match owner.parts() {
                    Ok(parts) => parts,
                    Err(error) => return StorageWriteOutcome::Uncertain(error),
                };
                let mut tx = match connection.begin().await {
                    Ok(tx) => tx,
                    Err(error) => {
                        return StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("memory delete transaction outcome is unknown: {error}"),
                        ));
                    }
                };
                let deleted: Result<()> = async {
                    for chunk in ids.chunks(300) {
                        Self::delete_chunk(&mut tx, chunk).await?;
                    }
                    Ok(())
                }
                .await;
                match deleted {
                    Ok(()) => match tx.commit().await {
                        Ok(()) => StorageWriteOutcome::Committed(()),
                        Err(error) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory delete commit outcome is unknown: {error}"
                            )))
                        }
                    },
                    Err(error) => match tx.rollback().await {
                        Ok(()) => StorageWriteOutcome::RolledBack(error),
                        Err(rollback) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "memory delete rollback outcome is unknown: {error}; {rollback}"
                            )))
                        }
                    },
                }
            }
            .await;
            match outcome {
                StorageWriteOutcome::Committed(()) => {
                    owner.finish(ManagedWalOutcome::Committed).await
                }
                StorageWriteOutcome::RolledBack(error) => {
                    owner.finish(ManagedWalOutcome::RolledBack).await?;
                    Err(error)
                }
                StorageWriteOutcome::Uncertain(error) => Err(owner.discard(error).await),
            }
        })
        .await
        .map_err(|error| {
            claw_api::ClawError::Execution(format!("memory delete worker failed: {error}"))
        })?
    }

    async fn batch_insert_inner(
        &self,
        items: Vec<(String, MemoryMetadata)>,
    ) -> MemoryWriteResult<Vec<String>> {
        if items.is_empty() {
            return Ok(vec![]);
        }

        let _write_gate = self.write_gate.lock().await;
        let pool = self
            .active_pool()
            .await
            .map_err(MemoryWriteFailure::NotCommitted)?;
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(e.to_string())))?;

        let result = Self::insert_items(&mut tx, items, self.max_entries).await;

        match result {
            Ok(ids) => tx.commit().await.map(|()| ids).map_err(|e| {
                MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(e.to_string()))
            }),
            Err(error) => Err(rollback_memory_transaction(tx, error).await),
        }
    }

    async fn insert_items(
        tx: &mut sqlx::Transaction<'_, Sqlite>,
        items: Vec<(String, MemoryMetadata)>,
        max_entries: usize,
    ) -> Result<Vec<String>> {
        const CHUNK_SIZE: usize = 300;
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM memories")
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
        let count = usize::try_from(count)
            .map_err(|_| claw_api::ClawError::Memory("invalid count".to_string()))?;
        if items.len() > max_entries.saturating_sub(count) {
            return Err(claw_api::ClawError::Memory(format!(
                "memory capacity {max_entries} exceeded ({count} existing, {} requested)",
                items.len()
            )));
        }
        let mut ids = Vec::with_capacity(items.len());
        let mut chunk = Vec::with_capacity(CHUNK_SIZE);
        for (content, metadata) in items {
            let entry = Self::prepare_insert_tuple(content, metadata)?;
            ids.push(entry.0.clone());
            chunk.push(entry);
            if chunk.len() == CHUNK_SIZE {
                let full = std::mem::replace(&mut chunk, Vec::with_capacity(CHUNK_SIZE));
                Self::insert_chunk(tx, full).await?;
            }
        }
        if !chunk.is_empty() {
            Self::insert_chunk(tx, chunk).await?;
        }
        Ok(ids)
    }

    /// # Errors
    ///
    /// Returns an error if the database transaction or delete operations fail.
    pub async fn batch_delete(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        if self.wal_vfs.is_some() {
            return self.managed_delete_ids(ids).await;
        }
        let payload = ids
            .iter()
            .fold(0_usize, |size, id| size.saturating_add(id.len()));
        self.with_write_reservation(payload, self.batch_delete_inner(ids))
            .await
    }

    async fn batch_delete_inner(&self, ids: &[String]) -> MemoryWriteResult<()> {
        const CHUNK_SIZE: usize = 300;

        if ids.is_empty() {
            return Ok(());
        }

        let _write_gate = self.write_gate.lock().await;
        let pool = self
            .active_pool()
            .await
            .map_err(MemoryWriteFailure::NotCommitted)?;
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(e.to_string())))?;

        let result: Result<()> = async {
            for chunk in ids.chunks(CHUNK_SIZE) {
                Self::delete_chunk(&mut tx, chunk).await?;
            }
            Ok(())
        }
        .await;

        match result {
            Ok(()) => tx.commit().await.map_err(|e| {
                MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(e.to_string()))
            }),
            Err(error) => Err(rollback_memory_transaction(tx, error).await),
        }
    }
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
                    "SQLite worker did not release the database before the close deadline"
                );
            }
        }
    }
}

#[async_trait]
impl Memory for SqliteMemory {
    async fn capacity_status(&self) -> Result<Option<MemoryCapacityStatus>> {
        Ok(Some(SqliteMemory::capacity_status(self).await?))
    }

    fn record_capacity_skip(&self) -> Option<u64> {
        let previous = self
            .capacity_skips
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_add(1))
            })
            .unwrap_or(u64::MAX);
        Some(previous.saturating_add(1))
    }

    async fn store(&self, content: String, metadata: MemoryMetadata) -> Result<String> {
        self.batch_insert(vec![(content, metadata)])
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| claw_api::ClawError::Memory("memory insert returned no ID".to_string()))
    }

    async fn store_for_request(
        &self,
        trace_id: &str,
        content: String,
        metadata: MemoryMetadata,
        work: Option<claw_api::WorkReservation>,
    ) -> Result<String> {
        use claw_api::storage_budget::WalDatabase;
        use sqlx::Connection;

        if trace_id.is_empty() || trace_id.len() > 256 {
            return Err(claw_api::ClawError::ResourceLimit(
                "invalid request trace for SQLite memory".to_string(),
            ));
        }
        if content.len() > 256 * 1024
            || metadata.source.len() > 256 * 1024
            || metadata.tags.len() > 128 * 1024
            || metadata
                .tags
                .iter()
                .try_fold(metadata.source.len(), |size, tag| {
                    size.checked_add(tag.len())
                })
                .is_none_or(|size| size > 256 * 1024)
        {
            return Err(claw_api::ClawError::ResourceLimit(
                "memory field exceeds 256 KiB".to_string(),
            ));
        }
        let limiter = self.storage_limiter.as_ref().cloned().ok_or_else(|| {
            claw_api::ClawError::Execution(
                "request-bound SQLite memory accounting is unavailable".to_string(),
            )
        })?;
        let vfs = self.wal_vfs.clone().ok_or_else(|| {
            claw_api::ClawError::Execution(
                "request-bound SQLite memory accounting is unavailable".to_string(),
            )
        })?;
        let work = work.ok_or_else(|| {
            claw_api::ClawError::Execution(
                "request-bound SQLite memory requires a work reservation".to_string(),
            )
        })?;
        let gate = Arc::clone(&self.write_gate).lock_owned().await;
        let pool = self.active_pool().await?;
        let entry = Self::prepare_insert_tuple(content, metadata)?;
        let payload = entry.1.len().saturating_add(entry.2.len());
        let trace_id = trace_id.to_string();
        let max_entries = self.max_entries;
        let mut waiter = RequestMemoryWait {
            work: work.clone(),
            finished: false,
        };

        let task =
            tokio::spawn(async move {
                let _gate = gate;
                let _work = work;
                let guard = limiter
                    .reserve_wal_write(
                        WalWriteScope::Request {
                            trace_id: trace_id.clone(),
                        },
                        &memory_write_demands(payload),
                    )
                    .await?;
                let reservation =
                    ManagedWalReservation::new(guard, WalDatabase::Memory, Some(&trace_id)).await?;
                let mut owner = ManagedWalConnection::bind(pool, vfs, reservation).await?;
                use claw_api::storage_budget::StorageWriteOutcome;
                let outcome = async {
                let (connection, _) = match owner.parts() {
                    Ok(parts) => parts,
                    Err(error) => return StorageWriteOutcome::Uncertain(error),
                };
                let mut tx = match connection.begin_with("BEGIN IMMEDIATE").await {
                    Ok(tx) => tx,
                    Err(error) => {
                        return StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("request memory transaction outcome is unknown: {error}"),
                        ));
                    }
                };
                let inserted: Result<String> = async {
                    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM memories")
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(|error| claw_api::ClawError::Memory(error.to_string()))?;
                    let count = usize::try_from(count)
                        .map_err(|_| claw_api::ClawError::Memory("invalid count".to_string()))?;
                    if count >= max_entries {
                        return Err(claw_api::ClawError::Memory(format!(
                            "memory capacity {max_entries} exceeded ({count} existing, 1 requested)"
                        )));
                    }
                    let id = entry.0.clone();
                    Self::insert_chunk(&mut tx, vec![entry]).await?;
                    Ok(id)
                }
                .await;
                match inserted {
                    Ok(id) => match tx.commit().await {
                        Ok(()) => StorageWriteOutcome::Committed(id),
                        Err(error) => StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(
                            format!("request memory commit outcome is unknown: {error}"),
                        )),
                    },
                    Err(error) => match tx.rollback().await {
                        Ok(()) => StorageWriteOutcome::RolledBack(error),
                        Err(rollback) => {
                            StorageWriteOutcome::Uncertain(claw_api::ClawError::Execution(format!(
                                "request memory rollback outcome is unknown: {error}; {rollback}"
                            )))
                        }
                    },
                }
            }
            .await;
                match outcome {
                    StorageWriteOutcome::Committed(id) => {
                        owner.finish(ManagedWalOutcome::Committed).await?;
                        Ok(id)
                    }
                    StorageWriteOutcome::RolledBack(error) => {
                        owner.finish(ManagedWalOutcome::RolledBack).await?;
                        Err(error)
                    }
                    StorageWriteOutcome::Uncertain(error) => Err(owner.discard(error).await),
                }
            });
        let result = task.await;
        waiter.finished = true;
        result.map_err(|error| {
            claw_api::ClawError::Execution(format!("request memory worker failed: {error}"))
        })?
    }

    async fn search(&self, query: String, limit: usize) -> Result<Vec<SearchResult>> {
        self.search_literal(&query, limit, false).await
    }

    async fn recall(&self, query: String, limit: usize) -> Result<Vec<SearchResult>> {
        self.search_literal(&query, limit, true).await
    }

    async fn get(&self, id: &str) -> Result<Option<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let row: Option<(String, String, String)> =
            sqlx::query_as("SELECT id, content, metadata FROM memories WHERE id = ?")
                .bind(id)
                .fetch_optional(&pool)
                .await
                .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        match row {
            Some((id, content, metadata_json)) => {
                let metadata: MemoryMetadata = serde_json::from_str(&metadata_json)
                    .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
                Ok(Some(MemoryEntry {
                    id,
                    content,
                    metadata,
                    embedding: None,
                }))
            }
            None => Ok(None),
        }
    }

    async fn delete(&self, id: &str) -> Result<()> {
        if self.wal_vfs.is_some() {
            return self.managed_delete_one(id).await;
        }
        self.with_write_reservation(id.len(), async {
            let _write_gate = self.write_gate.lock().await;
            let pool = self
                .active_pool()
                .await
                .map_err(MemoryWriteFailure::NotCommitted)?;
            sqlx::query("DELETE FROM memories WHERE id = ?")
                .bind(id)
                .execute(&pool)
                .await
                .map_err(|e| {
                    MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(e.to_string()))
                })?;
            Ok(())
        })
        .await
    }

    async fn update(&self, id: &str, content: String, metadata: MemoryMetadata) -> Result<()> {
        if self.wal_vfs.is_some() {
            return self.managed_update(id, content, metadata).await;
        }
        let metadata_json = serde_json::to_string(&metadata)
            .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;
        if id.len() > 256 * 1024 || content.len() > 256 * 1024 || metadata_json.len() > 256 * 1024 {
            return Err(claw_api::ClawError::ResourceLimit(
                "memory field exceeds 256 KiB".to_string(),
            ));
        }

        let payload = id
            .len()
            .saturating_add(content.len())
            .saturating_add(metadata_json.len());
        self.with_write_reservation(payload, async {
            let _write_gate = self.write_gate.lock().await;
            let source = metadata.source.clone();
            let timestamp = metadata.timestamp.to_rfc3339();
            let importance = f64::from(metadata.importance);
            let pool = self.active_pool().await.map_err(MemoryWriteFailure::NotCommitted)?;
            sqlx::query("UPDATE memories SET content = ?, metadata = ?, source = ?, timestamp = ?, importance = ? WHERE id = ?")
                .bind(&content).bind(&metadata_json).bind(&source).bind(&timestamp).bind(importance).bind(id)
                .execute(&pool).await.map_err(|e| MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(e.to_string())))?;
            Ok(())
        }).await
    }

    async fn count(&self) -> Result<usize> {
        let pool = self.active_pool().await?;
        memory_count_query(&pool).await
    }

    async fn clear(&self) -> Result<()> {
        if self.wal_vfs.is_some() {
            return self.managed_clear().await;
        }
        let limiter = self.storage_limiter.as_deref();
        let base_demands = memory_write_demands(0);
        let base = match limiter {
            Some(limiter) => Some(limiter.reserve(&base_demands).await?),
            None => None,
        };
        let _write_gate = self.write_gate.lock().await;
        let pool = match self.active_pool().await {
            Ok(pool) => pool,
            Err(error) => {
                return settle_memory_reservations(
                    base,
                    None,
                    Err(MemoryWriteFailure::NotCommitted(error)),
                )
                .await;
            }
        };
        let mut tx = match pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => {
                return settle_memory_reservations(
                    base,
                    None,
                    Err(MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(
                        error.to_string(),
                    ))),
                )
                .await;
            }
        };
        let payload = match Self::clear_payload(&mut tx).await {
            Ok(payload) => payload,
            Err(error) => {
                let failure = rollback_memory_transaction(tx, error).await;
                return settle_memory_reservations(base, None, Err(failure)).await;
            }
        };
        let mut extra_demands = memory_write_demands(payload);
        for (extra, initial) in extra_demands.iter_mut().zip(base_demands) {
            extra.bytes = extra.bytes.saturating_sub(initial.bytes);
        }
        let extra = match (limiter, payload) {
            (Some(limiter), 1..) => match limiter.reserve(&extra_demands).await {
                Ok(reservation) => Some(reservation),
                Err(error) => {
                    let failure = rollback_memory_transaction(tx, error).await;
                    return settle_memory_reservations(base, None, Err(failure)).await;
                }
            },
            _ => None,
        };
        let result = match sqlx::query("DELETE FROM memories").execute(&mut *tx).await {
            Ok(_) => tx.commit().await.map_err(|error| {
                MemoryWriteFailure::Unknown(claw_api::ClawError::Memory(error.to_string()))
            }),
            Err(error) => Err(rollback_memory_transaction(
                tx,
                claw_api::ClawError::Memory(error.to_string()),
            )
            .await),
        };
        settle_memory_reservations(base, extra, result).await
    }

    async fn store_batch(&self, items: Vec<(String, MemoryMetadata)>) -> Result<Vec<String>> {
        self.batch_insert(items).await
    }

    async fn delete_batch(&self, ids: &[String]) -> Result<()> {
        self.batch_delete(ids).await
    }
}

/// 扩展查询方法：支持基于结构化列的过滤
impl SqliteMemory {
    /// 按来源过滤记忆
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_by_source(&self, source: &str, limit: usize) -> Result<Vec<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id, content, metadata FROM memories WHERE source = ? ORDER BY timestamp DESC LIMIT ?"
        )
        .bind(source)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 按最小重要性过滤记忆
    ///
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_by_importance(
        &self,
        min_importance: f32,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let pool = self.active_pool().await?;
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id, content, metadata FROM memories WHERE importance >= ? ORDER BY importance DESC LIMIT ?"
        )
        .bind(f64::from(min_importance))
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(&pool)
        .await
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 按时间范围过滤记忆
    ///
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_by_time_range(
        &self,
        after: chrono::DateTime<chrono::Utc>,
        before: Option<chrono::DateTime<chrono::Utc>>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let after_str = after.to_rfc3339();
        let pool = self.active_pool().await?;

        let rows: Vec<(String, String, String)> = match before {
            Some(before) => {
                let before_str = before.to_rfc3339();
                sqlx::query_as(
                    "SELECT id, content, metadata FROM memories WHERE timestamp >= ? AND timestamp <= ? ORDER BY timestamp DESC LIMIT ?"
                )
                .bind(&after_str)
                .bind(&before_str)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(&pool)
                .await
            }
            None => {
                sqlx::query_as(
                    "SELECT id, content, metadata FROM memories WHERE timestamp >= ? ORDER BY timestamp DESC LIMIT ?"
                )
                .bind(&after_str)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(&pool)
                .await
            }
        }
        .map_err(|e| claw_api::ClawError::Memory(e.to_string()))?;

        Self::rows_to_entries(rows)
    }

    /// 组合过滤：同时按来源和重要性过滤
    ///
    /// # Errors
    ///
    /// Returns an error if the database query fails.
    pub async fn get_filtered(
        &self,
        source: Option<&str>,
        min_importance: Option<f32>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let pool = self.active_pool().await?;
        filtered_memory_query(&pool, source, min_importance, limit).await
    }

    /// 辅助函数：将数据库行转换为 `MemoryEntry`
    fn rows_to_entries(rows: Vec<(String, String, String)>) -> Result<Vec<MemoryEntry>> {
        let mut entries = Vec::with_capacity(rows.len());
        for (id, content, metadata_json) in rows {
            if let Ok(metadata) = serde_json::from_str(&metadata_json) {
                entries.push(MemoryEntry {
                    id,
                    content,
                    metadata,
                    embedding: None,
                });
            }
        }

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct ReservationCounts {
        reserved: AtomicUsize,
        committed: AtomicUsize,
        released: AtomicUsize,
        fail_reserve_at: AtomicUsize,
        block_reserve_at: AtomicUsize,
        reserve_entered: tokio::sync::Notify,
        reserve_release: tokio::sync::Notify,
        demands: std::sync::Mutex<Vec<Vec<claw_api::storage_budget::StorageDemand>>>,
    }

    struct TestLimiter(Arc<ReservationCounts>);
    struct TestReservation(Arc<ReservationCounts>);

    #[derive(Default)]
    struct ReceiptCounts {
        reserved: AtomicUsize,
        attempts: AtomicUsize,
        settled: AtomicUsize,
        committed: AtomicUsize,
        released: AtomicUsize,
        net_growth: AtomicU64,
        settled_notify: tokio::sync::Notify,
    }

    struct ReceiptTestGuard {
        id: String,
        allocation: Option<claw_api::storage_budget::WalAllocation>,
        counts: Arc<ReceiptCounts>,
        failed_attempts: usize,
        failure_scope: &'static str,
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageReservation for ReceiptTestGuard {
        async fn commit(&mut self) -> Result<()> {
            Err(claw_api::ClawError::Execution("receipt required".into()))
        }

        async fn release(&mut self) -> Result<()> {
            Err(claw_api::ClawError::Execution("receipt required".into()))
        }

        async fn wal_allocation(&mut self) -> Result<claw_api::storage_budget::WalAllocation> {
            self.allocation
                .take()
                .ok_or_else(|| claw_api::ClawError::Execution("allocation already issued".into()))
        }

        async fn commit_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<()> {
            self.record_receipt(receipt, true)
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<()> {
            self.record_receipt(receipt, false)
        }
    }

    impl ReceiptTestGuard {
        fn record_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
            committed: bool,
        ) -> Result<()> {
            if receipt.allocation_id() != self.id {
                return Err(claw_api::ClawError::Execution("wrong receipt".into()));
            }
            let previous = self.counts.attempts.fetch_add(1, Ordering::SeqCst);
            if previous < self.failed_attempts {
                return Err(claw_api::ClawError::Busy {
                    scope: self.failure_scope.into(),
                    limit: 1,
                    active: 1,
                });
            }
            self.counts.settled.fetch_add(1, Ordering::SeqCst);
            if committed {
                self.counts.committed.fetch_add(1, Ordering::SeqCst);
            } else {
                self.counts.released.fetch_add(1, Ordering::SeqCst);
            }
            self.counts
                .net_growth
                .fetch_add(receipt.net_growth_bytes(), Ordering::SeqCst);
            self.counts.settled_notify.notify_one();
            Ok(())
        }
    }

    struct RequestTestLimiter {
        counts: Arc<ReceiptCounts>,
        traces: std::sync::Mutex<Vec<String>>,
        block_first: std::sync::atomic::AtomicBool,
        reserve_entered: tokio::sync::Notify,
        reserve_release: tokio::sync::Notify,
    }

    static NEXT_SCHEMA_TEST_ID: AtomicUsize = AtomicUsize::new(0);

    struct SchemaTestLimiter {
        counts: Arc<ReceiptCounts>,
        failed_attempts: usize,
    }

    struct GraphJournalTestLimiter {
        counts: Arc<ReceiptCounts>,
        classes: std::sync::Mutex<Vec<claw_api::storage_budget::StorageClass>>,
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for GraphJournalTestLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>> {
            use claw_api::storage_budget::{StorageClass, WalAllocation, WalDatabase};
            let [demand] = demands else {
                return Err(claw_api::ClawError::Execution(
                    "expected one WAL demand".into(),
                ));
            };
            self.classes.lock().unwrap().push(demand.class);
            if demand.class != StorageClass::GraphWal {
                return Err(claw_api::ClawError::Execution("wrong WAL database".into()));
            }
            let id = format!(
                "graph-journal-{}",
                NEXT_SCHEMA_TEST_ID.fetch_add(1, Ordering::SeqCst)
            );
            Ok(Box::new(ReceiptTestGuard {
                allocation: Some(WalAllocation::from_persisted(
                    id.clone(),
                    WalDatabase::Graph,
                    demand.bytes,
                    2 * 1024 * 1024,
                )?),
                id,
                counts: Arc::clone(&self.counts),
                failed_attempts: 0,
                failure_scope: "storage_accounting",
            }))
        }
    }

    #[derive(Default)]
    struct OpenTestCounts {
        database_active: AtomicUsize,
        database_peak: AtomicUsize,
        receipts: AtomicUsize,
    }

    struct OpenTestLimiter(Arc<OpenTestCounts>);

    struct OpenTestGuard {
        counts: Arc<OpenTestCounts>,
        allocation: Option<claw_api::storage_budget::WalAllocation>,
        allocation_id: Option<String>,
        database_reserved: bool,
        finished: bool,
    }

    impl OpenTestGuard {
        fn finish(&mut self) -> Result<()> {
            if self.finished {
                return Err(claw_api::ClawError::Execution(
                    "reservation already settled".into(),
                ));
            }
            self.finished = true;
            if self.database_reserved {
                self.counts.database_active.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for OpenTestLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>> {
            use claw_api::storage_budget::{StorageClass, WalAllocation, WalDatabase};
            let database_reserved = demands
                .iter()
                .any(|demand| demand.class == StorageClass::MemoryDatabase && demand.bytes != 0);
            let wal = demands
                .iter()
                .find(|demand| demand.class == StorageClass::MemoryWal && demand.bytes != 0);
            let allocation_id = wal.map(|_| {
                format!(
                    "open-{}",
                    NEXT_SCHEMA_TEST_ID.fetch_add(1, Ordering::SeqCst)
                )
            });
            let allocation = match (wal, allocation_id.as_ref()) {
                (Some(wal), Some(id)) => Some(WalAllocation::from_persisted(
                    id.clone(),
                    WalDatabase::Memory,
                    wal.bytes,
                    2 * 1024 * 1024,
                )?),
                _ => None,
            };
            if database_reserved {
                let active = self.0.database_active.fetch_add(1, Ordering::SeqCst) + 1;
                self.0.database_peak.fetch_max(active, Ordering::SeqCst);
            }
            Ok(Box::new(OpenTestGuard {
                counts: Arc::clone(&self.0),
                allocation,
                allocation_id,
                database_reserved,
                finished: false,
            }))
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageReservation for OpenTestGuard {
        async fn commit(&mut self) -> Result<()> {
            if self.allocation_id.is_some() {
                return Err(claw_api::ClawError::Execution("receipt required".into()));
            }
            self.finish()
        }

        async fn release(&mut self) -> Result<()> {
            if self.allocation_id.is_some() {
                return Err(claw_api::ClawError::Execution("receipt required".into()));
            }
            self.finish()
        }

        async fn wal_allocation(&mut self) -> Result<claw_api::storage_budget::WalAllocation> {
            self.allocation
                .take()
                .ok_or_else(|| claw_api::ClawError::Execution("allocation unavailable".into()))
        }

        async fn commit_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<()> {
            self.record_receipt(receipt)
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<()> {
            self.record_receipt(receipt)
        }
    }

    impl OpenTestGuard {
        fn record_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<()> {
            if self.allocation_id.as_deref() != Some(receipt.allocation_id()) {
                return Err(claw_api::ClawError::Execution("wrong WAL receipt".into()));
            }
            self.finish()?;
            self.counts.receipts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for SchemaTestLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>> {
            use claw_api::storage_budget::{StorageClass, WalAllocation, WalDatabase};
            self.counts.reserved.fetch_add(1, Ordering::SeqCst);
            let bytes = demands
                .iter()
                .find(|demand| demand.class == StorageClass::MemoryWal)
                .ok_or_else(|| claw_api::ClawError::Execution("missing memory WAL".into()))?
                .bytes;
            let id = format!(
                "schema-{}",
                NEXT_SCHEMA_TEST_ID.fetch_add(1, Ordering::SeqCst)
            );
            Ok(Box::new(ReceiptTestGuard {
                allocation: Some(WalAllocation::from_persisted(
                    id.clone(),
                    WalDatabase::Memory,
                    bytes,
                    2 * 1024 * 1024,
                )?),
                id,
                counts: Arc::clone(&self.counts),
                failed_attempts: self.failed_attempts,
                failure_scope: "storage_accounting",
            }))
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for RequestTestLimiter {
        async fn reserve(
            &self,
            _demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>> {
            Err(claw_api::ClawError::Execution(
                "request test requires a trace".into(),
            ))
        }

        async fn reserve_request_write(
            &self,
            trace_id: &str,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>> {
            use claw_api::storage_budget::{StorageClass, WalAllocation, WalDatabase};
            let bytes = demands
                .iter()
                .find(|demand| demand.class == StorageClass::MemoryWal)
                .ok_or_else(|| claw_api::ClawError::Execution("missing memory WAL".into()))?
                .bytes;
            self.traces.lock().unwrap().push(trace_id.to_string());
            let id = format!("memory-request-{}", self.traces.lock().unwrap().len());
            if self.block_first.swap(false, Ordering::SeqCst) {
                self.reserve_entered.notify_one();
                self.reserve_release.notified().await;
            }
            Ok(Box::new(ReceiptTestGuard {
                allocation: Some(WalAllocation::from_persisted_request(
                    id.clone(),
                    WalDatabase::Memory,
                    bytes,
                    2 * 1024 * 1024,
                    trace_id.to_string(),
                )?),
                id,
                counts: Arc::clone(&self.counts),
                failed_attempts: 0,
                failure_scope: "storage_accounting",
            }))
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageLimiter for TestLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>> {
            let count = self.0.reserved.fetch_add(1, Ordering::SeqCst) + 1;
            self.0.demands.lock().unwrap().push(demands.to_vec());
            if self.0.fail_reserve_at.load(Ordering::SeqCst) == count {
                return Err(claw_api::ClawError::ResourceLimit(
                    "test reservation refused".to_string(),
                ));
            }
            if self.0.block_reserve_at.load(Ordering::SeqCst) == count {
                self.0.reserve_entered.notify_one();
                self.0.reserve_release.notified().await;
            }
            Ok(Box::new(TestReservation(Arc::clone(&self.0))))
        }
    }

    #[async_trait]
    impl claw_api::storage_budget::StorageReservation for TestReservation {
        async fn commit(&mut self) -> Result<()> {
            self.0.committed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn release(&mut self) -> Result<()> {
            self.0.released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn test_metadata(source: &str) -> MemoryMetadata {
        MemoryMetadata {
            source: source.into(),
            timestamp: Utc::now(),
            tags: vec!["test".into()],
            importance: 0.5,
        }
    }

    async fn setup_db() -> SqliteMemory {
        SqliteMemory::new("sqlite::memory:")
            .await
            .expect("failed to create in-memory db")
    }

    #[tokio::test]
    async fn search_treats_natural_language_as_literal_fts_data() {
        let memory = setup_db().await;
        let mut ids = Vec::new();
        for content in [
            "microduck battery ready",
            "agent.observe fresh",
            "alpha\"beta motor",
            "alpha beta both",
            "alpha OR gamma operator",
            "NEAR alpha beta literal",
            "metadata:title source",
            "机器人 telemetry",
            "battery unrelated",
        ] {
            ids.push(
                memory
                    .store(content.into(), test_metadata("literal-query"))
                    .await
                    .unwrap(),
            );
        }
        let mut failures = Vec::new();
        for (query, indices) in [
            ("microduck?", vec![0]),
            ("agent.observe", vec![1]),
            ("alpha\"beta", vec![2, 3, 5]),
            ("alpha(beta)", vec![2, 3, 5]),
            ("alpha OR gamma", vec![4]),
            ("NEAR(alpha,beta)", vec![5]),
            ("metadata:title", vec![6]),
            ("机器人", vec![7]),
            ("battery microduck", vec![0]),
            ("alpha beta", vec![2, 3, 5]),
            ("OR", vec![4]),
            ("NEAR", vec![5]),
            ("micro*", vec![]),
            ("  \t ", vec![]),
            ("!!!", vec![]),
            ("\"()", vec![]),
            ("*** .", vec![]),
        ] {
            let expected: std::collections::BTreeSet<_> = indices
                .into_iter()
                .map(|index| ids[index].clone())
                .collect();
            match memory.search(query.into(), 16).await {
                Ok(found) => {
                    let found: std::collections::BTreeSet<_> =
                        found.into_iter().map(|row| row.entry.id).collect();
                    if found != expected {
                        failures.push(format!("{query:?}: expected {expected:?}, got {found:?}"));
                    }
                }
                Err(error) => failures.push(format!("{query:?}: {error}")),
            }
        }
        memory.close().await;
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[tokio::test]
    async fn recall_filters_review_tags_before_limit_and_preserves_search() {
        let memory = setup_db().await;
        let mut denied = std::collections::BTreeSet::new();
        for index in 0..8 {
            let mut metadata = test_metadata("unreviewed");
            metadata.tags = match index % 4 {
                0 => vec!["review_required".into()],
                1 => vec!["REJECTED_CANDIDATE".into()],
                2 => vec!["approved_candidate".into(), "REVIEW_REQUIRED".into()],
                _ => vec!["rejected_candidate".into()],
            };
            denied.insert(
                memory
                    .store("microduck ".repeat(8), metadata)
                    .await
                    .unwrap(),
            );
        }
        let fact = memory
            .store(
                "microduck battery historical fact".into(),
                test_metadata("inspection"),
            )
            .await
            .unwrap();
        let search = memory.search("microduck".into(), 8).await.unwrap();
        assert_eq!(search.len(), 8);
        assert!(search.iter().all(|row| denied.contains(&row.entry.id)));
        let recalled = memory.recall("microduck".into(), 8).await.unwrap();
        assert_eq!(recalled.len(), 1);
        assert_eq!(recalled[0].entry.id, fact);
        assert!(
            memory
                .recall("microduck".into(), 0)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(memory.count().await.unwrap(), 9);
        memory.close().await;
    }

    #[tokio::test]
    async fn recall_keeps_invalid_metadata_closed_and_recovers_after_explicit_repair() {
        let memory = setup_db().await;
        let invalid = memory
            .store("microduck ".repeat(8), test_metadata("corrupted"))
            .await
            .unwrap();
        let fact = memory
            .store(
                "microduck battery historical fact".into(),
                test_metadata("inspection"),
            )
            .await
            .unwrap();
        let pool = memory.active_pool().await.unwrap();
        for metadata in [
            "{not_json",
            r#"{"source":"corrupted","timestamp":"2026-11-23T00:00:00Z","tags":[7],"importance":0.5}"#,
        ] {
            sqlx::query("UPDATE memories SET metadata = ? WHERE id = ?")
                .bind(metadata)
                .bind(&invalid)
                .execute(&pool)
                .await
                .unwrap();
            let recalled = memory.recall("microduck".into(), 8).await.unwrap();
            assert_eq!(recalled.len(), 1);
            assert_eq!(recalled[0].entry.id, fact);
        }
        sqlx::query("UPDATE memories SET metadata = ? WHERE id = ?")
            .bind(r#"{"source":"corrupted","timestamp":"invalid","tags":[],"importance":0.5}"#)
            .bind(&invalid)
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(memory.recall("microduck".into(), 8).await,
            Err(claw_api::ClawError::Memory(ref message)) if message.starts_with("stored memory metadata is invalid:")));
        assert_eq!(memory.count().await.unwrap(), 2);
        let mut repaired = test_metadata("explicit-repair");
        repaired.tags = vec!["review_required".into()];
        memory
            .update(&invalid, "microduck ".repeat(8), repaired)
            .await
            .unwrap();
        let recalled = memory.recall("microduck".into(), 8).await.unwrap();
        assert_eq!(recalled.len(), 1);
        assert_eq!(recalled[0].entry.id, fact);
        assert_eq!(
            memory.get(&invalid).await.unwrap().unwrap().metadata.source,
            "explicit-repair"
        );
        memory.close().await;
    }

    #[tokio::test]
    async fn search_scores_preserve_bm25_relevance_after_bounding() {
        let memory = setup_db().await;
        let strong = memory
            .store("alpha alpha alpha".into(), test_metadata("strong"))
            .await
            .unwrap();
        let weak = memory
            .store(
                format!("alpha {}", "unrelated ".repeat(25)),
                test_metadata("weak"),
            )
            .await
            .unwrap();
        memory
            .store("no matching keyword".into(), test_metadata("other"))
            .await
            .unwrap();
        let found = memory.search("alpha".into(), 8).await.unwrap();
        memory.close().await;
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].entry.id, strong);
        assert_eq!(found[1].entry.id, weak);
        assert!(
            found
                .iter()
                .all(|row| row.score.is_finite() && (0.0..=1.0).contains(&row.score)),
            "{found:?}"
        );
        assert!(
            found[0].score.clamp(0.0, 1.0) > found[1].score.clamp(0.0, 1.0),
            "bounded routing must retain the stronger FTS5 match: {found:?}"
        );
    }

    #[tokio::test]
    async fn managed_wal_receipt_stays_available_after_settlement_failure() {
        use claw_api::storage_budget::{WalAllocation, WalDatabase};
        let counts = Arc::new(ReceiptCounts::default());
        let guard = ReceiptTestGuard {
            id: "retry-allocation".into(),
            allocation: Some(
                WalAllocation::from_persisted(
                    "retry-allocation".into(),
                    WalDatabase::Memory,
                    1024 * 1024,
                    2 * 1024 * 1024,
                )
                .unwrap(),
            ),
            counts: Arc::clone(&counts),
            failed_attempts: 3,
            failure_scope: "storage_accounting",
        };
        let mut reservation =
            ManagedWalReservation::new(Box::new(guard), WalDatabase::Memory, None)
                .await
                .unwrap();
        assert!(
            reservation
                .settle(ManagedWalOutcome::RolledBack)
                .await
                .is_err()
        );
        reservation.finish_unbound().unwrap();
        assert!(
            reservation
                .settle(ManagedWalOutcome::Committed)
                .await
                .is_err()
        );
        assert_eq!(counts.attempts.load(Ordering::SeqCst), 0);
        let error = reservation
            .settle(ManagedWalOutcome::RolledBack)
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            claw_api::ClawError::Execution(message) if message.contains("remains pending")
        ));
        assert_eq!(counts.attempts.load(Ordering::SeqCst), 3);
        assert_eq!(counts.settled.load(Ordering::SeqCst), 0);
        reservation
            .settle(ManagedWalOutcome::RolledBack)
            .await
            .unwrap();
        assert_eq!(counts.attempts.load(Ordering::SeqCst), 4);
        assert_eq!(counts.settled.load(Ordering::SeqCst), 1);
        assert!(
            reservation
                .settle(ManagedWalOutcome::Committed)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn managed_wal_does_not_retry_unrelated_busy() {
        use claw_api::storage_budget::{WalAllocation, WalDatabase};
        let counts = Arc::new(ReceiptCounts::default());
        let guard = ReceiptTestGuard {
            id: "unrelated-busy".into(),
            allocation: Some(
                WalAllocation::from_persisted(
                    "unrelated-busy".into(),
                    WalDatabase::Memory,
                    1024 * 1024,
                    2 * 1024 * 1024,
                )
                .unwrap(),
            ),
            counts: Arc::clone(&counts),
            failed_attempts: 1,
            failure_scope: "runtime_outstanding",
        };
        let mut reservation =
            ManagedWalReservation::new(Box::new(guard), WalDatabase::Memory, None)
                .await
                .unwrap();
        reservation.finish_unbound().unwrap();
        let error = reservation
            .settle(ManagedWalOutcome::RolledBack)
            .await
            .unwrap_err();
        assert!(is_managed_wal_settlement_pending(&error));
        assert_eq!(counts.attempts.load(Ordering::SeqCst), 1);
        reservation
            .settle(ManagedWalOutcome::RolledBack)
            .await
            .unwrap();
        assert_eq!(counts.attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn managed_wal_reservation_uses_real_sqlite_receipt() {
        use claw_api::storage_budget::{WalAllocation, WalDatabase};
        use sqlx::Connection;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Memory,
            32 * 1024 * 1024,
        )
        .unwrap();
        let counts = Arc::new(ReceiptCounts::default());
        let guard = ReceiptTestGuard {
            id: "real-allocation".into(),
            allocation: Some(
                WalAllocation::from_persisted(
                    "real-allocation".into(),
                    WalDatabase::Memory,
                    2 * 1024 * 1024,
                    2 * 1024 * 1024,
                )
                .unwrap(),
            ),
            counts: Arc::clone(&counts),
            failed_attempts: 0,
            failure_scope: "storage_accounting",
        };
        let mut reservation =
            ManagedWalReservation::new(Box::new(guard), WalDatabase::Memory, None)
                .await
                .unwrap();
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let (options, bootstrap) = vfs.bootstrap_options(options, reservation.grant()).unwrap();
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&mut connection)
            .await
            .unwrap();
        let mut tx = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("CREATE TABLE receipt_test (value TEXT)")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        vfs.unbind(&mut connection, reservation.grant())
            .await
            .unwrap();
        reservation
            .settle(ManagedWalOutcome::Committed)
            .await
            .unwrap();
        assert_eq!(counts.settled.load(Ordering::SeqCst), 1);
        assert!(counts.net_growth.load(Ordering::SeqCst) > 0);
        drop(bootstrap);
        connection.close().await.unwrap();
        root.close().unwrap();
    }

    #[tokio::test]
    async fn managed_schema_statements_settle_each_real_transaction() {
        use claw_api::storage_budget::WalDatabase;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let original = SqliteMemory::open(&path, 1).await.unwrap();
        original.close().await;
        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Memory,
            32 * 1024 * 1024,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&path)))
            .await
            .unwrap();
        let counts = Arc::new(ReceiptCounts::default());
        let limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&counts),
                failed_attempts: 0,
            });
        execute_managed_schema_statement(
            pool.clone(),
            vfs.clone(),
            Arc::clone(&limiter),
            WalDatabase::Memory,
            2 * 1024 * 1024,
            "CREATE TABLE schema_test (value TEXT)",
        )
        .await
        .unwrap();
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        assert!(counts.net_growth.load(Ordering::SeqCst) > 0);
        let error = execute_managed_schema_statement(
            pool.clone(),
            vfs.clone(),
            Arc::clone(&limiter),
            WalDatabase::Memory,
            2 * 1024 * 1024,
            "ALTER TABLE schema_test ADD COLUMN value TEXT",
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("duplicate column"));
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
        let columns: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('schema_test')")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(columns, 1);
        let error = execute_managed_schema_transaction(
            pool.clone(),
            vfs.clone(),
            Arc::clone(&limiter),
            WalDatabase::Memory,
            2 * 1024 * 1024,
            ManagedSchemaBegin::Immediate,
            vec![
                ManagedSchemaStep::Statement("CREATE TABLE schema_atomic (value TEXT)"),
                ManagedSchemaStep::AddColumnIfMissing {
                    table: "schema_atomic",
                    column: "added",
                    statement: "ALTER TABLE schema_atomic ADD COLUMN added TEXT",
                },
                ManagedSchemaStep::Statement(
                    "CREATE INDEX schema_bad_index ON schema_atomic(nonexistent)",
                ),
            ],
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("no such column"));
        assert_eq!(counts.released.load(Ordering::SeqCst), 2);
        let rolled_back: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_atomic'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rolled_back, 0, "all schema steps must roll back together");

        for _ in 0..2 {
            execute_managed_schema_transaction(
                pool.clone(),
                vfs.clone(),
                Arc::clone(&limiter),
                WalDatabase::Memory,
                2 * 1024 * 1024,
                ManagedSchemaBegin::Deferred,
                vec![
                    ManagedSchemaStep::Statement(
                        "CREATE TABLE IF NOT EXISTS schema_legacy (value TEXT)",
                    ),
                    ManagedSchemaStep::AddColumnIfMissing {
                        table: "schema_legacy",
                        column: "added",
                        statement: "ALTER TABLE schema_legacy ADD COLUMN added TEXT",
                    },
                    ManagedSchemaStep::Statement(
                        "CREATE INDEX IF NOT EXISTS schema_legacy_added ON schema_legacy(added)",
                    ),
                ],
            )
            .await
            .unwrap();
        }
        let columns: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('schema_legacy')")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(columns, 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 3);
        let transient_counts = Arc::new(ReceiptCounts::default());
        let transient_limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&transient_counts),
                failed_attempts: 1,
            });
        execute_managed_schema_statement(
            pool.clone(),
            vfs.clone(),
            transient_limiter,
            WalDatabase::Memory,
            2 * 1024 * 1024,
            "CREATE TABLE schema_busy_once (value TEXT)",
        )
        .await
        .unwrap();
        assert_eq!(transient_counts.attempts.load(Ordering::SeqCst), 2);
        assert_eq!(transient_counts.committed.load(Ordering::SeqCst), 1);
        let busy_counts = Arc::new(ReceiptCounts::default());
        let busy_limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&busy_counts),
                failed_attempts: 3,
            });
        let error = execute_managed_schema_statement(
            pool.clone(),
            vfs.clone(),
            busy_limiter,
            WalDatabase::Memory,
            2 * 1024 * 1024,
            "CREATE TABLE schema_once (value TEXT)",
        )
        .await
        .unwrap_err();
        assert!(is_managed_wal_settlement_pending(&error));
        assert_eq!(busy_counts.attempts.load(Ordering::SeqCst), 3);
        assert_eq!(busy_counts.settled.load(Ordering::SeqCst), 0);
        let tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_once'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            tables, 1,
            "SQL commit must not be repeated during settlement"
        );
        let denied_counts = Arc::new(ReceiptCounts::default());
        let denied_limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&denied_counts),
                failed_attempts: 0,
            });
        let error = execute_managed_schema_statement(
            pool.clone(),
            vfs.clone(),
            denied_limiter,
            WalDatabase::Memory,
            1,
            "CREATE TABLE schema_denied (value TEXT)",
        )
        .await
        .unwrap_err();
        assert!(matches!(error, claw_api::ClawError::Execution(_)));
        assert_eq!(denied_counts.settled.load(Ordering::SeqCst), 0);
        let denied: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_denied'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(denied, 0);
        let recovered_counts = Arc::new(ReceiptCounts::default());
        let recovered_limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&recovered_counts),
                failed_attempts: 0,
            });
        execute_managed_schema_statement(
            pool.clone(),
            vfs,
            recovered_limiter,
            WalDatabase::Memory,
            2 * 1024 * 1024,
            "CREATE TABLE schema_after_close (value TEXT)",
        )
        .await
        .unwrap();
        assert_eq!(recovered_counts.committed.load(Ordering::SeqCst), 1);
        pool.close().await;
        pool.set_connect_options(SqliteConnectOptions::new());
        root.close().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelled_schema_waiter_keeps_transaction_and_reservation() {
        use claw_api::storage_budget::WalDatabase;
        use sqlx::Connection;

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let original = SqliteMemory::open(&path, 1).await.unwrap();
        let initial_pool = original.active_pool().await.unwrap();
        sqlx::query("CREATE TABLE schema_seed (value TEXT)")
            .execute(&initial_pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO schema_seed(value) VALUES ('a'), ('b')")
            .execute(&initial_pool)
            .await
            .unwrap();
        original.close().await;
        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Memory,
            32 * 1024 * 1024,
        )
        .unwrap();
        let options = vfs.options(SqliteConnectOptions::new().filename(&path));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let mut peer = SqliteConnection::connect_with(&options).await.unwrap();
        {
            let mut handle = peer.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_schema_hold", |left, right| left.cmp(right))
                .unwrap();
        }
        let mut connection = pool.acquire().await.unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_schema_hold", move |left, right| {
                    if !entered.swap(true, Ordering::SeqCst) {
                        let _ = entered_tx.send(());
                        let _ = release_rx.lock().unwrap().recv();
                    }
                    left.cmp(right)
                })
                .unwrap();
        }
        drop(connection);
        let counts = Arc::new(ReceiptCounts::default());
        let limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&counts),
                failed_attempts: 0,
            });
        let waiter = tokio::spawn(execute_managed_schema_transaction(
            pool.clone(),
            vfs.clone(),
            limiter,
            WalDatabase::Memory,
            2 * 1024 * 1024,
            ManagedSchemaBegin::Immediate,
            vec![
                ManagedSchemaStep::Statement("CREATE TABLE schema_held (value TEXT)"),
                ManagedSchemaStep::Statement(
                    "CREATE INDEX schema_held_index ON schema_seed(value COLLATE __claw_schema_hold)",
                ),
            ],
        ));
        let entered = tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap();
        if let Err(error) = entered {
            let _ = release_tx.send(());
            waiter.abort();
            panic!("schema transaction did not reach SQLite: {error}");
        }
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(counts.settled.load(Ordering::SeqCst), 0);
        let before = tokio::time::timeout(
            Duration::from_secs(5),
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_held'",
            )
            .fetch_one(&mut peer),
        )
        .await;
        if before.is_err() {
            let _ = release_tx.send(());
            panic!("schema peer read did not finish");
        }
        let before = before.unwrap().unwrap();
        assert_eq!(before, 0, "partial schema must not be visible");
        release_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), counts.settled_notify.notified())
            .await
            .expect("schema worker did not settle");
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
        let after: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_held'",
        )
        .fetch_one(&mut peer)
        .await
        .unwrap();
        assert_eq!(after, 1);
        peer.close().await.unwrap();
        pool.close().await;
        pool.set_connect_options(SqliteConnectOptions::new());
        drop(vfs);
        root.close().unwrap();
    }

    #[tokio::test]
    async fn managed_memory_writes_preserve_atomicity_and_bounds() {
        use claw_api::storage_budget::WalDatabase;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let original = SqliteMemory::open(&path, 1).await.unwrap();
        let initial_pool = original.active_pool().await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_managed_update BEFORE UPDATE ON memories \
             WHEN NEW.content = 'reject' BEGIN SELECT RAISE(ABORT, 'update refused'); END",
        )
        .execute(&initial_pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_managed_delete BEFORE DELETE ON memories \
             WHEN OLD.content = 'managed second' BEGIN SELECT RAISE(ABORT, 'delete refused'); END",
        )
        .execute(&initial_pool)
        .await
        .unwrap();
        original.close().await;
        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Memory,
            32 * 1024 * 1024,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&path)))
            .await
            .unwrap();
        let counts = Arc::new(ReceiptCounts::default());
        let limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(SchemaTestLimiter {
                counts: Arc::clone(&counts),
                failed_attempts: 0,
            });
        let db = SqliteMemory {
            pool: RwLock::new(Some(pool)),
            #[cfg(windows)]
            database_path: Some(path),
            write_gate: Arc::new(Mutex::new(())),
            max_entries: usize::MAX,
            capacity_skips: AtomicU64::new(0),
            storage_limiter: Some(limiter),
            wal_vfs: Some(vfs),
        };
        let ids = db
            .store_batch(vec![
                ("managed first".into(), test_metadata("test")),
                ("managed second".into(), test_metadata("test")),
            ])
            .await
            .unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(db.count().await.unwrap(), 2);
        assert_eq!(
            db.get(&ids[0]).await.unwrap().unwrap().content,
            "managed first"
        );
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        db.update(&ids[0], "updated managed".into(), test_metadata("test"))
            .await
            .unwrap();
        assert_eq!(
            db.get(&ids[0]).await.unwrap().unwrap().content,
            "updated managed"
        );
        assert_eq!(db.search("updated".into(), 10).await.unwrap().len(), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 2);
        let error = db
            .update(&ids[0], "reject".into(), test_metadata("test"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("update refused"));
        assert_eq!(
            db.get(&ids[0]).await.unwrap().unwrap().content,
            "updated managed"
        );
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);

        let mut invalid = (0..300)
            .map(|index| (format!("rollback {index}"), test_metadata("test")))
            .collect::<Vec<_>>();
        invalid.push(("x".repeat(256 * 1024 + 1), test_metadata("test")));
        let error = db.store_batch(invalid).await.unwrap_err();
        assert!(matches!(error, claw_api::ClawError::ResourceLimit(_)));
        assert_eq!(db.count().await.unwrap(), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 2);
        assert_eq!(counts.released.load(Ordering::SeqCst), 2);
        let error = db.delete_batch(&ids).await.unwrap_err();
        assert!(error.to_string().contains("delete refused"));
        assert_eq!(db.count().await.unwrap(), 2);
        assert_eq!(
            db.get(&ids[0]).await.unwrap().unwrap().content,
            "updated managed"
        );
        assert_eq!(counts.released.load(Ordering::SeqCst), 3);
        db.update(&ids[1], "unlocked".into(), test_metadata("test"))
            .await
            .unwrap();
        db.delete_batch(&[ids[1].clone()]).await.unwrap();
        db.delete("missing-id").await.unwrap();
        assert_eq!(db.count().await.unwrap(), 1);
        assert!(db.get(&ids[1]).await.unwrap().is_none());
        assert_eq!(counts.committed.load(Ordering::SeqCst), 5);
        let metadata_only_count = claw_api::ResourceLimits::default().max_retained_bytes
            / std::mem::size_of::<String>()
            + 1;
        let empty_ids = vec![String::new(); metadata_only_count];
        let before_large_delete = counts.reserved.load(Ordering::SeqCst);
        let error = db.delete_batch(&empty_ids).await.unwrap_err();
        assert!(matches!(error, claw_api::ClawError::ResourceLimit(_)));
        assert_eq!(counts.reserved.load(Ordering::SeqCst), before_large_delete);
        assert_eq!(db.count().await.unwrap(), 1);
        let reserved_before = counts.reserved.load(Ordering::SeqCst);
        db.clear().await.unwrap();
        assert_eq!(counts.reserved.load(Ordering::SeqCst) - reserved_before, 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 7);
        assert_eq!(db.count().await.unwrap(), 0);
        assert!(db.search("updated".into(), 10).await.unwrap().is_empty());
        db.close().await;
        drop(db);
        root.close().unwrap();
    }

    #[tokio::test]
    async fn managed_memory_open_reserves_startup_and_schema_in_sequence() {
        use claw_api::storage_budget::WalDatabase;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let limits = claw_api::budget::StorageLimits::default();
        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let lifetime = Arc::new(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.path().join("lifetime.lock"))
                .unwrap(),
        );
        let counts = Arc::new(OpenTestCounts::default());
        let limiter: Arc<dyn claw_api::storage_budget::StorageLimiter> =
            Arc::new(OpenTestLimiter(Arc::clone(&counts)));
        let db = SqliteMemory::open_with_managed_storage(
            &path,
            2,
            &limits,
            Arc::clone(&limiter),
            Arc::clone(&lifetime),
            vfs.clone(),
        )
        .await
        .unwrap();
        assert!(db.runtime_wal_vfs().is_some());
        assert_eq!(counts.database_peak.load(Ordering::SeqCst), 1);
        assert_eq!(counts.database_active.load(Ordering::SeqCst), 0);
        assert!(counts.receipts.load(Ordering::SeqCst) > 0);
        let id = db
            .store("managed startup".into(), test_metadata("test"))
            .await
            .unwrap();
        db.close().await;
        drop(db);

        let reopened =
            SqliteMemory::open_with_managed_storage(&path, 2, &limits, limiter, lifetime, vfs)
                .await
                .unwrap();
        assert_eq!(
            reopened.get(&id).await.unwrap().unwrap().content,
            "managed startup"
        );
        assert_eq!(counts.database_peak.load(Ordering::SeqCst), 1);
        assert_eq!(counts.database_active.load(Ordering::SeqCst), 0);
        reopened.close().await;
        drop(reopened);
        root.close().unwrap();
    }

    #[tokio::test]
    async fn managed_graph_journal_uses_graph_wal_reservation() {
        use claw_api::storage_budget::{StorageClass, WalDatabase};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("graph.sqlite3");
        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Graph,
            32 * 1024 * 1024,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                vfs.options(
                    SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true),
                ),
            )
            .await
            .unwrap();
        let counts = Arc::new(ReceiptCounts::default());
        let limiter = Arc::new(GraphJournalTestLimiter {
            counts: Arc::clone(&counts),
            classes: std::sync::Mutex::new(Vec::new()),
        });
        let storage: Arc<dyn claw_api::storage_budget::StorageLimiter> = limiter.clone();
        set_managed_journal_mode(
            pool.clone(),
            vfs.clone(),
            storage,
            WalDatabase::Graph,
            2 * 1024 * 1024,
        )
        .await
        .unwrap();
        assert_eq!(
            limiter.classes.lock().unwrap().as_slice(),
            &[StorageClass::GraphWal]
        );
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        pool.close().await;
        pool.set_connect_options(SqliteConnectOptions::new());
        drop(vfs);
        root.close().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn request_store_worker_keeps_trace_and_reservation_after_waiter_cancel() {
        use claw_api::storage_budget::WalDatabase;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let original = SqliteMemory::open(&path, 1).await.unwrap();
        let pool = original.active_pool().await.unwrap();
        let mut connection = pool.acquire().await.unwrap();
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_request_hold", |left, right| left.cmp(right))
                .unwrap();
        }
        sqlx::query(
            "CREATE TRIGGER test_hold_request BEFORE INSERT ON memories \
             WHEN NEW.content COLLATE __claw_request_hold < 'z' BEGIN SELECT 1; END",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
        drop(connection);
        original.close().await;

        let vfs = crate::sqlite_vfs::WalVfsDatabase::register(
            &path,
            WalDatabase::Memory,
            32 * 1024 * 1024,
        )
        .unwrap();
        let options = vfs.options(
            SqliteConnectOptions::new()
                .filename(&path)
                .busy_timeout(Duration::from_secs(5)),
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let mut connection = pool.acquire().await.unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_request_hold", move |left, right| {
                    if !entered.swap(true, Ordering::SeqCst) {
                        let _ = entered_tx.send(());
                        let _ = release_rx.lock().unwrap().recv();
                    }
                    left.cmp(right)
                })
                .unwrap();
        }
        drop(connection);
        let counts = Arc::new(ReceiptCounts::default());
        let limiter = Arc::new(RequestTestLimiter {
            counts: Arc::clone(&counts),
            traces: std::sync::Mutex::new(Vec::new()),
            block_first: std::sync::atomic::AtomicBool::new(true),
            reserve_entered: tokio::sync::Notify::new(),
            reserve_release: tokio::sync::Notify::new(),
        });
        let db = Arc::new(SqliteMemory {
            pool: RwLock::new(Some(pool)),
            #[cfg(windows)]
            database_path: Some(path),
            write_gate: Arc::new(Mutex::new(())),
            max_entries: 1,
            capacity_skips: AtomicU64::new(0),
            storage_limiter: Some(limiter.clone()),
            wal_vfs: Some(vfs),
        });
        let budget = claw_api::TaskBudget::new(
            claw_api::ResourceLimits::default(),
            std::time::Instant::now(),
        )
        .unwrap();
        let work = budget
            .try_begin_work(claw_api::BudgetPhase::Ordinary)
            .unwrap();
        let writer = Arc::clone(&db);
        let waiter = tokio::spawn(async move {
            writer
                .store_for_request(
                    "original-trace",
                    "blocked".into(),
                    test_metadata("test"),
                    Some(work),
                )
                .await
        });
        if tokio::time::timeout(Duration::from_secs(5), limiter.reserve_entered.notified())
            .await
            .is_err()
        {
            limiter.reserve_release.notify_one();
            let _ = release_tx.send(());
            waiter.abort();
            panic!("request writer did not enter reservation");
        }
        assert_eq!(
            limiter.traces.lock().unwrap().as_slice(),
            &["original-trace"]
        );
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(budget.snapshot().active_work, 1);
        assert_eq!(budget.snapshot().retained_work, 1);
        assert_eq!(counts.settled.load(Ordering::SeqCst), 0);
        assert!(db.write_gate.try_lock().is_err());
        limiter.reserve_release.notify_one();
        let entered = tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap();
        if let Err(error) = entered {
            let _ = release_tx.send(());
            panic!("request writer did not enter SQLite: {error}");
        }
        assert_eq!(budget.snapshot().active_work, 1);
        assert_eq!(budget.snapshot().retained_work, 1);
        assert_eq!(counts.settled.load(Ordering::SeqCst), 0);
        assert!(db.write_gate.try_lock().is_err());
        release_tx.send(()).unwrap();
        let gate = tokio::time::timeout(Duration::from_secs(5), db.write_gate.lock())
            .await
            .expect("request worker did not finish");
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
        assert_eq!(budget.snapshot().active_work, 0);
        assert_eq!(budget.snapshot().retained_work, 0);
        assert!(counts.net_growth.load(Ordering::SeqCst) > 0);
        assert_eq!(db.count().await.unwrap(), 1);
        drop(gate);
        let work = budget
            .try_begin_work(claw_api::BudgetPhase::Ordinary)
            .unwrap();
        let error = db
            .store_for_request(
                "original-trace",
                "second".into(),
                test_metadata("test"),
                Some(work),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("memory capacity 1 exceeded"));
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
        assert_eq!(db.count().await.unwrap(), 1);
        db.close().await;
        drop(db);
        root.close().unwrap();
    }

    #[tokio::test]
    async fn request_memory_requires_accounting_before_writing() {
        let db = setup_db().await;
        let error = db
            .store_for_request(
                "original-trace",
                "request content".into(),
                test_metadata("test"),
                None,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("accounting is unavailable"));
        assert_eq!(db.count().await.unwrap(), 0);

        db.store("standalone content".into(), test_metadata("test"))
            .await
            .unwrap();
        assert_eq!(db.count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn batch_failure_rolls_back_before_releasing_reservation() {
        let counts = Arc::new(ReservationCounts::default());
        let db = setup_db()
            .await
            .with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts))));
        let mut items = (0..300)
            .map(|index| (format!("entry {index}"), test_metadata("test")))
            .collect::<Vec<_>>();
        items.push(("x".repeat(256 * 1024 + 1), test_metadata("test")));

        let error = db.batch_insert(items).await.unwrap_err();
        assert!(matches!(error, claw_api::ClawError::ResourceLimit(_)));
        assert_eq!(db.count().await.unwrap(), 0);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn batch_delete_failure_restores_entries_and_fts_before_release() {
        let db = setup_db().await;
        let mut items = (0..300)
            .map(|index| (format!("findme {index}"), test_metadata("test")))
            .collect::<Vec<_>>();
        items.push(("reject findme".into(), test_metadata("test")));
        let ids = db.store_batch(items).await.unwrap();
        let pool = db.active_pool().await.unwrap();
        sqlx::query(
            "CREATE TRIGGER test_reject_delete BEFORE DELETE ON memories \
             WHEN OLD.content = 'reject findme' \
             BEGIN SELECT RAISE(ABORT, 'test delete failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let db = db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts))));

        let error = db.batch_delete(&ids).await.unwrap_err();
        assert!(error.to_string().contains("test delete failure"));
        assert_eq!(db.count().await.unwrap(), 301);
        let fts_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM memories_fts WHERE memories_fts MATCH 'findme'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(fts_count, 301);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn clear_reserves_existing_data_before_deleting() {
        use claw_api::storage_budget::StorageClass;
        let db = setup_db().await;
        let content = "x".repeat(2048);
        db.store(content.clone(), test_metadata("test"))
            .await
            .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let db = db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts))));

        db.clear().await.unwrap();
        assert_eq!(db.count().await.unwrap(), 0);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 2);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
        let demands = counts.demands.lock().unwrap();
        assert_eq!(demands[0][1].class, StorageClass::MemoryWal);
        assert_eq!(demands[0][1].bytes, 512 * 1024);
        assert_eq!(demands[1][1].class, StorageClass::MemoryWal);
        assert!(demands[1][1].bytes >= u64::try_from(content.len()).unwrap() * 8);
        assert_eq!(demands[1][0].class, StorageClass::MemoryDatabase);
        assert!(demands[1][0].bytes >= u64::try_from(content.len()).unwrap() * 4);
    }

    #[tokio::test]
    async fn clear_counts_legacy_blob_in_importance() {
        let db = setup_db().await;
        let content = "legacy content";
        let id = db
            .store(content.into(), test_metadata("legacy"))
            .await
            .unwrap();
        let importance = vec![7_u8; 4096];
        let pool = db.active_pool().await.unwrap();
        sqlx::query("UPDATE memories SET importance = ? WHERE id = ?")
            .bind(&importance)
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let db = db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts))));

        db.clear().await.unwrap();
        assert_eq!(db.count().await.unwrap(), 0);
        let demands = counts.demands.lock().unwrap();
        assert_eq!(demands.len(), 2);
        assert!(
            demands[1][1].bytes >= u64::try_from(importance.len() + content.len()).unwrap() * 8
        );
        assert_eq!(counts.committed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn clear_refused_extra_reservation_rolls_back_and_preserves_rows() {
        let db = SqliteMemory::with_pool_size("sqlite::memory:", 1)
            .await
            .unwrap();
        db.store("saved content".into(), test_metadata("test"))
            .await
            .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        counts.fail_reserve_at.store(2, Ordering::SeqCst);
        let db = db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts))));

        let error = db.clear().await.unwrap_err();
        assert!(matches!(error, claw_api::ClawError::ResourceLimit(_)));
        assert_eq!(db.count().await.unwrap(), 1);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
        let pool = db.active_pool().await.unwrap();
        let mut connection = pool.acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn clear_holds_sqlite_writer_lock_while_reserving_existing_rows() {
        use sqlx::Connection;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let db = SqliteMemory::open(&path, 1).await.unwrap();
        db.store("saved content".into(), test_metadata("test"))
            .await
            .unwrap();
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .busy_timeout(Duration::ZERO);
        let mut peer = SqliteConnection::connect_with(&options).await.unwrap();
        let counts = Arc::new(ReservationCounts::default());
        counts.block_reserve_at.store(2, Ordering::SeqCst);
        let db = Arc::new(db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts)))));
        let writer = Arc::clone(&db);
        let task = tokio::spawn(async move { writer.clear().await });
        if tokio::time::timeout(Duration::from_secs(5), counts.reserve_entered.notified())
            .await
            .is_err()
        {
            counts.reserve_release.notify_one();
            task.abort();
            panic!("clear did not reach its second reservation");
        }
        let busy = sqlx::query("BEGIN IMMEDIATE").execute(&mut peer).await;
        if busy.is_ok() {
            sqlx::query("ROLLBACK").execute(&mut peer).await.unwrap();
            counts.reserve_release.notify_one();
            task.await.unwrap().unwrap();
            panic!("another writer acquired SQLite while clear was reserving");
        }
        counts.reserve_release.notify_one();
        task.await.unwrap().unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut peer)
            .await
            .unwrap();
        sqlx::query("ROLLBACK").execute(&mut peer).await.unwrap();
        assert_eq!(db.count().await.unwrap(), 0);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 2);
        peer.close().await.unwrap();
        db.close().await;
    }

    #[tokio::test]
    async fn sqlite_error_retains_reservation_when_outcome_is_unknown() {
        let db = setup_db().await;
        let id = db
            .store("before".into(), test_metadata("test"))
            .await
            .unwrap();
        let pool = db.active_pool().await.unwrap();
        sqlx::query(
            "CREATE TRIGGER test_reject_update BEFORE UPDATE ON memories \
             BEGIN SELECT RAISE(ABORT, 'test update failure'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let counts = Arc::new(ReservationCounts::default());
        let db = db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts))));

        let error = db
            .update(&id, "after".into(), test_metadata("test"))
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            claw_api::ClawError::Execution(message)
                if message.contains("write outcome is uncertain")
                    && message.contains("test update failure")
        ));
        assert_eq!(db.get(&id).await.unwrap().unwrap().content, "before");
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelling_blocked_sqlite_write_keeps_reservation() {
        let db = SqliteMemory::with_pool_size("sqlite::memory:", 1)
            .await
            .unwrap();
        let pool = db.active_pool().await.unwrap();
        let mut connection = pool.acquire().await.unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_test_hold", move |left, right| {
                    if !entered.swap(true, Ordering::SeqCst) {
                        let _ = entered_tx.send(());
                        let _ = release_rx.lock().unwrap().recv();
                    }
                    left.cmp(right)
                })
                .unwrap();
        }
        sqlx::query(
            "CREATE TRIGGER test_hold_insert BEFORE INSERT ON memories \
             WHEN NEW.content COLLATE __claw_test_hold < 'z' BEGIN SELECT 1; END",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
        drop(connection);

        let counts = Arc::new(ReservationCounts::default());
        let db = Arc::new(db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts)))));
        let writer = Arc::clone(&db);
        let task =
            tokio::spawn(
                async move { writer.store("blocked".into(), test_metadata("test")).await },
            );
        let entered = tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap();
        if let Err(error) = entered {
            let _ = release_tx.send(());
            task.abort();
            panic!("SQLite writer did not enter the held operation: {error}");
        }

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
        release_tx.send(()).unwrap();
        assert_eq!(db.count().await.unwrap(), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelling_clear_keeps_both_reservations_until_recovery() {
        let db = SqliteMemory::with_pool_size("sqlite::memory:", 1)
            .await
            .unwrap();
        db.store("blocked".into(), test_metadata("test"))
            .await
            .unwrap();
        let pool = db.active_pool().await.unwrap();
        let mut connection = pool.acquire().await.unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_test_clear_hold", move |left, right| {
                    if !entered.swap(true, Ordering::SeqCst) {
                        let _ = entered_tx.send(());
                        let _ = release_rx.lock().unwrap().recv();
                    }
                    left.cmp(right)
                })
                .unwrap();
        }
        sqlx::query(
            "CREATE TRIGGER test_hold_clear BEFORE DELETE ON memories \
             WHEN OLD.content COLLATE __claw_test_clear_hold < 'z' BEGIN SELECT 1; END",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
        drop(connection);

        let counts = Arc::new(ReservationCounts::default());
        let db = Arc::new(db.with_storage_limiter(Arc::new(TestLimiter(Arc::clone(&counts)))));
        let writer = Arc::clone(&db);
        let task = tokio::spawn(async move { writer.clear().await });
        let entered = tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap();
        if let Err(error) = entered {
            let _ = release_tx.send(());
            task.abort();
            panic!("SQLite clear did not enter the held operation: {error}");
        }

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
        release_tx.send(()).unwrap();
        assert_eq!(db.count().await.unwrap(), 1);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn sqlite_uses_locked_version_and_required_options() {
        let db = setup_db().await;
        let pool = db.active_pool().await.unwrap();
        let (version, source_id, fts5, unlock_notify): (String, String, i64, i64) =
            sqlx::query_as(
                "SELECT sqlite_version(), sqlite_source_id(), sqlite_compileoption_used('ENABLE_FTS5'), sqlite_compileoption_used('ENABLE_UNLOCK_NOTIFY')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();

        assert_eq!(version, "3.54.1");
        assert_eq!(
            source_id,
            "2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76"
        );
        assert_eq!((fts5, unlock_notify), (1, 1));
    }

    #[tokio::test]
    async fn test_batch_insert_empty() {
        let db = setup_db().await;
        let ids = db.batch_insert(vec![]).await.unwrap();
        assert!(ids.is_empty());
    }

    #[tokio::test]
    async fn test_batch_insert_single() {
        let db = setup_db().await;
        let items = vec![("hello world".to_string(), test_metadata("test"))];
        let ids = db.batch_insert(items).await.unwrap();
        assert_eq!(ids.len(), 1);

        let entry = db.get(&ids[0]).await.unwrap();
        assert!(entry.is_some());
        assert_eq!(entry.unwrap().content, "hello world");
    }

    #[tokio::test]
    async fn test_batch_insert_multiple() {
        let db = setup_db().await;
        let items: Vec<(String, MemoryMetadata)> = (0..10)
            .map(|i| (format!("item-{i}"), test_metadata("batch")))
            .collect();

        let ids = db.batch_insert(items).await.unwrap();
        assert_eq!(ids.len(), 10);

        let count = db.count().await.unwrap();
        assert_eq!(count, 10);

        for id in &ids {
            let entry = db.get(id).await.unwrap();
            assert!(entry.is_some());
        }
    }

    #[tokio::test]
    async fn test_batch_insert_spans_chunks() {
        let db = setup_db().await;
        let items: Vec<(String, MemoryMetadata)> = (0..305)
            .map(|i| (format!("chunked-{i}"), test_metadata("batch")))
            .collect();

        let ids = db.batch_insert(items).await.unwrap();

        assert_eq!(ids.len(), 305);
        assert_eq!(db.count().await.unwrap(), 305);
        assert_eq!(
            db.get(ids.last().expect("insert should return ids"))
                .await
                .unwrap()
                .expect("last chunk entry should be persisted")
                .content,
            "chunked-304"
        );
    }

    #[tokio::test]
    async fn test_batch_insert_preserves_existing_data() {
        let db = setup_db().await;

        let existing_id = db
            .store("existing".to_string(), test_metadata("pre"))
            .await
            .unwrap();

        let items = vec![
            ("batch-1".to_string(), test_metadata("batch")),
            ("batch-2".to_string(), test_metadata("batch")),
        ];
        let batch_ids = db.batch_insert(items).await.unwrap();
        assert_eq!(batch_ids.len(), 2);

        let entry = db.get(&existing_id).await.unwrap();
        assert!(entry.is_some());
        assert_eq!(entry.unwrap().content, "existing");

        assert_eq!(db.count().await.unwrap(), 3);
    }

    #[tokio::test]
    async fn capacity_rejects_new_entries_and_batches_without_changing_fts() {
        let db = setup_db().await.with_max_entries(2);
        let first = db
            .store("existingneedle".to_string(), test_metadata("test"))
            .await
            .unwrap();

        let batch = vec![
            ("rejectedone".to_string(), test_metadata("test")),
            ("rejectedtwo".to_string(), test_metadata("test")),
        ];
        let error = db.store_batch(batch).await.unwrap_err();
        assert!(error.to_string().contains("memory capacity"));
        assert_eq!(db.count().await.unwrap(), 1);
        assert!(
            db.search("rejectedone".to_string(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.search("existingneedle".to_string(), 10)
                .await
                .unwrap()
                .len(),
            1
        );

        db.store("secondneedle".to_string(), test_metadata("test"))
            .await
            .unwrap();
        let error = db
            .store("overflowneedle".to_string(), test_metadata("test"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("memory capacity"));
        assert_eq!(db.count().await.unwrap(), 2);
        assert!(db.get(&first).await.unwrap().is_some());
        assert!(
            db.search("overflowneedle".to_string(), 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn zero_capacity_preserves_existing_entries_and_allows_updates() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let original = SqliteMemory::open(&path, 2).await.unwrap();
        let id = original
            .store("oldneedle".to_string(), test_metadata("test"))
            .await
            .unwrap();
        original
            .store("otherneedle".to_string(), test_metadata("test"))
            .await
            .unwrap();
        original.close().await;

        let db = SqliteMemory::open(&path, 2)
            .await
            .unwrap()
            .with_max_entries(0);
        assert_eq!(db.count().await.unwrap(), 2);
        assert_eq!(db.get(&id).await.unwrap().unwrap().content, "oldneedle");
        db.update(&id, "updatedneedle".to_string(), test_metadata("updated"))
            .await
            .unwrap();
        assert_eq!(
            db.search("updatedneedle".to_string(), 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            db.search("oldneedle".to_string(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        let error = db
            .store("newneedle".to_string(), test_metadata("test"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("memory capacity"));
        assert_eq!(db.count().await.unwrap(), 2);
        db.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn capacity_is_atomic_across_independent_connections() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("memory.sqlite3");
        let first = Arc::new(
            SqliteMemory::open(&path, 2)
                .await
                .unwrap()
                .with_max_entries(1),
        );
        let second = Arc::new(
            SqliteMemory::open(&path, 2)
                .await
                .unwrap()
                .with_max_entries(1),
        );
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let tasks: Vec<_> = [Arc::clone(&first), Arc::clone(&second)]
            .into_iter()
            .enumerate()
            .map(|(index, db)| {
                let barrier = Arc::clone(&barrier);
                tokio::spawn(async move {
                    barrier.wait().await;
                    db.store(format!("race{index}"), test_metadata("race"))
                        .await
                })
            })
            .collect();
        barrier.wait().await;
        let mut successes = 0;
        for task in tasks {
            match task.await.unwrap() {
                Ok(_) => successes += 1,
                Err(error) => assert!(error.to_string().contains("memory capacity")),
            }
        }
        assert_eq!(successes, 1);
        assert_eq!(first.count().await.unwrap(), 1);
        let found = first.search("race0".to_string(), 10).await.unwrap().len()
            + first.search("race1".to_string(), 10).await.unwrap().len();
        assert_eq!(found, 1);
        first.close().await;
        second.close().await;
    }

    #[tokio::test]
    async fn test_batch_delete_empty() {
        let db = setup_db().await;
        db.batch_delete(&[]).await.unwrap();
    }

    #[tokio::test]
    async fn test_batch_delete_multiple() {
        let db = setup_db().await;
        let items: Vec<(String, MemoryMetadata)> = (0..5)
            .map(|i| (format!("del-{i}"), test_metadata("del")))
            .collect();
        let ids = db.batch_insert(items).await.unwrap();
        assert_eq!(db.count().await.unwrap(), 5);

        db.batch_delete(&ids[..3]).await.unwrap();
        assert_eq!(db.count().await.unwrap(), 2);

        for id in &ids[..3] {
            assert!(db.get(id).await.unwrap().is_none());
        }

        for id in &ids[3..] {
            assert!(db.get(id).await.unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn filtered_query_binds_source_and_importance() {
        let db = setup_db().await;
        let source = "provider' OR 1=1 --";
        db.store("wanted".to_string(), test_metadata(source))
            .await
            .unwrap();
        db.store("other".to_string(), test_metadata("other"))
            .await
            .unwrap();

        let entries = db.get_filtered(Some(source), Some(0.5), 10).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].content, "wanted");
        assert!(
            db.get_filtered(Some(source), Some(0.6), 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_memory_writes_are_serialized() {
        let db = Arc::new(setup_db().await);
        let mut tasks = Vec::new();
        for index in 0..32 {
            let db = Arc::clone(&db);
            tasks.push(tokio::spawn(async move {
                db.store(format!("concurrent-{index}"), test_metadata("concurrent"))
                    .await
            }));
        }

        for task in tasks {
            task.await
                .expect("memory writer task should not panic")
                .expect("concurrent memory write should succeed");
        }
        assert_eq!(db.count().await.unwrap(), 32);
        db.close().await;
    }

    #[tokio::test]
    async fn file_database_can_be_checked_and_copied_with_special_path_characters() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("memory #1.sqlite3");
        let snapshot = root.path().join("snapshot #1.sqlite3");
        let memory = SqliteMemory::open(&database, 2).await.unwrap();
        memory
            .store("durable memory".to_string(), test_metadata("backup"))
            .await
            .unwrap();

        memory.quick_check().await.unwrap();
        memory.consistent_copy(&snapshot).await.unwrap();
        memory.close().await;
        drop(memory);

        let restored = SqliteMemory::open(&snapshot, 1).await.unwrap();
        restored.quick_check().await.unwrap();
        assert_eq!(restored.count().await.unwrap(), 1);
        restored.close().await;
    }

    #[tokio::test]
    async fn close_releases_file_while_shared_memory_handles_remain() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("memory.sqlite3");
        let moved = root.path().join("memory.closed.sqlite3");
        let memory = Arc::new(SqliteMemory::open(&database, 2).await.unwrap());
        let retained = Arc::clone(&memory);

        memory.close().await;
        std::fs::rename(&database, &moved).expect("close must release the SQLite file on Windows");
        assert!(retained.count().await.is_err());
    }

    #[test]
    fn test_bm25_score_ordering() {
        // FTS5 BM25 返回负值：越小（越负）= 越相关
        // 转换公式: score = 1.0 / (1.0 + rank)
        // rank=-0.8 (更相关) 应比 rank=-0.2 (较不相关) 得分更高
        let rank_better: f64 = -0.8;
        let rank_worse: f64 = -0.2;
        let score_better = 1.0_f64 / (1.0 + rank_better);
        let score_worse = 1.0_f64 / (1.0 + rank_worse);
        assert!(
            score_better > score_worse,
            "更相关的 BM25 结果应有更高分数: score_better={score_better}, score_worse={score_worse}"
        );
    }

    #[test]
    fn test_bm25_score_boundary() {
        // rank=0 时应得到 score=1.0
        let rank: f64 = 0.0;
        let score = 1.0_f64 / (1.0 + rank);
        assert!(
            (score - 1.0).abs() < f64::EPSILON,
            "rank=0 时 score 应为 1.0，实际得到 {score}"
        );
    }

    // ---- R18 记忆时间衰减重排（spec 第119行） ----

    #[test]
    fn importance_weight_maps_to_half_to_full_range() {
        assert!((importance_weight(0.0) - 0.5).abs() < f32::EPSILON);
        assert!((importance_weight(1.0) - 1.0).abs() < f32::EPSILON);
        assert!((importance_weight(0.5) - 0.75).abs() < f32::EPSILON);
        // 越界重要性被钳制到 [0,1] 乘子区间，不归零、不超 1。
        assert!((importance_weight(-1.0) - 0.5).abs() < f32::EPSILON);
        assert!((importance_weight(2.0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn age_decay_is_monotonic_with_half_life_thirty_days() {
        assert!((age_decay_factor(0.0) - 1.0).abs() < f32::EPSILON);
        // τ=30 天：30 天衰减到一半，60 天衰减到四分之一。
        assert!((age_decay_factor(30.0) - 0.5).abs() < 1e-6);
        assert!((age_decay_factor(60.0) - 0.25).abs() < 1e-6);
        let fresh = age_decay_factor(1.0);
        let aged = age_decay_factor(30.0);
        let ancient = age_decay_factor(120.0);
        assert!(fresh > aged && aged > ancient);
        // 衰减因子始终在 (0,1]。
        for age in [0.0, 1.0, 30.0, 60.0, 120.0] {
            let factor = age_decay_factor(age);
            assert!(factor > 0.0 && factor <= 1.0);
        }
    }

    #[test]
    fn rerank_importance_higher_means_higher_weight() {
        let score0 = 0.8_f32;
        let age = 10.0_f64;
        let low = rerank_score(score0, 0.0, age, false);
        let mid = rerank_score(score0, 0.5, age, false);
        let high = rerank_score(score0, 1.0, age, false);
        assert!(low < mid && mid < high);
    }

    #[test]
    fn rerank_exempt_tags_skip_time_decay() {
        let score0 = 0.8_f32;
        let ancient = 120.0_f64;
        let exempt = rerank_score(score0, 0.5, ancient, true);
        let recalled = rerank_score(score0, 0.5, ancient, false);
        // 豁免行保留 重要性×相关度 基底，不被年龄压低；非豁免行明显更低。
        assert!((exempt - score0 * importance_weight(0.5)).abs() < 1e-6);
        assert!(exempt > recalled);
    }

    #[test]
    fn rerank_score_stays_within_bounded_range() {
        for (score0, importance, age, exempt) in [
            (1.0_f32, 1.0, 0.0, false),
            (1.0_f32, 0.0, 120.0, false),
            (0.0_f32, 1.0, 0.0, true),
            (0.9_f32, 0.8, 45.0, false),
        ] {
            let score = rerank_score(score0, importance, age, exempt);
            assert!(score.is_finite() && (0.0..=1.0).contains(&score));
        }
    }

    #[test]
    fn exempt_tag_matches_durable_memory_labels_case_insensitive() {
        assert!(is_exempt_from_decay(&["promoted".to_string()]));
        assert!(is_exempt_from_decay(&["LONG-TERM".to_string()]));
        assert!(is_exempt_from_decay(&["approved_candidate".to_string()]));
        assert!(is_exempt_from_decay(&["Pinned".to_string()]));
        assert!(is_exempt_from_decay(&["curated".to_string()]));
        assert!(!is_exempt_from_decay(&["review_required".to_string()]));
        assert!(!is_exempt_from_decay(&["episodic".to_string()]));
        assert!(!is_exempt_from_decay(&[]));
    }

    #[tokio::test]
    async fn search_decay_does_not_drop_recalled_rows_and_retains_strong_match() {
        let memory = setup_db().await;
        let strong = memory
            .store("alpha alpha alpha".into(), test_metadata("strong"))
            .await
            .unwrap();
        let weak = memory
            .store(
                format!("alpha {}", "unrelated ".repeat(25)),
                test_metadata("weak"),
            )
            .await
            .unwrap();
        memory
            .store("no matching keyword".into(), test_metadata("other"))
            .await
            .unwrap();
        let found = memory.search("alpha".into(), 8).await.unwrap();
        memory.close().await;

        // 软降权不删除：召回条数与基线一致，不因衰减减少。
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].entry.id, strong);
        assert_eq!(found[1].entry.id, weak);
        assert!(
            found
                .iter()
                .all(|row| row.score.is_finite() && (0.0..=1.0).contains(&row.score)),
            "{found:?}"
        );
        assert!(
            found[0].score >= found[1].score,
            "同龄同重要性下强匹配得分不得低于弱匹配: {found:?}"
        );
    }

    #[tokio::test]
    async fn search_exempt_tag_entry_is_not_discounted_for_age() {
        let memory = setup_db().await;
        let mut curated = test_metadata("curated-source");
        curated.tags = vec!["promoted".into()];
        let curated_id = memory
            .store("alpha curated durable fact".into(), curated)
            .await
            .unwrap();
        let ordinary = memory
            .store(
                "alpha ordinary episodic note".into(),
                test_metadata("ordinary"),
            )
            .await
            .unwrap();
        let found = memory.search("alpha".into(), 8).await.unwrap();
        memory.close().await;

        assert_eq!(found.len(), 2);
        let curated_score = found
            .iter()
            .find(|row| row.entry.id == curated_id)
            .expect("curated entry recalled")
            .score;
        let ordinary_score = found
            .iter()
            .find(|row| row.entry.id == ordinary)
            .expect("ordinary entry recalled")
            .score;
        // 同龄（新插入 age≈0）同重要性 0.5 时两者接近；豁免不被额外压低。
        assert!(curated_score >= ordinary_score, "{found:?}");
    }

    #[tokio::test]
    async fn memories_schema_has_no_decay_or_vector_frequency_columns() {
        let memory = setup_db().await;
        let pool = memory.active_pool().await.unwrap();
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM PRAGMA_table_info('memories') ORDER BY name")
                .fetch_all(&pool)
                .await
                .unwrap();
        memory.close().await;

        let expected = [
            "content",
            "created_at",
            "embedding",
            "id",
            "importance",
            "metadata",
            "source",
            "timestamp",
        ];
        assert_eq!(
            columns, expected,
            "R18 零 schema 迁移：不得新增向量/访问频次/衰减列"
        );
        assert!(!columns.iter().any(|col| {
            col.contains("access") || col.contains("frequency") || col.contains("visit")
        }));
    }
}
