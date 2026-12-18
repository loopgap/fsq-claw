//! Cross-process accounting for controlled storage writes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use claw_api::ClawError;
use claw_api::budget::StorageLimits;
use claw_api::storage_budget::{
    RequestWalTail, RequestWalTailAllocation, RequestWalTailOutcome, RequestWalTailStatus,
    StorageClass, StorageDemand, StorageLimiter, StorageReservation, WalAllocation,
    WalAllocationReceipt, WalDatabase, WalWriteScope,
};
use serde::{Deserialize, Serialize};

const MAX_LEDGER_BYTES: u64 = 256 * 1024;
const MAX_RESERVATIONS: usize = 64;
const MAX_SCANNED_FILES: usize = 4096;
const MAX_SCANNED_DIRECTORIES: usize = 256;
/// The shared request-tail cap covers the worst-case settlement margin of
/// every concurrently admitted run: `max_concurrent_runs` (default 8) times
/// the per-database single-transaction growth allowance (2 MiB x 2
/// databases). The effective limit is capped by `wal_reserve_bytes`, so
/// fixtures with a smaller WAL reserve keep their original behavior.
const SHARED_REQUEST_TAIL_BYTES: u64 = 32 * 1024 * 1024;

#[cfg(test)]
const LEDGER_KILL_ROOT: &str = "FSQ_TEST_LEDGER_PUBLISH_ROOT";
#[cfg(test)]
const LEDGER_KILL_STAGE: &str = "FSQ_TEST_LEDGER_PUBLISH_STAGE";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StorageLayout {
    root: PathBuf,
    memory: PathBuf,
    graph: PathBuf,
    memory_backups: PathBuf,
    graph_backups: PathBuf,
    logs: PathBuf,
    limits: StorageLimits,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    version: u32,
    layout: StorageLayout,
    reservations: BTreeMap<String, Vec<StorageDemand>>,
    #[serde(default)]
    request_tails: BTreeMap<String, TailRecord>,
    /// Settled terminal requests keep a main-database growth commitment per
    /// database ("memory"/"graph") until a measured checkpoint realizes it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_main_growth: BTreeMap<String, u64>,
    /// Measured main-database size when the commitment was (last) recorded;
    /// growth above the baseline realizes the commitment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    main_growth_baseline: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    wal_issued: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    request_wal_owners: BTreeMap<String, String>,
}

/// How a settled terminal request's tail record retires.
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum TerminalTailRetirement {
    /// Completed requests keep the small acknowledgment reserve until the
    /// acknowledgment flow releases the record.
    AckPending,
    /// Failed and cancelled requests never reach the acknowledgment flow:
    /// the record retires as soon as its last in-flight write settles, so
    /// the shared request-tail budget returns to its baseline.
    Release,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TailRecord {
    remaining: RequestWalTail,
    in_flight: BTreeMap<String, TailSlice>,
    /// The request has settled into a terminal lifecycle state, so its big
    /// tail margin was already released back to the shared budget. Later
    /// writes for the trace still recharge and spend the margin while they
    /// run, but every settlement re-applies the post-terminal shrink below;
    /// without it a cancelled or failed run would strand its full margin in
    /// the ledger until an acknowledgment that never comes. A `Release`
    /// retirement additionally removes the record once its last in-flight
    /// write has settled (the 2026-11-17 storage-accumulation matrix
    /// failure: one cancelled run re-stranded ~2 MiB per terminal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    terminal: Option<TerminalTailRetirement>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TailSlice {
    tail: RequestWalTail,
    demands: Vec<StorageDemand>,
    #[serde(default)]
    initial: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    receipt_required: bool,
}

/// A single persistent reservation ledger and lock per canonical data root.
#[derive(Clone)]
pub(crate) struct StorageBudget {
    layout: StorageLayout,
    writers: Arc<File>,
    accounting: Arc<Mutex<()>>,
    recoverable: Arc<Mutex<BTreeMap<String, RecoveryEntry>>>,
    #[cfg(test)]
    scan_remove_after_enumeration: Arc<Mutex<Option<PathBuf>>>,
    #[cfg(test)]
    wal_write_after_publish: Arc<Mutex<Option<WalWritePublishBarrier>>>,
    #[cfg(test)]
    ledger_io_fail_once: Arc<Mutex<Option<&'static str>>>,
    #[cfg(test)]
    ledger_after_rename: Arc<Mutex<Option<WalWritePublishBarrier>>>,
}

/// Current observed file sizes and outstanding durable reservations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageStatus {
    pub memory_database_bytes: u64,
    pub graph_database_bytes: u64,
    pub media_file_bytes: u64,
    pub memory_wal_bytes: u64,
    pub graph_wal_bytes: u64,
    pub backup_temp_bytes: u64,
    pub logs_bytes: u64,
    pub unknown_bytes: u64,
    pub reserved_bytes: u64,
    pub reservations: usize,
    /// Record categories and settlement states from the same ledger read.
    /// Missing in older diagnostic records; absence does not mean zero usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_records: Option<StorageRecordCounts>,
}

/// Bounded ledger occupancy. The first three categories sum to `reservations`;
/// WAL and terminal counts describe subsets, not additional capacity usage.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageRecordCounts {
    pub ordinary_reservations: usize,
    pub request_tails: usize,
    pub in_flight_allocations: usize,
    /// Ordinary VFS writes whose reservation has not settled its receipt.
    pub ordinary_wal_writes: usize,
    /// Tail allocations issued to the VFS and awaiting receipt settlement.
    pub allocation_wal_writes: usize,
    pub ack_pending_tails: usize,
    pub release_pending_tails: usize,
    pub capacity: usize,
}

struct Reservation {
    budget: Arc<StorageBudget>,
    kind: ReservationKind,
    finished: bool,
    wal_expected: Option<WalExpected>,
    ready_allocation: Option<WalAllocation>,
    settlement: Option<Arc<SettlementAttempt>>,
}

struct SettlementAttempt {
    outcome: RequestWalTailOutcome,
    measured_wal_growth: Option<u64>,
    // Shared with detached workers, so cancelling an await cannot lose publication.
    published: AtomicBool,
}

struct RecoveryEntry {
    trace_id: String,
    settlement: Option<Arc<SettlementAttempt>>,
}

#[cfg(test)]
struct WalWritePublishBarrier {
    published: std::sync::mpsc::Sender<()>,
    resume: std::sync::mpsc::Receiver<()>,
}

struct WalExpected {
    id: String,
    database: WalDatabase,
    bytes: u64,
}

#[derive(Clone)]
enum ReservationKind {
    Ordinary(String),
    Tail {
        trace_id: String,
        allocation_id: String,
    },
}

impl StorageBudget {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        root: &Path,
        memory: &Path,
        graph: &Path,
        memory_backups: &Path,
        graph_backups: &Path,
        logs: &Path,
        limits: StorageLimits,
    ) -> Result<Arc<Self>, ClawError> {
        limits.validate().map_err(ClawError::Config)?;
        let layout = StorageLayout {
            root: canonical_directory(root)?,
            memory: canonical_database(memory)?,
            graph: canonical_database(graph)?,
            memory_backups: canonical_directory(memory_backups)?,
            graph_backups: canonical_directory(graph_backups)?,
            logs: canonical_directory(logs)?,
            limits,
        };
        if layout.memory == layout.graph
            || layout.memory_backups == layout.graph_backups
            || layout.memory.starts_with(&layout.memory_backups)
            || layout.memory.starts_with(&layout.graph_backups)
            || layout.graph.starts_with(&layout.memory_backups)
            || layout.graph.starts_with(&layout.graph_backups)
            || layout.logs.starts_with(&layout.memory_backups)
            || layout.logs.starts_with(&layout.graph_backups)
            || layout.memory_backups.starts_with(&layout.logs)
            || layout.graph_backups.starts_with(&layout.logs)
        {
            return Err(ClawError::Config(
                "storage accounting paths overlap".to_string(),
            ));
        }
        let lock_path = layout.root.join(".claw-storage-writers.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| ClawError::Io(format!("open storage writer lock: {error}")))?;
        let exclusive = match file.try_lock() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(error)) => {
                return Err(ClawError::Io(format!("lock storage writers: {error}")));
            }
        };
        let budget = Self {
            layout,
            writers: Arc::new(file),
            accounting: Arc::new(Mutex::new(())),
            recoverable: Arc::new(Mutex::new(BTreeMap::new())),
            #[cfg(test)]
            scan_remove_after_enumeration: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            wal_write_after_publish: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            ledger_io_fail_once: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            ledger_after_rename: Arc::new(Mutex::new(None)),
        };
        if exclusive {
            let _ledger_guard = budget.lock()?;
            let mut ledger = budget.read_ledger()?;
            if ledger.version != 3 {
                return Err(ClawError::Config(
                    "storage ledger requires the explicit offline format migration".into(),
                ));
            }
            // Exclusive writer ownership proves local backup workers have exited.
            // Keep request/WAL receipts and account partial files by their actual size.
            let ordinary_before = ledger.reservations.len();
            ledger.reservations.retain(|id, demands| {
                !matches!(demands.as_slice(), [StorageDemand {
                    class: StorageClass::BackupsAndTemporary, bytes,
                }] if *bytes > 0)
                    || ledger.wal_issued.contains(id)
                    || ledger.request_wal_owners.contains_key(id)
            });
            if ledger.reservations.len() != ordinary_before {
                budget.write_ledger(&ledger)?;
            }
            let mut recoverable = budget.recoverable.lock().map_err(|_| {
                ClawError::Execution("storage recovery lock is poisoned".to_string())
            })?;
            for (trace_id, tail) in &ledger.request_tails {
                for id in tail.in_flight.keys() {
                    recoverable.insert(
                        id.clone(),
                        RecoveryEntry {
                            trace_id: trace_id.clone(),
                            settlement: None,
                        },
                    );
                }
            }
            drop(recoverable);
            File::unlock(&budget.writers)
                .map_err(|error| ClawError::Io(format!("release storage writer lock: {error}")))?;
        } else {
            let _ledger_guard = budget.lock()?;
            if budget.read_ledger()?.version != 3 {
                return Err(ClawError::Busy {
                    scope: "storage_ledger_migration".to_string(),
                    limit: 1,
                    active: 1,
                });
            }
        }
        match budget.writers.try_lock_shared() {
            Ok(()) => Ok(Arc::new(budget)),
            Err(TryLockError::WouldBlock) => Err(ClawError::Busy {
                scope: "storage_writers".to_string(),
                limit: 1,
                active: 1,
            }),
            Err(TryLockError::Error(error)) => {
                Err(ClawError::Io(format!("share storage writer lock: {error}")))
            }
        }
    }

    pub(crate) async fn status(&self) -> Result<StorageStatus, ClawError> {
        let budget = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = budget.lock()?;
            let ledger = budget.read_current_ledger()?;
            let usage = budget.measure()?;
            let (reserved, _) = ledger_usage(Usage::default(), &ledger)?;
            let reserved_bytes = reserved.total()?;
            Ok(StorageStatus {
                memory_database_bytes: usage.classes[0],
                graph_database_bytes: usage.classes[1],
                media_file_bytes: usage.classes[6],
                memory_wal_bytes: usage.classes[2],
                graph_wal_bytes: usage.classes[3],
                backup_temp_bytes: usage.classes[4],
                logs_bytes: usage.classes[5],
                unknown_bytes: usage.unknown,
                reserved_bytes,
                reservations: ledger_entries(&ledger),
                reservation_records: Some(StorageRecordCounts {
                    ordinary_reservations: ledger.reservations.len(),
                    request_tails: ledger.request_tails.len(),
                    in_flight_allocations: ledger
                        .request_tails
                        .values()
                        .map(|record| record.in_flight.len())
                        .sum(),
                    ordinary_wal_writes: ledger.wal_issued.len(),
                    allocation_wal_writes: ledger
                        .request_tails
                        .values()
                        .flat_map(|record| record.in_flight.values())
                        .filter(|allocation| allocation.receipt_required)
                        .count(),
                    ack_pending_tails: ledger
                        .request_tails
                        .values()
                        .filter(|record| {
                            record.terminal == Some(TerminalTailRetirement::AckPending)
                        })
                        .count(),
                    release_pending_tails: ledger
                        .request_tails
                        .values()
                        .filter(|record| record.terminal == Some(TerminalTailRetirement::Release))
                        .count(),
                    capacity: MAX_RESERVATIONS,
                }),
            })
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage status worker failed: {error}")))?
    }

    /// Reconcile a maintenance checkpoint against actual files and the existing database envelope.
    pub(crate) async fn reconcile_checkpoint_capacity(&self) -> Result<(), ClawError> {
        let budget = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = budget.lock()?;
            let mut ledger = budget.read_current_ledger()?;
            let pending_before = ledger.pending_main_growth.clone();
            let baseline_before = ledger.main_growth_baseline.clone();
            let actual = budget.realize_main_growth(&mut ledger)?;
            let (usage, active) = ledger_usage(actual, &ledger)?;
            budget.check_capacity(actual, usage, usage, active, &[])?;
            if ledger.pending_main_growth != pending_before
                || ledger.main_growth_baseline != baseline_before
            {
                budget.write_ledger(&ledger)
            } else {
                Ok(())
            }
        })
        .await
        .map_err(|error| ClawError::Io(format!("checkpoint accounting worker failed: {error}")))?
    }

    #[cfg(test)]
    pub(crate) fn accounting_mutex_for_test(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.accounting)
    }

    // Tuple order releases the OS lock before another local writer can enter.
    fn lock(&self) -> Result<(File, MutexGuard<'_, ()>), ClawError> {
        let local = self
            .accounting
            .lock()
            .map_err(|_| ClawError::Execution("storage accounting lock is poisoned".to_string()))?;
        let path = self.layout.root.join(".claw-storage.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                ClawError::Io(format!("open storage lock {}: {error}", path.display()))
            })?;
        let busy = || ClawError::Busy {
            scope: "storage_accounting".to_string(),
            limit: 1,
            active: 1,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok((file, local));
                }
                Err(TryLockError::WouldBlock) => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(busy());
                    }
                    std::thread::sleep(remaining.min(std::time::Duration::from_millis(1)));
                    if std::time::Instant::now() >= deadline {
                        return Err(busy());
                    }
                }
                Err(TryLockError::Error(error)) => {
                    return Err(ClawError::Io(format!("lock storage accounting: {error}")));
                }
            }
        }
    }

    fn read_ledger(&self) -> Result<Ledger, ClawError> {
        let ledger = decode_storage_ledger(&self.layout)?;
        if ledger.layout != self.layout {
            return Err(ClawError::Config(
                "storage ledger does not match this data layout".into(),
            ));
        }
        Ok(ledger)
    }

    fn read_current_ledger(&self) -> Result<Ledger, ClawError> {
        let ledger = self.read_ledger()?;
        if ledger.version != 3 {
            return Err(ClawError::Config(
                "storage ledger requires exclusive migration".to_string(),
            ));
        }
        Ok(ledger)
    }

    fn write_ledger(&self, ledger: &Ledger) -> Result<(), ClawError> {
        self.write_ledger_with_settlement(ledger, None)
    }

    fn write_ledger_with_settlement(
        &self,
        ledger: &Ledger,
        settlement: Option<&SettlementAttempt>,
    ) -> Result<(), ClawError> {
        let bytes = serde_json::to_vec(ledger)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_LEDGER_BYTES {
            return Err(ClawError::ResourceLimit(
                "storage ledger exceeds 256 KiB".to_string(),
            ));
        }
        let path = self.layout.root.join(".claw-storage-ledger.json");
        let temporary = self
            .layout
            .root
            .join(format!(".claw-storage-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| ClawError::Io(format!("create storage ledger: {error}")))?;
        file.write_all(&bytes)
            .and_then(|()| {
                #[cfg(test)]
                self.fail_ledger_io_once("file-sync")?;
                file.sync_all()
            })
            .map_err(|error| ClawError::Io(format!("sync storage ledger: {error}")))?;
        drop(file);
        #[cfg(test)]
        self.pause_ledger_publication("before-rename")?;
        #[cfg(test)]
        self.fail_ledger_io_once("rename")
            .map_err(|error| ClawError::Io(format!("publish storage ledger: {error}")))?;
        fs::rename(&temporary, &path)
            .map_err(|error| ClawError::Io(format!("publish storage ledger: {error}")))?;
        if let Some(settlement) = settlement {
            settlement.published.store(true, Ordering::Release);
        }
        #[cfg(test)]
        {
            let barrier = self.ledger_after_rename.lock().unwrap().take();
            if let Some(barrier) = barrier {
                barrier.published.send(()).unwrap();
                barrier.resume.recv().unwrap();
            }
        }
        #[cfg(test)]
        self.pause_ledger_publication("after-rename")?;
        self.sync_ledger_directory()
    }

    fn sync_ledger_directory(&self) -> Result<(), ClawError> {
        #[cfg(unix)]
        File::open(&self.layout.root)
            .and_then(|directory| {
                #[cfg(test)]
                self.fail_ledger_io_once("directory-sync")?;
                directory.sync_all()
            })
            .map_err(|error| ClawError::Io(format!("sync storage directory: {error}")))?;
        Ok(())
    }

    #[cfg(test)]
    fn fail_ledger_io_once(&self, stage: &str) -> std::io::Result<()> {
        let mut failure = self
            .ledger_io_fail_once
            .lock()
            .map_err(|_| std::io::Error::other("ledger IO fault lock poisoned"))?;
        if *failure == Some(stage) {
            *failure = None;
            return Err(std::io::Error::other(format!(
                "injected ledger {stage} failure"
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    fn pause_ledger_publication(&self, stage: &str) -> Result<(), ClawError> {
        let Some(root) = std::env::var_os(LEDGER_KILL_ROOT) else {
            return Ok(());
        };
        if Path::new(&root) != self.layout.root
            || std::env::var(LEDGER_KILL_STAGE).as_deref() != Ok(stage)
        {
            return Ok(());
        }
        fs::write(self.layout.root.join("ledger-publish.marker"), stage)
            .map_err(|error| ClawError::Io(format!("write ledger kill marker: {error}")))?;
        // Only the isolated child waits here; it must be killed before any receipt is returned.
        std::thread::sleep(std::time::Duration::from_secs(20));
        Err(ClawError::Io(
            "ledger publication kill boundary expired".into(),
        ))
    }

    fn check_capacity(
        &self,
        actual: Usage,
        with_reserved: Usage,
        usage: Usage,
        active: Usage,
        demands: &[StorageDemand],
    ) -> Result<(), ClawError> {
        let limits = &self.layout.limits;
        let wal_hard = limits
            .wal_soft_bytes
            .checked_add(limits.wal_reserve_bytes)
            .ok_or_else(|| ClawError::ResourceLimit("WAL limit overflow".to_string()))?;
        let class_limits = [
            limits.memory_db_bytes,
            limits.graph_db_bytes,
            wal_hard,
            wal_hard,
            limits.backup_temp_bytes,
            limits.logs_bytes,
            limits.graph_db_bytes / 4,
        ];
        let total_wal = usage.classes[2]
            .checked_add(usage.classes[3])
            .ok_or_else(|| ClawError::ResourceLimit("WAL usage overflow".to_string()))?;
        let ordinary_wal = demands.iter().any(|demand| {
            matches!(
                demand.class,
                StorageClass::MemoryWal | StorageClass::GraphWal
            )
        });
        let exceeded_class = usage
            .classes
            .iter()
            .zip(class_limits)
            .position(|(used, limit)| *used > limit);
        let exceeded = if let Some(index) = exceeded_class {
            let names = [
                "memory_database",
                "graph_database",
                "memory_wal",
                "graph_wal",
                "backups_and_temporary",
                "logs_and_audit",
                "media_files",
            ];
            Some((
                names[index],
                actual.classes[index],
                with_reserved.classes[index],
                usage.classes[index],
                class_limits[index],
            ))
        } else if usage.classes[1]
            .checked_add(usage.classes[6])
            .is_none_or(|bytes| bytes > limits.graph_db_bytes)
        {
            Some((
                "graph_database_and_media",
                actual.classes[1].saturating_add(actual.classes[6]),
                with_reserved.classes[1].saturating_add(with_reserved.classes[6]),
                usage.classes[1].saturating_add(usage.classes[6]),
                limits.graph_db_bytes,
            ))
        } else if total_wal > wal_hard || (ordinary_wal && total_wal > limits.wal_soft_bytes) {
            let (dimension, limit) = if total_wal > wal_hard {
                ("wal_hard", wal_hard)
            } else {
                ("wal_soft", limits.wal_soft_bytes)
            };
            Some((
                dimension,
                actual.classes[2] + actual.classes[3],
                with_reserved.classes[2] + with_reserved.classes[3],
                total_wal,
                limit,
            ))
        } else if (2..=3).any(|index| usage.classes[index] > limits.wal_per_database_hard_bytes) {
            let index = if usage.classes[2] > limits.wal_per_database_hard_bytes {
                2
            } else {
                3
            };
            Some((
                if index == 2 {
                    "memory_wal_hard"
                } else {
                    "graph_wal_hard"
                },
                actual.classes[index],
                with_reserved.classes[index],
                usage.classes[index],
                limits.wal_per_database_hard_bytes,
            ))
        } else if demands.iter().any(|demand| {
            matches!(demand.class, StorageClass::MemoryWal)
                && active.classes[2] > limits.wal_per_database_soft_bytes
        }) {
            Some((
                "memory_wal_soft",
                actual.classes[2],
                with_reserved.classes[2],
                usage.classes[2],
                limits.wal_per_database_soft_bytes,
            ))
        } else if demands.iter().any(|demand| {
            matches!(demand.class, StorageClass::GraphWal)
                && active.classes[3] > limits.wal_per_database_soft_bytes
        }) {
            Some((
                "graph_wal_soft",
                actual.classes[3],
                with_reserved.classes[3],
                usage.classes[3],
                limits.wal_per_database_soft_bytes,
            ))
        } else {
            let usage_total = usage.total()?;
            let limit = limits
                .volume_bytes
                .checked_sub(limits.reserve_bytes)
                .ok_or_else(|| {
                    ClawError::ResourceLimit("storage accounting overflow".to_string())
                })?;
            if usage_total > limit {
                Some((
                    "volume",
                    actual.total()?,
                    with_reserved.total()?,
                    usage_total,
                    limit,
                ))
            } else {
                // WAL frames may be copied into the main database after the write
                // reservation settles. Keep room up to the existing database
                // limit whenever that database has actual or reserved WAL.
                let mut database_headroom = 0_u64;
                for (database, wal, database_limit) in [
                    (0, 2, limits.memory_db_bytes),
                    (1, 3, limits.graph_db_bytes),
                ] {
                    if usage.classes[wal] != 0 {
                        // The class-limit checks above already established that
                        // actual bytes plus all reservations fit this limit.
                        let remaining = database_limit
                            .checked_sub(usage.classes[database])
                            .ok_or_else(|| {
                                ClawError::ResourceLimit("storage accounting overflow".to_string())
                            })?;
                        database_headroom =
                            database_headroom.checked_add(remaining).ok_or_else(|| {
                                ClawError::ResourceLimit("storage accounting overflow".to_string())
                            })?;
                    }
                }
                let projected = usage_total.checked_add(database_headroom).ok_or_else(|| {
                    ClawError::ResourceLimit("storage accounting overflow".to_string())
                })?;
                if projected > limit {
                    let used = actual.total()?;
                    let with_reserved = with_reserved.total()?;
                    return Err(ClawError::ResourceLimit(format!(
                        "storage reservation exceeds the configured budget: dimension=volume used_bytes={used} reserved_bytes={} requested_bytes={} limit_bytes={limit} database_headroom_bytes={database_headroom} projected_bytes={projected}",
                        with_reserved.saturating_sub(used),
                        usage_total.saturating_sub(with_reserved),
                    )));
                }
                None
            }
        };
        if let Some((dimension, used, reserved, projected, limit)) = exceeded {
            return Err(ClawError::ResourceLimit(format!(
                "storage reservation exceeds the configured budget: dimension={dimension} used_bytes={used} reserved_bytes={} requested_bytes={} limit_bytes={limit}",
                reserved.saturating_sub(used),
                projected.saturating_sub(reserved),
            )));
        }
        Ok(())
    }

    fn check_request_tail_growth(&self, before: u64, ledger: &Ledger) -> Result<(), ClawError> {
        let after = request_tail_committed_bytes(ledger)?;
        let limit = SHARED_REQUEST_TAIL_BYTES.min(self.layout.limits.wal_reserve_bytes);
        // Existing over-limit records remain intact. Transferring or reducing
        // their already reserved tail is allowed; only new commitment fails.
        if after > limit && after > before {
            return Err(ClawError::ResourceLimit(format!(
                "request tail exceeds the shared budget: dimension=request_tail_shared reserved_bytes={before} requested_bytes={} limit_bytes={limit}",
                after - before,
            )));
        }
        Ok(())
    }

    fn reserve_sync(
        &self,
        demands: &[StorageDemand],
        request_trace_id: Option<&str>,
    ) -> Result<String, ClawError> {
        validate_storage_reservation(demands, request_trace_id)?;
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let result = self.reserve_in_ledger(&mut ledger, demands, request_trace_id)?;
        self.write_ledger(&ledger)?;
        Ok(result)
    }

    fn reserve_in_ledger(
        &self,
        ledger: &mut Ledger,
        demands: &[StorageDemand],
        request_trace_id: Option<&str>,
    ) -> Result<String, ClawError> {
        let request_owner = match request_trace_id {
            Some(trace_id) => Some(
                ledger
                    .request_tails
                    .get_key_value(trace_id)
                    .map(|(owner, _)| owner.clone())
                    .ok_or_else(|| {
                        ClawError::ResourceLimit(
                            "original request WAL owner unavailable".to_string(),
                        )
                    })?,
            ),
            None => None,
        };
        ensure_capacity(ledger, 1)?;
        let actual = self.realize_main_growth(ledger)?;
        let (with_reserved, _) = ledger_usage(actual, ledger)?;
        let id = uuid::Uuid::new_v4().to_string();
        ledger.reservations.insert(id.clone(), demands.to_vec());
        if let Some(owner) = request_owner {
            ledger.request_wal_owners.insert(id.clone(), owner);
        }
        let (usage, active) = ledger_usage(actual, ledger)?;
        self.check_capacity(actual, with_reserved, usage, active, demands)?;
        Ok(id)
    }

    fn issue_wal_allocation_sync(
        &self,
        kind: &ReservationKind,
    ) -> Result<WalAllocation, ClawError> {
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let allocation = self.prepare_wal_allocation(&mut ledger, kind)?;
        self.write_ledger(&ledger)?;
        Ok(allocation)
    }

    fn prepare_wal_allocation(
        &self,
        ledger: &mut Ledger,
        kind: &ReservationKind,
    ) -> Result<WalAllocation, ClawError> {
        let (id, database, bytes, request_trace_id) = match kind {
            ReservationKind::Ordinary(id) => {
                if ledger.wal_issued.contains(id) {
                    return Err(ClawError::Execution(
                        "WAL allocation already issued".to_string(),
                    ));
                }
                let demands = ledger
                    .reservations
                    .get(id)
                    .ok_or_else(|| ClawError::NotFound("storage reservation".to_string()))?;
                let (database, bytes) = wal_from_demands(demands)?;
                (
                    id.clone(),
                    database,
                    bytes,
                    ledger.request_wal_owners.get(id).cloned(),
                )
            }
            ReservationKind::Tail {
                trace_id,
                allocation_id,
            } => {
                let (owner, record) = ledger
                    .request_tails
                    .get_key_value(trace_id)
                    .ok_or_else(|| ClawError::NotFound("request tail allocation".to_string()))?;
                let slice = record
                    .in_flight
                    .get(allocation_id)
                    .ok_or_else(|| ClawError::NotFound("request tail allocation".to_string()))?;
                if slice.receipt_required {
                    return Err(ClawError::Execution(
                        "WAL allocation already issued".to_string(),
                    ));
                }
                let (database, bytes) = if slice.initial {
                    wal_from_demands(&slice.demands)?
                } else {
                    wal_from_tail(slice.tail)?
                };
                (allocation_id.clone(), database, bytes, Some(owner.clone()))
            }
        };
        let allocation = if let Some(trace_id) = request_trace_id {
            WalAllocation::from_persisted_request(
                id.clone(),
                database,
                bytes,
                self.layout.limits.wal_transaction_growth_bytes,
                trace_id,
            )?
        } else {
            WalAllocation::from_persisted(
                id.clone(),
                database,
                bytes,
                self.layout.limits.wal_transaction_growth_bytes,
            )?
        };
        match kind {
            ReservationKind::Ordinary(_) => {
                ledger.wal_issued.insert(id);
            }
            ReservationKind::Tail {
                trace_id,
                allocation_id,
            } => {
                let slice = ledger
                    .request_tails
                    .get_mut(trace_id)
                    .and_then(|record| record.in_flight.get_mut(allocation_id))
                    .ok_or_else(|| ClawError::NotFound("request tail allocation".to_string()))?;
                slice.receipt_required = true;
            }
        }
        Ok(allocation)
    }

    fn reserve_wal_write_sync(
        &self,
        scope: WalWriteScope,
        demands: &[StorageDemand],
    ) -> Result<Reservation, ClawError> {
        match &scope {
            WalWriteScope::Independent => validate_storage_reservation(demands, None)?,
            WalWriteScope::Request { trace_id } => {
                validate_storage_reservation(demands, Some(trace_id))?
            }
            WalWriteScope::InitialRequest { trace_id, tail } => {
                validate_initial_tail(trace_id, *tail, Some(demands))?
            }
        }
        wal_from_demands(demands)?;
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let kind = match scope {
            WalWriteScope::Independent => {
                ReservationKind::Ordinary(self.reserve_in_ledger(&mut ledger, demands, None)?)
            }
            WalWriteScope::Request { trace_id } => ReservationKind::Ordinary(
                self.reserve_in_ledger(&mut ledger, demands, Some(&trace_id))?,
            ),
            WalWriteScope::InitialRequest { trace_id, tail } => {
                let allocation_id = self
                    .reserve_tail_in_ledger(&mut ledger, &trace_id, tail, Some(demands))?
                    .ok_or_else(|| {
                        ClawError::Execution("initial storage allocation is missing".to_string())
                    })?;
                ReservationKind::Tail {
                    trace_id,
                    allocation_id,
                }
            }
        };
        let allocation = self.prepare_wal_allocation(&mut ledger, &kind)?;
        self.write_ledger(&ledger)?;
        #[cfg(test)]
        self.wait_after_wal_publish();
        Ok(Reservation {
            budget: Arc::new(self.clone()),
            kind,
            finished: false,
            wal_expected: None,
            ready_allocation: Some(allocation),
            settlement: None,
        })
    }

    fn replenish_request_tail_and_wal_sync(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Option<Reservation>, ClawError> {
        validate_tail_consumption(trace_id, tail, demands)?;
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let Some(allocation_id) =
            self.consume_tail_in_ledger(&mut ledger, trace_id, tail, None, demands)?
        else {
            return Ok(None);
        };
        let kind = ReservationKind::Tail {
            trace_id: trace_id.to_string(),
            allocation_id,
        };
        let allocation = self.prepare_wal_allocation(&mut ledger, &kind)?;
        self.write_ledger(&ledger)?;
        #[cfg(test)]
        self.wait_after_wal_publish();
        Ok(Some(Reservation {
            budget: Arc::new(self.clone()),
            kind,
            finished: false,
            wal_expected: None,
            ready_allocation: Some(allocation),
            settlement: None,
        }))
    }

    #[cfg(test)]
    fn wait_after_wal_publish(&self) {
        let barrier = self.wal_write_after_publish.lock().unwrap().take();
        if let Some(barrier) = barrier {
            barrier.published.send(()).unwrap();
            barrier.resume.recv().unwrap();
        }
    }

    fn finish_ordinary_in_ledger(
        &self,
        ledger: &mut Ledger,
        id: &str,
        measured_wal_growth: Option<u64>,
    ) -> Result<(), ClawError> {
        if ledger.wal_issued.contains(id) != measured_wal_growth.is_some() {
            return Err(ClawError::Execution(
                "WAL receipt required to settle reservation".to_string(),
            ));
        }
        if ledger.reservations.remove(id).is_none() {
            return Err(ClawError::Execution(
                "storage reservation is missing".to_string(),
            ));
        }
        ledger.wal_issued.remove(id);
        // Failed requests do not ACK; their last ordinary writer must retire the tail.
        if let Some(trace_id) = ledger.request_wal_owners.remove(id)
            && ledger.request_tails.get(&trace_id).is_some_and(|record| {
                record.terminal == Some(TerminalTailRetirement::Release)
                    && record.in_flight.is_empty()
            })
            && !ledger
                .request_wal_owners
                .values()
                .any(|owner| owner == &trace_id)
        {
            ledger.request_tails.remove(&trace_id);
        }
        if measured_wal_growth.is_some() {
            let actual = self.realize_main_growth(ledger)?;
            let (usage, active) = ledger_usage(actual, ledger)?;
            self.check_capacity(actual, usage, usage, active, &[])?;
        }
        Ok(())
    }

    fn reserve_tail_sync(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: Option<&[StorageDemand]>,
    ) -> Result<Option<String>, ClawError> {
        validate_initial_tail(trace_id, tail, demands)?;
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let result = self.reserve_tail_in_ledger(&mut ledger, trace_id, tail, demands)?;
        self.write_ledger(&ledger)?;
        Ok(result)
    }

    fn reserve_tail_in_ledger(
        &self,
        ledger: &mut Ledger,
        trace_id: &str,
        tail: RequestWalTail,
        demands: Option<&[StorageDemand]>,
    ) -> Result<Option<String>, ClawError> {
        if ledger.request_tails.contains_key(trace_id) {
            return Err(ClawError::Execution(
                "request tail already exists".to_string(),
            ));
        }
        ensure_capacity(ledger, if demands.is_some() { 2 } else { 1 })?;
        let before_tail = request_tail_committed_bytes(ledger)?;
        let actual = self.realize_main_growth(ledger)?;
        let (before, _) = ledger_usage(actual, ledger)?;
        let mut record = TailRecord {
            remaining: tail,
            in_flight: BTreeMap::new(),
            terminal: None,
        };
        let allocation_id = demands.map(|items| {
            let id = uuid::Uuid::new_v4().to_string();
            record.in_flight.insert(
                id.clone(),
                TailSlice {
                    tail: RequestWalTail::default(),
                    demands: items.to_vec(),
                    initial: true,
                    receipt_required: false,
                },
            );
            id
        });
        ledger.request_tails.insert(trace_id.to_string(), record);
        self.check_request_tail_growth(before_tail, ledger)?;
        let (usage, active) = ledger_usage(actual, ledger)?;
        self.check_capacity(actual, before, usage, active, demands.unwrap_or(&[]))?;
        Ok(allocation_id)
    }

    fn consume_tail_sync(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        top_up: Option<RequestWalTail>,
        demands: &[StorageDemand],
    ) -> Result<Option<String>, ClawError> {
        validate_tail_consumption(trace_id, tail, demands)?;
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let result = self.consume_tail_in_ledger(&mut ledger, trace_id, tail, top_up, demands)?;
        if result.is_some() {
            self.write_ledger(&ledger)?;
        }
        Ok(result)
    }

    fn consume_tail_in_ledger(
        &self,
        ledger: &mut Ledger,
        trace_id: &str,
        tail: RequestWalTail,
        top_up: Option<RequestWalTail>,
        demands: &[StorageDemand],
    ) -> Result<Option<String>, ClawError> {
        if top_up.is_none() && !ledger.request_tails.contains_key(trace_id) {
            return Ok(None);
        }
        ensure_capacity(ledger, 1)?;
        let before_tail = request_tail_committed_bytes(ledger)?;
        let actual = self.realize_main_growth(ledger)?;
        let (before, _) = ledger_usage(actual, ledger)?;
        let record = ledger
            .request_tails
            .get_mut(trace_id)
            .ok_or_else(|| ClawError::NotFound("request tail".to_string()))?;
        // Compute the deficit under the same lock that allocates this writer.
        let top_up = top_up.unwrap_or_else(|| RequestWalTail {
            memory_bytes: tail
                .memory_bytes
                .saturating_sub(record.remaining.memory_bytes),
            graph_bytes: tail
                .graph_bytes
                .saturating_sub(record.remaining.graph_bytes),
        });
        record.remaining.memory_bytes = record
            .remaining
            .memory_bytes
            .checked_add(top_up.memory_bytes)
            .ok_or_else(|| {
                ClawError::ResourceLimit("request memory WAL tail overflow".to_string())
            })?
            .checked_sub(tail.memory_bytes)
            .ok_or_else(|| {
                ClawError::ResourceLimit("request memory WAL tail exhausted".to_string())
            })?;
        record.remaining.graph_bytes = record
            .remaining
            .graph_bytes
            .checked_add(top_up.graph_bytes)
            .ok_or_else(|| ClawError::ResourceLimit("request graph WAL tail overflow".to_string()))?
            .checked_sub(tail.graph_bytes)
            .ok_or_else(|| {
                ClawError::ResourceLimit("request graph WAL tail exhausted".to_string())
            })?;
        let id = uuid::Uuid::new_v4().to_string();
        record.in_flight.insert(
            id.clone(),
            TailSlice {
                tail,
                demands: demands.to_vec(),
                initial: false,
                receipt_required: false,
            },
        );
        self.check_request_tail_growth(before_tail, ledger)?;
        let (usage, active) = ledger_usage(actual, ledger)?;
        self.check_capacity(actual, before, usage, active, &[])?;
        Ok(Some(id))
    }

    #[cfg(test)]
    fn finish_tail_sync(
        &self,
        trace_id: &str,
        allocation_id: &str,
        outcome: RequestWalTailOutcome,
        measured_wal_growth: Option<u64>,
    ) -> Result<(), ClawError> {
        finish_reservation(
            self,
            &ReservationKind::Tail {
                trace_id: trace_id.to_string(),
                allocation_id: allocation_id.to_string(),
            },
            &SettlementAttempt {
                outcome,
                measured_wal_growth,
                published: AtomicBool::new(false),
            },
        )
    }

    fn finish_tail_in_ledger(
        &self,
        ledger: &mut Ledger,
        trace_id: &str,
        allocation_id: &str,
        outcome: RequestWalTailOutcome,
        measured_wal_growth: Option<u64>,
    ) -> Result<(), ClawError> {
        {
            let record = ledger
                .request_tails
                .get_mut(trace_id)
                .ok_or_else(|| ClawError::NotFound("request tail".to_string()))?;
            let allocation = record
                .in_flight
                .remove(allocation_id)
                .ok_or_else(|| ClawError::NotFound("request tail allocation".to_string()))?;
            if allocation.receipt_required != measured_wal_growth.is_some() {
                return Err(ClawError::Execution(
                    "WAL receipt required to settle request tail".to_string(),
                ));
            }
            let refund = if let Some(growth) = measured_wal_growth {
                if allocation.initial {
                    RequestWalTail::default()
                } else {
                    let (database, reserved) = wal_from_tail(allocation.tail)?;
                    let unused = reserved.checked_sub(growth).ok_or_else(|| {
                        ClawError::ResourceLimit("WAL growth exceeds allocation".to_string())
                    })?;
                    match database {
                        WalDatabase::Memory => RequestWalTail {
                            memory_bytes: unused,
                            graph_bytes: 0,
                        },
                        WalDatabase::Graph => RequestWalTail {
                            memory_bytes: 0,
                            graph_bytes: unused,
                        },
                    }
                }
            } else if outcome == RequestWalTailOutcome::RolledBack {
                allocation.tail
            } else {
                RequestWalTail::default()
            };
            record.remaining.memory_bytes = record
                .remaining
                .memory_bytes
                .checked_add(refund.memory_bytes)
                .ok_or_else(|| ClawError::ResourceLimit("request tail overflow".to_string()))?;
            record.remaining.graph_bytes = record
                .remaining
                .graph_bytes
                .checked_add(refund.graph_bytes)
                .ok_or_else(|| ClawError::ResourceLimit("request tail overflow".to_string()))?;
        }
        // A rollback can leave WAL frames on disk. Do not publish a settlement
        // until the measured files and all remaining promises still fit.
        let actual = self.realize_main_growth(ledger)?;
        // A write for an already settled terminal trace just re-inflated the
        // record's margin with its unused allocation. Re-apply the post-
        // terminal shrink so the released margin cannot accumulate as a
        // stranded per-request promise (the 2026-11-17 storage-accumulation
        // matrix failure: one cancelled run re-stranded ~2 MiB per terminal).
        // A `Release` retirement then removes the record outright once its
        // last in-flight write has settled: a failed or cancelled request
        // never reaches the acknowledgment flow, so the only durable
        // alternative would be a permanent per-request strand.
        let released = {
            let record = ledger
                .request_tails
                .get_mut(trace_id)
                .ok_or_else(|| ClawError::NotFound("request tail".to_string()))?;
            if let Some(retirement) = record.terminal {
                let released = terminal_tail_release(&record.remaining);
                record.remaining.memory_bytes = record
                    .remaining
                    .memory_bytes
                    .saturating_sub(released.memory_bytes);
                record.remaining.graph_bytes = record
                    .remaining
                    .graph_bytes
                    .saturating_sub(released.graph_bytes);
                if retirement == TerminalTailRetirement::Release
                    && record.in_flight.is_empty()
                    && !ledger
                        .request_wal_owners
                        .values()
                        .any(|owner| owner.as_str() == trace_id)
                {
                    ledger.request_tails.remove(trace_id);
                }
                released
            } else {
                RequestWalTail {
                    memory_bytes: 0,
                    graph_bytes: 0,
                }
            }
        };
        if released.memory_bytes > 0 {
            record_terminal_growth_commitment(ledger, released.memory_bytes, &actual);
        }
        let (usage, active) = ledger_usage(actual, ledger)?;
        self.check_capacity(actual, usage, usage, active, &[])?;
        Ok(())
    }

    /// Settle a terminal request: shrink its tail margin to the post-terminal
    /// acknowledgment reserve and keep the rest out of every reservation,
    /// recording as a main-growth commitment only the memory portion that
    /// keeps the committed total within the measured memory WAL bytes — the
    /// upper bound on what a future checkpoint can move into the main
    /// database. The graph margin is never recorded as a commitment: the
    /// graph database carries no pending commitments, its growth is measured
    /// directly on every ledger change, and its WAL is bounded by the
    /// per-database hard limit. The record stays: acknowledgment and cleanup
    /// writes still draw from the small reserve (their top-up tolerates a
    /// small remaining), and the full release happens in the acknowledgment
    /// flow. The record is marked terminal so every later write for the
    /// trace re-applies the same shrink at its settlement instead of
    /// re-inflating the released margin.
    fn settle_tail_sync(
        &self,
        trace_id: &str,
        retirement: TerminalTailRetirement,
    ) -> Result<(), ClawError> {
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        // A releasing terminal retires the record outright when nothing is in
        // flight; otherwise the mark below makes the last in-flight write
        // remove it at settlement. A missing record is already retired.
        let record = match ledger.request_tails.get_mut(trace_id) {
            Some(record) => record,
            None => return Ok(()),
        };
        record.terminal = Some(retirement);
        if retirement == TerminalTailRetirement::Release
            && record.in_flight.is_empty()
            && !ledger
                .request_wal_owners
                .values()
                .any(|owner| owner.as_str() == trace_id)
        {
            ledger.request_tails.remove(trace_id);
            return self.write_ledger(&ledger);
        }
        let released = terminal_tail_release(&record.remaining);
        if released.memory_bytes == 0 && released.graph_bytes == 0 {
            return self.write_ledger(&ledger);
        }
        record.remaining.memory_bytes -= released.memory_bytes;
        record.remaining.graph_bytes -= released.graph_bytes;
        let actual = self.measure()?;
        record_terminal_growth_commitment(&mut ledger, released.memory_bytes, &actual);
        self.write_ledger(&ledger)
    }

    fn release_tail_sync(&self, trace_id: &str) -> Result<(), ClawError> {
        let _guard = self.lock()?;
        let mut ledger = self.read_current_ledger()?;
        let record = ledger
            .request_tails
            .get(trace_id)
            .ok_or_else(|| ClawError::NotFound("request tail".to_string()))?;
        let ordinary = ledger
            .request_wal_owners
            .values()
            .filter(|owner| owner.as_str() == trace_id)
            .count();
        let active = record.in_flight.len().saturating_add(ordinary);
        if active != 0 {
            return Err(ClawError::Busy {
                scope: "request_tail_in_flight".to_string(),
                limit: 0,
                active,
            });
        }
        ledger.request_tails.remove(trace_id);
        self.write_ledger(&ledger)
    }

    fn measure(&self) -> Result<Usage, ClawError> {
        let mut roots = vec![
            self.layout.root.clone(),
            self.layout.memory_backups.clone(),
            self.layout.graph_backups.clone(),
            self.layout.logs.clone(),
        ];
        roots.sort();
        let mut unique: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !unique.iter().any(|parent| root.starts_with(parent)) {
                unique.push(root);
            }
        }
        let mut usage = Usage::default();
        let mut files = 0_usize;
        let mut directories = 0_usize;
        for root in &unique {
            let mut stack = vec![root.clone()];
            while let Some(directory) = stack.pop() {
                directories += 1;
                if directories > MAX_SCANNED_DIRECTORIES {
                    return Err(ClawError::ResourceLimit(
                        "too many storage directories to account safely".to_string(),
                    ));
                }
                for entry in fs::read_dir(&directory).map_err(|error| {
                    ClawError::Io(format!(
                        "list storage directory {}: {error}",
                        directory.display()
                    ))
                })? {
                    let entry = entry.map_err(|error| {
                        ClawError::Io(format!("inspect storage entry: {error}"))
                    })?;
                    let path = entry.path();
                    let kind = match entry.file_type() {
                        Ok(kind) => kind,
                        Err(error) if self.disappeared_sidecar(&path, &error) => continue,
                        Err(error) => {
                            return Err(ClawError::Io(format!("inspect storage entry: {error}")));
                        }
                    };
                    if kind.is_symlink() {
                        return Err(ClawError::Config(
                            "storage directory contains an unaccounted symlink".to_string(),
                        ));
                    }
                    if kind.is_dir() {
                        stack.push(entry.path());
                    } else if kind.is_file() {
                        files += 1;
                        if files > MAX_SCANNED_FILES {
                            return Err(ClawError::ResourceLimit(
                                "too many storage files to account safely".to_string(),
                            ));
                        }
                        #[cfg(test)]
                        {
                            let mut remove =
                                self.scan_remove_after_enumeration.lock().map_err(|_| {
                                    ClawError::Execution(
                                        "storage scan test hook is poisoned".to_string(),
                                    )
                                })?;
                            if remove.as_deref() == Some(path.as_path()) {
                                fs::remove_file(&path).map_err(|error| {
                                    ClawError::Io(format!("remove enumerated test file: {error}"))
                                })?;
                                *remove = None;
                            }
                        }
                        // On Windows directory entries can retain an old size while
                        // a writer remains open. Read the current size through a
                        // file handle; an unreadable file must fail closed.
                        #[cfg(windows)]
                        let size = self.entry_size(&path, live_file_size);
                        #[cfg(not(windows))]
                        let size = entry.metadata().map(|metadata| metadata.len());
                        let bytes = match size {
                            Ok(bytes) => bytes,
                            Err(error) if self.disappeared_sidecar(&path, &error) => continue,
                            Err(error) => {
                                return Err(ClawError::Io(format!(
                                    "inspect storage size {}: {error}",
                                    path.display()
                                )));
                            }
                        };
                        usage.add(self.classify(&path), bytes)?;
                    } else {
                        return Err(ClawError::Config(
                            "storage directory contains an unsupported entry".to_string(),
                        ));
                    }
                }
            }
        }
        for path in [&self.layout.memory, &self.layout.graph] {
            for candidate in [
                path.clone(),
                append_suffix(path, "-wal"),
                append_suffix(path, "-shm"),
                append_suffix(path, "-journal"),
            ] {
                if unique.iter().any(|root| candidate.starts_with(root)) {
                    continue;
                }
                match fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.is_file() => {
                        #[cfg(windows)]
                        let bytes = match live_file_size(&candidate) {
                            Ok(bytes) => bytes,
                            Err(error) if self.disappeared_sidecar(&candidate, &error) => continue,
                            Err(error) => {
                                return Err(ClawError::Io(format!(
                                    "inspect storage size {}: {error}",
                                    candidate.display()
                                )));
                            }
                        };
                        #[cfg(not(windows))]
                        let bytes = metadata.len();
                        usage.add(self.classify(&candidate), bytes)?
                    }
                    Ok(_) => {
                        return Err(ClawError::Config(
                            "database sidecar is not a regular file".to_string(),
                        ));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(ClawError::Io(format!("inspect database sidecar: {error}")));
                    }
                }
            }
        }
        Ok(usage)
    }
    /// Realize pending main-growth commitments against freshly measured main
    /// database sizes: growth above the recorded baseline consumes the
    /// commitment (the checkpoint has moved those pages into the main
    /// database), and remaining WAL bounds the unconsumed commitment. The
    /// realized ledger stays in memory only - the caller persists it with its
    /// own write_ledger, so a capacity rejection still leaves the ledger file
    /// untouched.
    fn realize_main_growth(&self, ledger: &mut Ledger) -> Result<Usage, ClawError> {
        let actual = self.measure()?;
        let measured = [("memory", actual.classes[0]), ("graph", actual.classes[1])];
        for (key, measured_main) in measured {
            let Some(baseline) = ledger.main_growth_baseline.get(key).copied() else {
                continue;
            };
            let Some(pending) = ledger.pending_main_growth.get_mut(key) else {
                ledger.main_growth_baseline.remove(key);
                continue;
            };
            let realized = measured_main.saturating_sub(baseline);
            let release = realized.min(*pending);
            *pending -= release;
            if *pending == 0 {
                ledger.pending_main_growth.remove(key);
                ledger.main_growth_baseline.remove(key);
            } else {
                ledger
                    .main_growth_baseline
                    .insert(key.to_string(), measured_main);
            }
        }
        // Copied or overwritten frames cannot require more future main growth than the remaining WAL.
        for (database, wal) in [("memory", actual.classes[2]), ("graph", actual.classes[3])] {
            if let Some(pending) = ledger.pending_main_growth.get_mut(database) {
                *pending = (*pending).min(wal);
                if *pending == 0 {
                    ledger.pending_main_growth.remove(database);
                    ledger.main_growth_baseline.remove(database);
                }
            }
        }
        Ok(actual)
    }
    fn classify(&self, path: &Path) -> usize {
        if path == self.layout.memory {
            0
        } else if path == self.layout.graph {
            1
        } else if path == append_suffix(&self.layout.memory, "-wal") {
            2
        } else if path == append_suffix(&self.layout.graph, "-wal") {
            3
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".state-restore-") && name.ends_with(".tmp"))
            || path.starts_with(&self.layout.memory_backups)
            || path.starts_with(&self.layout.graph_backups)
        {
            4
        } else if path.starts_with(&self.layout.logs) {
            5
        } else if path.starts_with(self.layout.root.join("media")) {
            6
        } else {
            7
        }
    }

    #[cfg(windows)]
    fn entry_size(
        &self,
        path: &Path,
        mut read_size: impl FnMut(&Path) -> std::io::Result<u64>,
    ) -> std::io::Result<u64> {
        // A rotating log may be delete-pending between enumeration and open.
        // Windows reports ERROR_ACCESS_DENIED until the deleting handle closes.
        // Reopen briefly under the accounting lock. Only an actual NotFound
        // can be handled as a disappearance by the caller.
        let mut result = read_size(path);
        for delay_ms in [1, 2, 4] {
            if !result.as_ref().is_err_and(|e| e.raw_os_error() == Some(5))
                || !path.starts_with(&self.layout.logs)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            result = read_size(path);
        }
        result
    }

    fn disappeared_sidecar(&self, path: &Path, error: &std::io::Error) -> bool {
        if error.kind() != std::io::ErrorKind::NotFound {
            return false;
        }
        if [&self.layout.memory, &self.layout.graph]
            .iter()
            .any(|database| {
                ["-wal", "-shm", "-journal"]
                    .iter()
                    .any(|suffix| path == append_suffix(database, suffix))
            })
        {
            return true;
        }
        // 审计日志的分段轮转/保留清理会在扫描进行中删除 logs 目录下的文件
        // （audit.manifest.json、分段文件）。枚举到尺寸读取之间文件被其
        // 属主删除是合法的并发轮转，不是记账违规：文件已不存在，不再计入。
        path.starts_with(&self.layout.logs)
    }
}

#[cfg(windows)]
fn live_file_size(path: &Path) -> std::io::Result<u64> {
    File::open(path)
        .and_then(|file| file.metadata())
        .map(|metadata| metadata.len())
}

#[derive(Clone, Copy, Default)]
struct Usage {
    classes: [u64; 7],
    unknown: u64,
}

impl Usage {
    fn add(&mut self, index: usize, bytes: u64) -> Result<(), ClawError> {
        let value = if index < self.classes.len() {
            &mut self.classes[index]
        } else {
            &mut self.unknown
        };
        *value = value
            .checked_add(bytes)
            .ok_or_else(|| ClawError::ResourceLimit("storage accounting overflow".to_string()))?;
        Ok(())
    }
    fn total(&self) -> Result<u64, ClawError> {
        self.classes
            .iter()
            .try_fold(self.unknown, |sum, value| sum.checked_add(*value))
            .ok_or_else(|| ClawError::ResourceLimit("storage accounting overflow".to_string()))
    }
}

fn decode_storage_ledger(layout: &StorageLayout) -> Result<Ledger, ClawError> {
    let path = layout.root.join(".claw-storage-ledger.json");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Ledger {
                version: 3,
                layout: layout.clone(),
                reservations: BTreeMap::new(),
                request_tails: BTreeMap::new(),
                pending_main_growth: BTreeMap::new(),
                main_growth_baseline: BTreeMap::new(),
                wal_issued: BTreeSet::new(),
                request_wal_owners: BTreeMap::new(),
            });
        }
        Err(error) => return Err(ClawError::Io(format!("inspect storage ledger: {error}"))),
    };
    if !metadata.is_file() || metadata.len() > MAX_LEDGER_BYTES {
        return Err(ClawError::ResourceLimit(
            "storage ledger is too large or invalid".to_string(),
        ));
    }
    let bytes =
        fs::read(&path).map_err(|error| ClawError::Io(format!("read storage ledger: {error}")))?;
    if u64::try_from(bytes.len()).ok() != Some(metadata.len()) {
        return Err(ClawError::Execution(
            "storage ledger changed during read".to_string(),
        ));
    }
    let mut value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| ClawError::Serialization(format!("invalid storage ledger: {error}")))?;
    let version = value.get("version").and_then(serde_json::Value::as_u64);
    if version == Some(1) {
        // Version 1 did not persist these limits. Adopt the current validated
        // configuration without changing any old reservation or old limit.
        let configured = serde_json::to_value(layout.limits)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let saved = value
            .get_mut("layout")
            .and_then(|layout| layout.get_mut("limits"))
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| ClawError::Config("storage ledger has no limits".to_string()))?;
        for field in [
            "wal_per_database_soft_bytes",
            "wal_per_database_hard_bytes",
            "wal_transaction_growth_bytes",
            "backup_read_bytes_per_second",
            "backup_write_bytes_per_second",
            "backup_deadline_ms",
            "backup_burst_bytes",
        ] {
            if !saved.contains_key(field) {
                saved.insert(field.to_string(), configured[field].clone());
            }
        }
    }
    if matches!(version, Some(2 | 3))
        && !value
            .get("request_tails")
            .is_some_and(serde_json::Value::is_object)
    {
        return Err(ClawError::Config(
            "storage ledger is missing request tails".to_string(),
        ));
    }
    let ledger: Ledger = serde_json::from_value(value)
        .map_err(|error| ClawError::Serialization(format!("invalid storage ledger: {error}")))?;
    let mut allocation_ids = BTreeSet::new();
    let mut entries = ledger
        .reservations
        .len()
        .saturating_add(ledger.request_tails.len());
    for (trace_id, tail) in &ledger.request_tails {
        if !valid_identity(trace_id) {
            return Err(ClawError::Config("invalid request tail owner".to_string()));
        }
        entries = entries.saturating_add(tail.in_flight.len());
        for (id, allocation) in &tail.in_flight {
            if !valid_identity(id)
                || !allocation_ids.insert(id.clone())
                || if allocation.initial {
                    !tail_is_empty(allocation.tail) || !valid_initial_demands(&allocation.demands)
                } else {
                    tail_is_empty(allocation.tail) || !valid_non_wal_demands(&allocation.demands)
                }
            {
                return Err(ClawError::Config(
                    "invalid in-flight request tail".to_string(),
                ));
            }
        }
    }
    if !matches!(ledger.version, 1..=3)
        || (ledger.version == 1
            && (!ledger.request_tails.is_empty()
                || !ledger.wal_issued.is_empty()
                || !ledger.request_wal_owners.is_empty()))
        || ledger
            .wal_issued
            .iter()
            .any(|id| !ledger.reservations.contains_key(id))
        || ledger.request_wal_owners.iter().any(|(id, trace)| {
            !ledger.reservations.contains_key(id)
                || !valid_identity(trace)
                || !ledger.request_tails.contains_key(trace)
        })
        || entries > MAX_RESERVATIONS
    {
        return Err(ClawError::Config(
            "storage ledger does not match this data layout".to_string(),
        ));
    }
    Ok(ledger)
}

/// Convert only an isolated candidate ledger; normal startup never upgrades old state.
pub(crate) fn migrate_candidate_ledger(
    candidate_root: &Path,
    original_root: &Path,
    candidate_memory: &Path,
    candidate_graph: &Path,
    candidate_logs: &Path,
    limits: StorageLimits,
) -> Result<(), ClawError> {
    let layout = StorageLayout {
        root: canonical_directory(candidate_root)?,
        memory: canonical_database(candidate_memory)?,
        graph: canonical_database(candidate_graph)?,
        memory_backups: canonical_directory(&candidate_root.join("memory-backups"))?,
        graph_backups: canonical_directory(&candidate_root.join("backups"))?,
        logs: canonical_directory(candidate_logs)?,
        limits,
    };
    let mut ledger = decode_storage_ledger(&layout)?;
    if ledger.layout.root != original_root {
        return Err(ClawError::Config(
            "candidate ledger belongs to a different original data root".into(),
        ));
    }
    ledger.layout.limits.validate().map_err(ClawError::Config)?;
    if ledger.layout.limits != limits {
        return Err(ClawError::Config(
            "migration must preserve the original storage limits".into(),
        ));
    }
    ledger.version = 3;
    ledger.layout = layout;
    let encoded =
        serde_json::to_vec(&ledger).map_err(|error| ClawError::Serialization(error.to_string()))?;
    if encoded.len() as u64 > MAX_LEDGER_BYTES {
        return Err(ClawError::ResourceLimit(
            "migrated ledger exceeds its byte limit".into(),
        ));
    }
    let destination = candidate_root.join(".claw-storage-ledger.json");
    let temporary = candidate_root.join(".claw-storage-ledger.migrating");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| ClawError::Io(error.to_string()))?;
    file.write_all(&encoded)
        .and_then(|_| file.sync_all())
        .map_err(|error| ClawError::Io(error.to_string()))?;
    drop(file);
    fs::rename(temporary, destination).map_err(|error| ClawError::Io(error.to_string()))?;
    #[cfg(unix)]
    File::open(candidate_root)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| ClawError::Io(error.to_string()))?;
    Ok(())
}

pub(crate) fn original_ledger_paths(
    root: &Path,
    limits: StorageLimits,
) -> Result<(PathBuf, PathBuf, PathBuf), ClawError> {
    let placeholder = StorageLayout {
        root: root.into(),
        memory: PathBuf::new(),
        graph: PathBuf::new(),
        memory_backups: PathBuf::new(),
        graph_backups: PathBuf::new(),
        logs: PathBuf::new(),
        limits,
    };
    let ledger = decode_storage_ledger(&placeholder)?;
    if ledger.layout.root != root || ledger.layout.memory == ledger.layout.graph {
        return Err(ClawError::Config(
            "invalid original migration layout".into(),
        ));
    }
    Ok((
        ledger.layout.memory,
        ledger.layout.graph,
        ledger.layout.logs,
    ))
}

fn valid_identity(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn wal_from_tail(tail: RequestWalTail) -> Result<(WalDatabase, u64), ClawError> {
    match (tail.memory_bytes, tail.graph_bytes) {
        (bytes, 0) if bytes > 0 => Ok((WalDatabase::Memory, bytes)),
        (0, bytes) if bytes > 0 => Ok((WalDatabase::Graph, bytes)),
        _ => Err(ClawError::Config(
            "WAL transaction must use one database".to_string(),
        )),
    }
}

fn wal_from_demands(demands: &[StorageDemand]) -> Result<(WalDatabase, u64), ClawError> {
    let mut tail = RequestWalTail::default();
    for demand in demands {
        let bytes = match demand.class {
            StorageClass::MemoryWal | StorageClass::MemoryWalRecovery => &mut tail.memory_bytes,
            StorageClass::GraphWal | StorageClass::GraphWalRecovery => &mut tail.graph_bytes,
            _ => continue,
        };
        *bytes = bytes
            .checked_add(demand.bytes)
            .ok_or_else(|| ClawError::ResourceLimit("WAL allocation overflow".to_string()))?;
    }
    wal_from_tail(tail)
}

fn tail_is_empty(tail: RequestWalTail) -> bool {
    tail.memory_bytes == 0 && tail.graph_bytes == 0
}

fn valid_demands(demands: &[StorageDemand]) -> bool {
    demands.len() <= 7 && demands.iter().all(|demand| demand.bytes > 0)
}

fn valid_non_wal_demands(demands: &[StorageDemand]) -> bool {
    valid_demands(demands)
        && demands.iter().all(|demand| {
            matches!(
                demand.class,
                StorageClass::MemoryDatabase | StorageClass::GraphDatabase
            )
        })
}

fn valid_initial_demands(demands: &[StorageDemand]) -> bool {
    valid_demands(demands)
        && demands.iter().any(|demand| {
            matches!(
                demand.class,
                StorageClass::MemoryWal | StorageClass::GraphWal
            )
        })
        && demands.iter().all(|demand| {
            matches!(
                demand.class,
                StorageClass::MemoryDatabase
                    | StorageClass::GraphDatabase
                    | StorageClass::MemoryWal
                    | StorageClass::GraphWal
            )
        })
}

/// The memory and graph portions of a terminal record's tail margin above
/// the post-terminal acknowledgment reserve: what a settlement releases
/// back to the shared budget.
fn terminal_tail_release(remaining: &RequestWalTail) -> RequestWalTail {
    const ACK_TAIL_RESERVE_BYTES: u64 = 64 * 1024;
    RequestWalTail {
        memory_bytes: remaining
            .memory_bytes
            .saturating_sub(ACK_TAIL_RESERVE_BYTES),
        graph_bytes: remaining.graph_bytes.saturating_sub(ACK_TAIL_RESERVE_BYTES),
    }
}

/// Record a settled terminal request's released memory margin as a
/// main-growth commitment. A checkpoint can only move bytes that are still
/// in the memory WAL file into the memory database, so the committed total
/// is capped by the measured memory WAL bytes; the released margin beyond
/// the cap never enters any reservation — it returns to the shared budget
/// instead of accumulating as a commitment that no checkpoint can ever
/// realize. The graph margin is deliberately not recorded as a commitment:
/// standard requests only add and remove checkpoint bookkeeping rows there,
/// so graph growth is measured directly on every ledger change instead of
/// being pre-reserved.
fn record_terminal_growth_commitment(ledger: &mut Ledger, released_memory: u64, actual: &Usage) {
    if released_memory == 0 {
        return;
    }
    let pending = ledger
        .pending_main_growth
        .get("memory")
        .copied()
        .unwrap_or(0);
    let committed = released_memory.min(actual.classes[2].saturating_sub(pending));
    if committed > 0 {
        let commitment = ledger
            .pending_main_growth
            .entry("memory".to_string())
            .or_insert(0);
        *commitment = commitment.saturating_add(committed);
        ledger
            .main_growth_baseline
            .insert("memory".to_string(), actual.classes[0]);
    }
}

fn ledger_entries(ledger: &Ledger) -> usize {
    ledger
        .reservations
        .len()
        .saturating_add(ledger.request_tails.len())
        .saturating_add(
            ledger
                .request_tails
                .values()
                .map(|record| record.in_flight.len())
                .sum::<usize>(),
        )
}

fn ensure_capacity(ledger: &Ledger, additional: usize) -> Result<(), ClawError> {
    if ledger_entries(ledger).saturating_add(additional) > MAX_RESERVATIONS {
        return Err(ClawError::ResourceLimit(
            "storage reservation capacity is full".to_string(),
        ));
    }
    Ok(())
}

fn request_tail_committed_bytes(ledger: &Ledger) -> Result<u64, ClawError> {
    let mut total = 0_u64;
    for record in ledger.request_tails.values() {
        for tail in std::iter::once(record.remaining)
            .chain(record.in_flight.values().map(|allocation| allocation.tail))
        {
            total = total
                .checked_add(tail.memory_bytes)
                .and_then(|sum| sum.checked_add(tail.graph_bytes))
                .ok_or_else(|| {
                    ClawError::ResourceLimit("shared request tail accounting overflow".to_string())
                })?;
        }
    }
    Ok(total)
}

// `active` excludes the unused tail, but includes actual files and every in-flight write.
fn ledger_usage(actual: Usage, ledger: &Ledger) -> Result<(Usage, Usage), ClawError> {
    let mut usage = actual;
    let mut active = actual;
    for demand in ledger.reservations.values().flatten() {
        usage.add(class_index(demand.class), demand.bytes)?;
        active.add(class_index(demand.class), demand.bytes)?;
    }
    for record in ledger.request_tails.values() {
        usage.add(2, record.remaining.memory_bytes)?;
        usage.add(3, record.remaining.graph_bytes)?;
        for allocation in record.in_flight.values() {
            for (index, bytes) in [
                (2, allocation.tail.memory_bytes),
                (3, allocation.tail.graph_bytes),
            ] {
                usage.add(index, bytes)?;
                active.add(index, bytes)?;
            }
            for demand in &allocation.demands {
                usage.add(class_index(demand.class), demand.bytes)?;
                active.add(class_index(demand.class), demand.bytes)?;
            }
        }
    }
    // Settled terminal requests keep a main-growth commitment inside the
    // per-database envelope until a measured checkpoint realizes it. The
    // commitment is not an active writer, so it stays out of `active`.
    for (key, bytes) in &ledger.pending_main_growth {
        let index = if key == "graph" { 1 } else { 0 };
        usage.add(index, *bytes)?;
    }
    Ok((usage, active))
}

fn class_index(class: StorageClass) -> usize {
    match class {
        StorageClass::MemoryDatabase => 0,
        StorageClass::GraphDatabase => 1,
        StorageClass::MemoryWal => 2,
        StorageClass::GraphWal => 3,
        StorageClass::MemoryWalRecovery => 2,
        StorageClass::GraphWalRecovery => 3,
        StorageClass::BackupsAndTemporary => 4,
        StorageClass::LogsAndAudit => 5,
        StorageClass::MediaFiles => 6,
    }
}

fn canonical_directory(path: &Path) -> Result<PathBuf, ClawError> {
    let path = fs::canonicalize(path)
        .map_err(|error| ClawError::Io(format!("resolve storage directory: {error}")))?;
    if !path.is_dir() {
        return Err(ClawError::Config(
            "storage path is not a directory".to_string(),
        ));
    }
    Ok(path)
}

fn canonical_database(path: &Path) -> Result<PathBuf, ClawError> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| ClawError::Config("database has no parent".to_string()))?;
            let name = path
                .file_name()
                .ok_or_else(|| ClawError::Config("database has no name".to_string()))?;
            Ok(canonical_directory(parent)?.join(name))
        }
        Err(error) => Err(ClawError::Io(format!("resolve database: {error}"))),
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

#[async_trait]
impl StorageLimiter for StorageBudget {
    fn reserve_blocking(
        &self,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let id = self.reserve_sync(demands, None)?;
        Ok(Box::new(Reservation {
            budget: Arc::new(self.clone()),
            kind: ReservationKind::Ordinary(id),
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn reserve(
        &self,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let budget = Arc::new(self.clone());
        let worker = Arc::clone(&budget);
        let demands = demands.to_vec();
        let id = tokio::task::spawn_blocking(move || worker.reserve_sync(&demands, None))
            .await
            .map_err(|error| {
                ClawError::Io(format!("storage reservation worker failed: {error}"))
            })??;
        Ok(Box::new(Reservation {
            budget,
            kind: ReservationKind::Ordinary(id),
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn reserve_wal_write(
        &self,
        scope: WalWriteScope,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let budget = self.clone();
        let demands = demands.to_vec();
        let reservation =
            tokio::task::spawn_blocking(move || budget.reserve_wal_write_sync(scope, &demands))
                .await
                .map_err(|error| {
                    ClawError::Io(format!("WAL reservation worker failed: {error}"))
                })??;
        Ok(Box::new(reservation))
    }

    async fn replenish_request_tail_and_wal(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Option<Box<dyn StorageReservation>>, ClawError> {
        let budget = self.clone();
        let trace_id = trace_id.to_string();
        let demands = demands.to_vec();
        let reservation = tokio::task::spawn_blocking(move || {
            budget.replenish_request_tail_and_wal_sync(&trace_id, tail, &demands)
        })
        .await
        .map_err(|error| ClawError::Io(format!("WAL reservation worker failed: {error}")))??;
        Ok(reservation.map(|reservation| Box::new(reservation) as Box<dyn StorageReservation>))
    }

    fn reserve_request_write_blocking(
        &self,
        trace_id: &str,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let id = self.reserve_sync(demands, Some(trace_id))?;
        Ok(Box::new(Reservation {
            budget: Arc::new(self.clone()),
            kind: ReservationKind::Ordinary(id),
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn reserve_request_write(
        &self,
        trace_id: &str,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let budget = Arc::new(self.clone());
        let worker = Arc::clone(&budget);
        let trace_id = trace_id.to_string();
        let demands = demands.to_vec();
        let id =
            tokio::task::spawn_blocking(move || worker.reserve_sync(&demands, Some(&trace_id)))
                .await
                .map_err(|error| {
                    ClawError::Io(format!("storage reservation worker failed: {error}"))
                })??;
        Ok(Box::new(Reservation {
            budget,
            kind: ReservationKind::Ordinary(id),
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn reserve_request_tail(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
    ) -> Result<(), ClawError> {
        let budget = self.clone();
        let trace_id = trace_id.to_string();
        tokio::task::spawn_blocking(move || {
            budget.reserve_tail_sync(&trace_id, tail, None).map(|_| ())
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))?
    }

    async fn reserve_request_tail_and_write(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let budget = Arc::new(self.clone());
        let worker = Arc::clone(&budget);
        let trace_id = trace_id.to_string();
        let worker_trace = trace_id.clone();
        let demands = demands.to_vec();
        let allocation_id = tokio::task::spawn_blocking(move || {
            worker.reserve_tail_sync(&worker_trace, tail, Some(&demands))
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))??
        .ok_or_else(|| ClawError::Execution("initial storage allocation is missing".to_string()))?;
        Ok(Box::new(Reservation {
            budget,
            kind: ReservationKind::Tail {
                trace_id,
                allocation_id,
            },
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn consume_request_tail(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        self.consume_request_tail_and_write(trace_id, tail, &[])
            .await
    }

    async fn consume_request_tail_and_write(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        self.consume_request_tail_with_top_up(trace_id, tail, RequestWalTail::default(), demands)
            .await
    }

    async fn consume_request_tail_with_top_up(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        top_up: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let budget = Arc::new(self.clone());
        let worker = Arc::clone(&budget);
        let trace_id = trace_id.to_string();
        let worker_trace = trace_id.clone();
        let demands = demands.to_vec();
        let allocation_id = tokio::task::spawn_blocking(move || {
            worker
                .consume_tail_sync(&worker_trace, tail, Some(top_up), &demands)
                .and_then(|id| id.ok_or_else(|| ClawError::NotFound("request tail".to_string())))
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))??;
        Ok(Box::new(Reservation {
            budget,
            kind: ReservationKind::Tail {
                trace_id,
                allocation_id,
            },
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn replenish_request_tail_and_write(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Option<Box<dyn StorageReservation>>, ClawError> {
        let budget = Arc::new(self.clone());
        let worker = Arc::clone(&budget);
        let trace_id = trace_id.to_string();
        let worker_trace = trace_id.clone();
        let demands = demands.to_vec();
        let allocation_id = tokio::task::spawn_blocking(move || {
            worker.consume_tail_sync(&worker_trace, tail, None, &demands)
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))??;
        Ok(allocation_id.map(|allocation_id| {
            Box::new(Reservation {
                budget,
                kind: ReservationKind::Tail {
                    trace_id,
                    allocation_id,
                },
                finished: false,
                wal_expected: None,
                ready_allocation: None,
                settlement: None,
            }) as Box<dyn StorageReservation>
        }))
    }

    fn consume_request_tail_blocking(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        self.consume_request_tail_and_write_blocking(trace_id, tail, &[])
    }

    fn consume_request_tail_and_write_blocking(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        self.consume_request_tail_with_top_up_blocking(
            trace_id,
            tail,
            RequestWalTail::default(),
            demands,
        )
    }

    fn consume_request_tail_with_top_up_blocking(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        top_up: RequestWalTail,
        demands: &[StorageDemand],
    ) -> Result<Box<dyn StorageReservation>, ClawError> {
        let allocation_id = self
            .consume_tail_sync(trace_id, tail, Some(top_up), demands)?
            .ok_or_else(|| ClawError::NotFound("request tail".to_string()))?;
        Ok(Box::new(Reservation {
            budget: Arc::new(self.clone()),
            kind: ReservationKind::Tail {
                trace_id: trace_id.to_string(),
                allocation_id,
            },
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }))
    }

    async fn request_tail_status(
        &self,
        trace_id: &str,
    ) -> Result<Option<RequestWalTailStatus>, ClawError> {
        let budget = self.clone();
        let trace_id = trace_id.to_string();
        tokio::task::spawn_blocking(move || {
            let _guard = budget.lock()?;
            let ledger = budget.read_current_ledger()?;
            let recoverable = budget.recoverable.lock().map_err(|_| {
                ClawError::Execution("storage recovery lock is poisoned".to_string())
            })?;
            Ok(ledger
                .request_tails
                .get(&trace_id)
                .map(|record| RequestWalTailStatus {
                    remaining: record.remaining,
                    in_flight: record
                        .in_flight
                        .iter()
                        .map(|(id, allocation)| RequestWalTailAllocation {
                            allocation_id: id.clone(),
                            tail: allocation.tail,
                            demands: allocation.demands.clone(),
                            recovery_eligible: recoverable
                                .get(id)
                                .is_some_and(|entry| entry.trace_id == trace_id),
                            receipt_required: allocation.receipt_required,
                        })
                        .collect(),
                }))
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))?
    }

    async fn request_tail_owners(&self) -> Result<Vec<String>, ClawError> {
        let budget = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = budget.lock()?;
            Ok(budget
                .read_current_ledger()?
                .request_tails
                .keys()
                .cloned()
                .collect())
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))?
    }

    async fn recover_request_tail_step(
        &self,
        trace_id: &str,
        allocation_id: &str,
        outcome: RequestWalTailOutcome,
    ) -> Result<(), ClawError> {
        let budget = self.clone();
        let trace_id = trace_id.to_string();
        let worker_allocation_id = allocation_id.to_string();
        tokio::task::spawn_blocking(move || {
            let settlement = {
                // Match the status/startup lock order; never hold the recovery
                // mutex while the shared finisher acquires accounting locks.
                let _guard = budget.lock()?;
                let mut recoverable = budget.recoverable.lock().map_err(|_| {
                    ClawError::Execution("storage recovery lock is poisoned".to_string())
                })?;
                let entry =
                    recoverable
                        .get_mut(&worker_allocation_id)
                        .ok_or_else(|| ClawError::Busy {
                            scope: "request_tail_recovery".to_string(),
                            limit: 0,
                            active: 1,
                        })?;
                if entry.trace_id != trace_id {
                    return Err(ClawError::Execution(
                        "request tail recovery owner does not match".to_string(),
                    ));
                }
                if let Some(settlement) = &entry.settlement {
                    if settlement.outcome != outcome {
                        return Err(ClawError::Execution(
                            "storage settlement outcome or WAL measurement changed".to_string(),
                        ));
                    }
                    Arc::clone(settlement)
                } else {
                    let ledger = budget.read_current_ledger()?;
                    let allocation = ledger
                        .request_tails
                        .get(&trace_id)
                        .and_then(|record| record.in_flight.get(&worker_allocation_id))
                        .ok_or_else(|| {
                            ClawError::NotFound("request tail allocation".to_string())
                        })?;
                    if allocation.receipt_required {
                        return Err(ClawError::Execution(
                            "WAL receipt required to settle request tail".to_string(),
                        ));
                    }
                    let settlement = Arc::new(SettlementAttempt {
                        outcome,
                        measured_wal_growth: None,
                        published: AtomicBool::new(false),
                    });
                    entry.settlement = Some(Arc::clone(&settlement));
                    settlement
                }
            };
            finish_reservation(
                &budget,
                &ReservationKind::Tail {
                    trace_id,
                    allocation_id: worker_allocation_id,
                },
                &settlement,
            )
        })
        .await
        .map_err(|error| ClawError::Io(format!("storage recovery worker failed: {error}")))??;
        // Only an observing caller retires the retry identity. A cancelled
        // waiter leaves the worker's publication evidence available to retry.
        self.recoverable
            .lock()
            .map_err(|_| ClawError::Execution("storage recovery lock is poisoned".to_string()))?
            .remove(allocation_id);
        Ok(())
    }

    async fn release_request_tail(&self, trace_id: &str) -> Result<(), ClawError> {
        let budget = self.clone();
        let trace_id = trace_id.to_string();
        tokio::task::spawn_blocking(move || budget.release_tail_sync(&trace_id))
            .await
            .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))?
    }

    async fn settle_request_tail(&self, trace_id: &str) -> Result<(), ClawError> {
        self.settle_request_tail_for(trace_id, TerminalTailRetirement::AckPending)
            .await
    }

    async fn settle_request_tail_without_acknowledgment(
        &self,
        trace_id: &str,
    ) -> Result<(), ClawError> {
        self.settle_request_tail_for(trace_id, TerminalTailRetirement::Release)
            .await
    }
}

impl StorageBudget {
    /// Settle a terminal request's tail with the given retirement, off the
    /// async worker so the ledger lock never crosses an await.
    async fn settle_request_tail_for(
        &self,
        trace_id: &str,
        retirement: TerminalTailRetirement,
    ) -> Result<(), ClawError> {
        let budget = self.clone();
        let trace_id = trace_id.to_string();
        tokio::task::spawn_blocking(move || budget.settle_tail_sync(&trace_id, retirement))
            .await
            .map_err(|error| ClawError::Io(format!("storage tail worker failed: {error}")))?
    }
}

#[async_trait]
impl StorageReservation for Reservation {
    async fn commit(&mut self) -> Result<(), ClawError> {
        self.finish(RequestWalTailOutcome::Committed).await
    }
    async fn release(&mut self) -> Result<(), ClawError> {
        self.finish(RequestWalTailOutcome::RolledBack).await
    }

    async fn wal_allocation(&mut self) -> Result<WalAllocation, ClawError> {
        self.ensure_can_issue()?;
        if let Some(allocation) = self.ready_allocation.take() {
            return Ok(self.remember_allocation(allocation));
        }
        let budget = Arc::clone(&self.budget);
        let kind = self.kind.clone();
        let allocation =
            tokio::task::spawn_blocking(move || budget.issue_wal_allocation_sync(&kind))
                .await
                .map_err(|error| {
                    ClawError::Io(format!("WAL allocation worker failed: {error}"))
                })??;
        Ok(self.remember_allocation(allocation))
    }

    fn wal_allocation_blocking(&mut self) -> Result<WalAllocation, ClawError> {
        self.ensure_can_issue()?;
        if let Some(allocation) = self.ready_allocation.take() {
            return Ok(self.remember_allocation(allocation));
        }
        let allocation = self.budget.issue_wal_allocation_sync(&self.kind)?;
        Ok(self.remember_allocation(allocation))
    }

    async fn commit_with_wal_receipt(
        &mut self,
        receipt: &WalAllocationReceipt,
    ) -> Result<(), ClawError> {
        self.finish_with_receipt(receipt, RequestWalTailOutcome::Committed)
            .await
    }

    async fn release_with_wal_receipt(
        &mut self,
        receipt: &WalAllocationReceipt,
    ) -> Result<(), ClawError> {
        self.finish_with_receipt(receipt, RequestWalTailOutcome::RolledBack)
            .await
    }

    fn commit_with_wal_receipt_blocking(
        &mut self,
        receipt: &WalAllocationReceipt,
    ) -> Result<(), ClawError> {
        self.finish_with_receipt_blocking(receipt, RequestWalTailOutcome::Committed)
    }

    fn release_with_wal_receipt_blocking(
        &mut self,
        receipt: &WalAllocationReceipt,
    ) -> Result<(), ClawError> {
        self.finish_with_receipt_blocking(receipt, RequestWalTailOutcome::RolledBack)
    }

    fn commit_blocking(&mut self) -> Result<(), ClawError> {
        self.finish_blocking(RequestWalTailOutcome::Committed)
    }

    fn release_blocking(&mut self) -> Result<(), ClawError> {
        self.finish_blocking(RequestWalTailOutcome::RolledBack)
    }
}

impl Reservation {
    fn ensure_can_issue(&self) -> Result<(), ClawError> {
        if self.finished || self.wal_expected.is_some() || self.settlement.is_some() {
            return Err(ClawError::Execution(
                "WAL allocation already issued or finished".to_string(),
            ));
        }
        Ok(())
    }

    fn remember_allocation(&mut self, allocation: WalAllocation) -> WalAllocation {
        self.wal_expected = Some(WalExpected {
            id: allocation.allocation_id().to_string(),
            database: allocation.database(),
            bytes: allocation.reserved_growth_bytes(),
        });
        allocation
    }

    fn verify_receipt(&self, receipt: &WalAllocationReceipt) -> Result<u64, ClawError> {
        if self.finished {
            return Err(ClawError::Execution(
                "storage reservation already finished".to_string(),
            ));
        }
        let expected = self
            .wal_expected
            .as_ref()
            .ok_or_else(|| ClawError::Execution("WAL allocation was not issued".to_string()))?;
        if receipt.allocation_id() != expected.id
            || receipt.database() != expected.database
            || receipt.net_growth_bytes() > expected.bytes
        {
            return Err(ClawError::Execution(
                "WAL receipt does not match allocation".to_string(),
            ));
        }
        Ok(receipt.net_growth_bytes())
    }

    fn finish_with_receipt_blocking(
        &mut self,
        receipt: &WalAllocationReceipt,
        outcome: RequestWalTailOutcome,
    ) -> Result<(), ClawError> {
        let growth = self.verify_receipt(receipt)?;
        let settlement = self.settlement_attempt(outcome, Some(growth))?;
        finish_reservation(&self.budget, &self.kind, &settlement)?;
        self.finished = true;
        Ok(())
    }

    async fn finish_with_receipt(
        &mut self,
        receipt: &WalAllocationReceipt,
        outcome: RequestWalTailOutcome,
    ) -> Result<(), ClawError> {
        let growth = self.verify_receipt(receipt)?;
        let settlement = self.settlement_attempt(outcome, Some(growth))?;
        let budget = Arc::clone(&self.budget);
        let kind = self.kind.clone();
        tokio::task::spawn_blocking(move || finish_reservation(&budget, &kind, &settlement))
            .await
            .map_err(|error| ClawError::Io(format!("WAL settlement worker failed: {error}")))??;
        self.finished = true;
        Ok(())
    }

    fn finish_blocking(&mut self, outcome: RequestWalTailOutcome) -> Result<(), ClawError> {
        self.ensure_receipt_free_finish()?;
        let settlement = self.settlement_attempt(outcome, None)?;
        finish_reservation(&self.budget, &self.kind, &settlement)?;
        self.finished = true;
        Ok(())
    }

    async fn finish(&mut self, outcome: RequestWalTailOutcome) -> Result<(), ClawError> {
        self.ensure_receipt_free_finish()?;
        let settlement = self.settlement_attempt(outcome, None)?;
        let budget = Arc::clone(&self.budget);
        let kind = self.kind.clone();
        tokio::task::spawn_blocking(move || finish_reservation(&budget, &kind, &settlement))
            .await
            .map_err(|error| ClawError::Io(format!("storage release worker failed: {error}")))??;
        self.finished = true;
        Ok(())
    }

    fn ensure_receipt_free_finish(&self) -> Result<(), ClawError> {
        if self.finished {
            return Err(ClawError::Execution(
                "storage reservation already finished".to_string(),
            ));
        }
        if self.ready_allocation.is_some() || self.wal_expected.is_some() {
            return Err(ClawError::Execution(
                "WAL receipt required to settle reservation".to_string(),
            ));
        }
        Ok(())
    }

    fn settlement_attempt(
        &mut self,
        outcome: RequestWalTailOutcome,
        measured_wal_growth: Option<u64>,
    ) -> Result<Arc<SettlementAttempt>, ClawError> {
        if let Some(settlement) = &self.settlement {
            if settlement.outcome != outcome
                || settlement.measured_wal_growth != measured_wal_growth
            {
                return Err(ClawError::Execution(
                    "storage settlement outcome or WAL measurement changed".to_string(),
                ));
            }
            return Ok(Arc::clone(settlement));
        }
        let settlement = Arc::new(SettlementAttempt {
            outcome,
            measured_wal_growth,
            published: AtomicBool::new(false),
        });
        self.settlement = Some(Arc::clone(&settlement));
        Ok(settlement)
    }
}

fn validate_storage_reservation(
    demands: &[StorageDemand],
    request_trace_id: Option<&str>,
) -> Result<(), ClawError> {
    if !valid_demands(demands) || demands.is_empty() {
        return Err(ClawError::Config("invalid storage reservation".to_string()));
    }
    if let Some(trace_id) = request_trace_id {
        if !valid_identity(trace_id) || !valid_initial_demands(demands) {
            return Err(ClawError::Config(
                "invalid ordinary request reservation".to_string(),
            ));
        }
        wal_from_demands(demands)?;
    }
    Ok(())
}

fn validate_initial_tail(
    trace_id: &str,
    tail: RequestWalTail,
    demands: Option<&[StorageDemand]>,
) -> Result<(), ClawError> {
    if !valid_identity(trace_id)
        || tail_is_empty(tail)
        || demands.is_some_and(|items| !valid_initial_demands(items))
    {
        return Err(ClawError::Config(
            "invalid request tail reservation".to_string(),
        ));
    }
    Ok(())
}

fn validate_tail_consumption(
    trace_id: &str,
    tail: RequestWalTail,
    demands: &[StorageDemand],
) -> Result<(), ClawError> {
    if !valid_identity(trace_id) || tail_is_empty(tail) || !valid_non_wal_demands(demands) {
        return Err(ClawError::Config(
            "invalid request tail consumption".to_string(),
        ));
    }
    Ok(())
}

fn finish_reservation(
    budget: &StorageBudget,
    kind: &ReservationKind,
    settlement: &SettlementAttempt,
) -> Result<(), ClawError> {
    let _guard = budget.lock()?;
    if settlement.published.load(Ordering::Acquire) {
        // Normal startup may create an empty ledger. A published settlement
        // must instead verify the existing canonical file before acknowledging it.
        fs::symlink_metadata(budget.layout.root.join(".claw-storage-ledger.json"))
            .map_err(|error| ClawError::Io(format!("inspect settled storage ledger: {error}")))?;
        let ledger = budget.read_current_ledger()?;
        let id = match kind {
            ReservationKind::Ordinary(id) => id,
            ReservationKind::Tail { allocation_id, .. } => allocation_id,
        };
        if ledger.reservations.contains_key(id)
            || ledger.wal_issued.contains(id)
            || ledger.request_wal_owners.contains_key(id)
            || ledger
                .request_tails
                .values()
                .any(|record| record.in_flight.contains_key(id))
        {
            return Err(ClawError::Execution(
                "published storage settlement still contains its allocation".to_string(),
            ));
        }
        return budget.sync_ledger_directory();
    }
    let mut ledger = budget.read_current_ledger()?;
    match kind {
        ReservationKind::Ordinary(id) => {
            budget.finish_ordinary_in_ledger(&mut ledger, id, settlement.measured_wal_growth)?;
        }
        ReservationKind::Tail {
            trace_id,
            allocation_id,
        } => {
            budget.finish_tail_in_ledger(
                &mut ledger,
                trace_id,
                allocation_id,
                settlement.outcome,
                settlement.measured_wal_growth,
            )?;
        }
    }
    budget.write_ledger_with_settlement(&ledger, Some(settlement))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> StorageLimits {
        let mib = 1024 * 1024;
        StorageLimits {
            volume_bytes: 16 * mib,
            memory_db_bytes: mib,
            graph_db_bytes: mib,
            wal_soft_bytes: mib,
            wal_reserve_bytes: mib,
            backup_temp_bytes: 4 * mib,
            logs_bytes: mib,
            reserve_bytes: 2 * mib,
            max_dedup_entries: 32,
            ..StorageLimits::default()
        }
    }

    fn fixture() -> (tempfile::TempDir, Arc<StorageBudget>, PathBuf) {
        fixture_with_limits(limits())
    }

    fn fixture_with_limits(
        limits: StorageLimits,
    ) -> (tempfile::TempDir, Arc<StorageBudget>, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory = root.join("memory.db");
        let graph = root.join("graph.db");
        fs::write(&memory, []).unwrap();
        fs::write(&graph, []).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let budget = StorageBudget::new(
            root,
            &memory,
            &graph,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        (directory, budget, memory)
    }

    fn fused_memory_demands() -> [StorageDemand; 2] {
        [
            StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 128 * 1024,
            },
            StorageDemand {
                class: StorageClass::MemoryWal,
                bytes: 256 * 1024,
            },
        ]
    }

    fn fused_ledger_preimage(path: &Path) -> Option<Vec<u8>> {
        match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("cannot inspect ledger preimage: {error}"),
        }
    }

    #[tokio::test]
    async fn unchanged_checkpoint_accounting_does_not_republish_ledger() {
        for pending_growth in [0, 4096] {
            let (_directory, budget, _) = fixture();
            budget.reserve_sync(&fused_memory_demands(), None).unwrap();
            if pending_growth != 0 {
                fs::write(append_suffix(&budget.layout.graph, "-wal"), [0; 8192]).unwrap();
                let mut ledger = budget.read_current_ledger().unwrap();
                ledger
                    .pending_main_growth
                    .insert("graph".into(), pending_growth);
                ledger.main_growth_baseline.insert("graph".into(), 0);
                budget.write_ledger(&ledger).unwrap();
            }
            let path = budget.layout.root.join(".claw-storage-ledger.json");
            let probe = budget.layout.root.join("ledger-identity-probe.json");
            let mut original = fs::read(&path).unwrap();
            // A hard link detects replacement without relying on timestamp precision.
            fs::hard_link(&path, &probe).unwrap();

            budget.reconcile_checkpoint_capacity().await.unwrap();

            assert_eq!(fs::read(&path).unwrap(), original);
            original.push(b'\n');
            fs::write(&probe, &original).unwrap();
            assert_eq!(
                fs::read(&path).unwrap(),
                original,
                "unchanged checkpoint accounting replaced the ledger file"
            );
        }
    }

    #[tokio::test]
    async fn checkpoint_accounting_persists_main_growth_and_wal_reduction() {
        let (_directory, budget, _) = fixture();
        let wal = append_suffix(&budget.layout.graph, "-wal");
        fs::write(&wal, [0; 8192]).unwrap();
        let mut ledger = budget.read_current_ledger().unwrap();
        ledger.pending_main_growth.insert("graph".into(), 4096);
        ledger.main_growth_baseline.insert("graph".into(), 0);
        budget.write_ledger(&ledger).unwrap();

        fs::write(&budget.layout.graph, [0; 1024]).unwrap();
        budget.reconcile_checkpoint_capacity().await.unwrap();
        let ledger = budget.read_current_ledger().unwrap();
        assert_eq!(ledger.pending_main_growth.get("graph"), Some(&3072));
        assert_eq!(ledger.main_growth_baseline.get("graph"), Some(&1024));

        fs::write(&wal, [0; 2048]).unwrap();
        budget.reconcile_checkpoint_capacity().await.unwrap();
        let ledger = budget.read_current_ledger().unwrap();
        assert_eq!(ledger.pending_main_growth.get("graph"), Some(&2048));
        assert_eq!(ledger.main_growth_baseline.get("graph"), Some(&1024));

        fs::write(&wal, []).unwrap();
        budget.reconcile_checkpoint_capacity().await.unwrap();
        let ledger = budget.read_current_ledger().unwrap();
        assert!(ledger.pending_main_growth.is_empty());
        assert!(ledger.main_growth_baseline.is_empty());
    }

    #[tokio::test]
    async fn unchanged_checkpoint_accounting_still_rejects_capacity_overflow() {
        let (_directory, budget, memory) = fixture();
        budget.reserve_sync(&fused_memory_demands(), None).unwrap();
        let path = budget.layout.root.join(".claw-storage-ledger.json");
        let original = fs::read(&path).unwrap();
        let oversized = usize::try_from(limits().memory_db_bytes + 1).unwrap();
        fs::write(&memory, vec![0; oversized]).unwrap();

        let error = budget.reconcile_checkpoint_capacity().await.unwrap_err();

        assert!(matches!(error, ClawError::ResourceLimit(_)), "{error}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[tokio::test]
    async fn fused_wal_independent_handoff_is_durable_and_single_use() {
        let (directory, budget, _) = fixture();
        let mut reserved = budget
            .reserve_wal_write(WalWriteScope::Independent, &fused_memory_demands())
            .await
            .unwrap();
        let counts = budget.status().await.unwrap().reservation_records.unwrap();
        assert_eq!(
            counts.ordinary_wal_writes, 1,
            "WAL issuance must be durable before handoff"
        );
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let published = fs::read(&ledger).unwrap();
        assert!(
            reserved.release().await.is_err(),
            "issued WAL requires a real receipt"
        );
        let allocation = reserved.wal_allocation().await.unwrap();
        assert_eq!(allocation.database(), WalDatabase::Memory);
        assert_eq!(allocation.request_trace_id(), None);
        assert_eq!(
            fs::read(&ledger).unwrap(),
            published,
            "handoff must not publish again"
        );
        assert!(reserved.wal_allocation().await.is_err());
        let grant = claw_memory::sqlite_vfs::WalGrant::new(allocation).unwrap();
        grant.finish_unbound().unwrap();
        let receipts = grant.take_receipts().unwrap();
        assert_eq!(receipts.receipts.len(), 1);
        reserved
            .release_with_wal_receipt(&receipts.receipts[0])
            .await
            .unwrap();
        assert_eq!(budget.status().await.unwrap().reservations, 0);
    }

    #[tokio::test]
    async fn fused_wal_initial_and_request_writes_keep_owner_and_future_tail() {
        let (directory, budget, _) = fixture();
        let tail = RequestWalTail {
            memory_bytes: 100_000,
            graph_bytes: 100_000,
        };
        let mut initial = budget
            .reserve_wal_write(
                WalWriteScope::InitialRequest {
                    trace_id: "original".to_string(),
                    tail,
                },
                &fused_memory_demands(),
            )
            .await
            .unwrap();
        let status = budget
            .request_tail_status("original")
            .await
            .unwrap()
            .unwrap();
        assert!(status.in_flight[0].receipt_required);
        assert_eq!(status.remaining, tail);
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let published = fs::read(&ledger).unwrap();
        let allocation = initial.wal_allocation_blocking().unwrap();
        assert_eq!(allocation.request_trace_id(), Some("original"));
        assert_eq!(fs::read(&ledger).unwrap(), published);
        let grant = claw_memory::sqlite_vfs::WalGrant::new(allocation).unwrap();
        grant.finish_unbound().unwrap();
        let receipt = grant.take_receipts().unwrap();
        initial
            .release_with_wal_receipt(&receipt.receipts[0])
            .await
            .unwrap();
        assert_eq!(
            budget
                .request_tail_status("original")
                .await
                .unwrap()
                .unwrap()
                .remaining,
            tail
        );
        let mut ordinary = budget
            .reserve_wal_write(
                WalWriteScope::Request {
                    trace_id: "original".to_string(),
                },
                &fused_memory_demands(),
            )
            .await
            .unwrap();
        assert_eq!(
            budget
                .status()
                .await
                .unwrap()
                .reservation_records
                .unwrap()
                .ordinary_wal_writes,
            1
        );
        let allocation = ordinary.wal_allocation().await.unwrap();
        assert_eq!(allocation.request_trace_id(), Some("original"));
        let grant = claw_memory::sqlite_vfs::WalGrant::new(allocation).unwrap();
        grant.finish_unbound().unwrap();
        let receipt = grant.take_receipts().unwrap();
        ordinary
            .release_with_wal_receipt(&receipt.receipts[0])
            .await
            .unwrap();
        budget.release_request_tail("original").await.unwrap();
        assert_eq!(budget.status().await.unwrap().reservations, 0);
    }

    #[tokio::test]
    async fn fused_wal_replenishment_does_not_recreate_retired_requests() {
        let (directory, budget, _) = fixture();
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let tail = RequestWalTail {
            memory_bytes: 200_000,
            graph_bytes: 0,
        };
        let original = fused_ledger_preimage(&ledger);
        assert!(
            budget
                .replenish_request_tail_and_wal("retired", tail, &[])
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(fused_ledger_preimage(&ledger), original);
        budget.reserve_request_tail("active", tail).await.unwrap();
        let mut writer = budget
            .replenish_request_tail_and_wal("active", tail, &[])
            .await
            .unwrap()
            .unwrap();
        let status = budget.request_tail_status("active").await.unwrap().unwrap();
        assert_eq!(status.in_flight.len(), 1);
        assert!(status.in_flight[0].receipt_required);
        let published = fs::read(&ledger).unwrap();
        let allocation = writer.wal_allocation().await.unwrap();
        assert_eq!(allocation.request_trace_id(), Some("active"));
        assert_eq!(fs::read(&ledger).unwrap(), published);
        budget
            .settle_request_tail_without_acknowledgment("active")
            .await
            .unwrap();
        assert!(
            budget
                .request_tail_status("active")
                .await
                .unwrap()
                .is_some()
        );
        let grant = claw_memory::sqlite_vfs::WalGrant::new(allocation).unwrap();
        grant.finish_unbound().unwrap();
        let receipt = grant.take_receipts().unwrap();
        writer
            .release_with_wal_receipt(&receipt.receipts[0])
            .await
            .unwrap();
        assert!(
            budget
                .request_tail_status("active")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(budget.status().await.unwrap().reservations, 0);
    }

    #[tokio::test]
    async fn fused_wal_rejects_invalid_demands_owner_and_capacity_before_publication() {
        let (directory, budget, _) = fixture();
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let original = fused_ledger_preimage(&ledger);
        for demands in [
            vec![StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 1,
            }],
            vec![
                StorageDemand {
                    class: StorageClass::MemoryWal,
                    bytes: 1,
                },
                StorageDemand {
                    class: StorageClass::GraphWal,
                    bytes: 1,
                },
            ],
            vec![StorageDemand {
                class: StorageClass::MemoryWal,
                bytes: u64::MAX,
            }],
        ] {
            assert!(
                budget
                    .reserve_wal_write(WalWriteScope::Independent, &demands)
                    .await
                    .is_err()
            );
            assert_eq!(fused_ledger_preimage(&ledger), original);
        }
        assert!(
            budget
                .reserve_wal_write(
                    WalWriteScope::Request {
                        trace_id: "missing-owner".to_string(),
                    },
                    &fused_memory_demands()
                )
                .await
                .is_err()
        );
        assert_eq!(fused_ledger_preimage(&ledger), original);
        assert_eq!(budget.status().await.unwrap().reservations, 0);
        // The original reservation-only contract remains usable without a VFS grant.
        let mut plain = budget
            .reserve(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 1,
            }])
            .await
            .unwrap();
        plain.release().await.unwrap();
        assert_eq!(budget.status().await.unwrap().reservations, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fused_wal_publication_survives_waiter_cancellation() {
        let (_directory, budget, memory) = fixture();
        let (published, received) = std::sync::mpsc::channel();
        let (resume, continued) = std::sync::mpsc::channel();
        *budget.wal_write_after_publish.lock().unwrap() = Some(WalWritePublishBarrier {
            published,
            resume: continued,
        });
        let worker = Arc::clone(&budget);
        let waiter = tokio::spawn(async move {
            worker
                .reserve_wal_write(
                    WalWriteScope::InitialRequest {
                        trace_id: "cancelled".to_string(),
                        tail: RequestWalTail {
                            memory_bytes: 100_000,
                            graph_bytes: 0,
                        },
                    },
                    &fused_memory_demands(),
                )
                .await
        });
        let observed = received.recv_timeout(std::time::Duration::from_secs(5));
        waiter.abort();
        let cancelled = waiter.await;
        resume.send(()).unwrap();
        observed.unwrap();
        assert!(matches!(cancelled, Err(error) if error.is_cancelled()));
        let status = budget
            .request_tail_status("cancelled")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.in_flight.len(), 1);
        assert!(status.in_flight[0].receipt_required);
        assert!(budget.release_request_tail("cancelled").await.is_err());
        assert_eq!(
            fs::metadata(memory).unwrap().len(),
            0,
            "cancelled caller must not start SQLite"
        );
    }

    #[tokio::test]
    async fn fused_wal_grant_rejects_wrong_database_and_owner_without_releasing_evidence() {
        let (_directory, budget, _) = fixture();
        budget
            .reserve_request_tail(
                "owner",
                RequestWalTail {
                    memory_bytes: 100_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        for (database, owner) in [
            (WalDatabase::Graph, Some("owner")),
            (WalDatabase::Memory, Some("other")),
        ] {
            let guard = budget
                .reserve_wal_write(
                    WalWriteScope::Request {
                        trace_id: "owner".to_string(),
                    },
                    &fused_memory_demands(),
                )
                .await
                .unwrap();
            assert!(
                claw_memory::sqlite::ManagedWalReservation::new(guard, database, owner)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            budget
                .status()
                .await
                .unwrap()
                .reservation_records
                .unwrap()
                .ordinary_wal_writes,
            2
        );
        assert!(budget.release_request_tail("owner").await.is_err());
    }

    #[tokio::test]
    async fn fused_wal_settles_real_sqlite_transaction_and_keeps_unknown_io_reserved() {
        use claw_memory::sqlite::{ManagedWalOutcome, ManagedWalReservation};
        use sqlx::{Connection, sqlite::SqliteConnectOptions};
        let (_directory, budget, memory) = fixture();
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory,
            WalDatabase::Memory,
            budget.layout.limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let guard = budget
            .reserve_wal_write(WalWriteScope::Independent, &fused_memory_demands())
            .await
            .unwrap();
        let mut reserved = ManagedWalReservation::new(guard, WalDatabase::Memory, None)
            .await
            .unwrap();
        let (options, bootstrap) = vfs
            .bootstrap_options(
                SqliteConnectOptions::new()
                    .filename(&memory)
                    .create_if_missing(true),
                reserved.grant(),
            )
            .unwrap();
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&mut connection)
            .await
            .unwrap();
        let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("CREATE TABLE fused_test (value TEXT)")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query("INSERT INTO fused_test VALUES ('actual')")
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        let wal_path = memory.with_file_name("memory.db-wal");
        assert!(fs::metadata(&wal_path).unwrap().len() > 0);
        vfs.unbind(&mut connection, reserved.grant()).await.unwrap();
        reserved.settle(ManagedWalOutcome::Committed).await.unwrap();
        assert_eq!(budget.status().await.unwrap().reservations, 0);
        let value: String = sqlx::query_scalar("SELECT value FROM fused_test")
            .fetch_one(&mut connection)
            .await
            .unwrap();
        assert_eq!(value, "actual");
        drop(bootstrap);
        connection.close().await.unwrap();
        // An unknown writer never produces a receipt and cannot free its promise.
        let mut unknown = budget
            .reserve_wal_write(WalWriteScope::Independent, &fused_memory_demands())
            .await
            .unwrap();
        drop(unknown.wal_allocation().await.unwrap());
        assert!(unknown.commit().await.is_err());
        assert!(unknown.release().await.is_err());
        assert_eq!(
            budget
                .status()
                .await
                .unwrap()
                .reservation_records
                .unwrap()
                .ordinary_wal_writes,
            1
        );
    }

    #[tokio::test]
    async fn ledger_io_failure_preserves_original_receipt_and_explicit_retry() {
        use claw_memory::sqlite_vfs::{WalGrant, WalVfsDatabase};
        use sqlx::{Connection, sqlite::SqliteConnectOptions};
        // This injects syscall errors; it does not simulate a device or power loss.
        for stage in [
            "file-sync",
            "rename",
            #[cfg(unix)]
            "directory-sync",
        ] {
            let (_directory, budget, memory) = fixture();
            let tail = RequestWalTail {
                memory_bytes: 512 * 1024,
                graph_bytes: 0,
            };
            budget.reserve_request_tail("trace", tail).await.unwrap();
            let mut reservation = budget
                .replenish_request_tail_and_wal(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 256 * 1024,
                        graph_bytes: 0,
                    },
                    &[],
                )
                .await
                .unwrap()
                .unwrap();
            let allocation = reservation.wal_allocation().await.unwrap();
            assert_eq!(allocation.request_trace_id(), Some("trace"));
            let grant = WalGrant::new(allocation).unwrap();
            let vfs = WalVfsDatabase::register(
                &memory,
                WalDatabase::Memory,
                budget.layout.limits.wal_per_database_hard_bytes,
            )
            .unwrap();
            let (options, bootstrap) = vfs
                .bootstrap_options(
                    SqliteConnectOptions::new()
                        .filename(&memory)
                        .create_if_missing(true),
                    Arc::clone(&grant),
                )
                .unwrap();
            let mut connection = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            sqlx::query("PRAGMA journal_mode=WAL")
                .execute(&mut connection)
                .await
                .unwrap();
            let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("CREATE TABLE receipt_retry (value TEXT)")
                .execute(&mut *transaction)
                .await
                .unwrap();
            sqlx::query("INSERT INTO receipt_retry VALUES ('actual')")
                .execute(&mut *transaction)
                .await
                .unwrap();
            transaction.commit().await.unwrap();
            vfs.unbind(&mut connection, Arc::clone(&grant))
                .await
                .unwrap();
            let receipts = grant.take_receipts().unwrap();
            assert_eq!(receipts.receipts.len(), 1);
            let receipt = &receipts.receipts[0];
            assert!(receipt.net_growth_bytes() > 0);
            let value: String = sqlx::query_scalar("SELECT value FROM receipt_retry")
                .fetch_one(&mut connection)
                .await
                .unwrap();
            assert_eq!(value, "actual");
            drop(bootstrap);
            connection.close().await.unwrap();

            let path = budget.layout.root.join(".claw-storage-ledger.json");
            let before = fs::read(&path).unwrap();
            assert!(matches!(
                budget.finish_tail_sync(
                    "other-owner",
                    receipt.allocation_id(),
                    RequestWalTailOutcome::Committed,
                    Some(receipt.net_growth_bytes()),
                ),
                Err(ClawError::NotFound(_))
            ));
            assert_eq!(fs::read(&path).unwrap(), before);
            *budget.ledger_io_fail_once.lock().unwrap() = Some(stage);
            let first = reservation.commit_with_wal_receipt(receipt).await;
            assert!(
                matches!(first, Err(ClawError::Io(ref message))
                    if message.contains("injected ledger") && message.contains(stage)),
                "expected injected {stage} error, got {first:?}"
            );
            assert!(budget.ledger_io_fail_once.lock().unwrap().is_none());
            let failed = fs::read(&path).unwrap();
            if stage == "directory-sync" {
                assert_ne!(failed, before);
            } else {
                assert_eq!(failed, before);
            }
            reservation
                .commit_with_wal_receipt(receipt)
                .await
                .unwrap_or_else(|error| panic!("same receipt retry after {stage}: {error}"));
            let settled = budget.request_tail_status("trace").await.unwrap().unwrap();
            assert!(settled.in_flight.is_empty());
            assert_eq!(
                settled.remaining.memory_bytes,
                tail.memory_bytes - receipt.net_growth_bytes(),
                "refund must occur exactly once after {stage}"
            );
            let after = fs::read(&path).unwrap();
            assert!(reservation.commit_with_wal_receipt(receipt).await.is_err());
            assert!(matches!(
                budget.finish_tail_sync(
                    "trace",
                    receipt.allocation_id(),
                    RequestWalTailOutcome::Committed,
                    Some(receipt.net_growth_bytes()),
                ),
                Err(ClawError::NotFound(_))
            ));
            assert_eq!(fs::read(&path).unwrap(), after);
            budget.release_request_tail("trace").await.unwrap();
        }
    }

    #[tokio::test]
    async fn ledger_io_failure_never_delivers_an_unpublished_wal_grant() {
        for stage in [
            "file-sync",
            "rename",
            #[cfg(unix)]
            "directory-sync",
        ] {
            let (_directory, budget, memory) = fixture();
            let tail = RequestWalTail {
                memory_bytes: 200_000,
                graph_bytes: 0,
            };
            let write = RequestWalTail {
                memory_bytes: 50_000,
                graph_bytes: 0,
            };
            budget.reserve_request_tail("trace", tail).await.unwrap();
            let path = budget.layout.root.join(".claw-storage-ledger.json");
            let before = fs::read(&path).unwrap();
            *budget.ledger_io_fail_once.lock().unwrap() = Some(stage);
            let result = budget
                .replenish_request_tail_and_wal("trace", write, &[])
                .await;
            assert!(
                matches!(result, Err(ClawError::Io(ref message))
                    if message.contains("injected ledger") && message.contains(stage)),
                "{stage} must fail before returning a reservation"
            );
            assert!(budget.ledger_io_fail_once.lock().unwrap().is_none());
            assert!(!memory.with_file_name("memory.db-wal").exists());
            let published = fs::read(&path).unwrap();
            let ledger = budget.read_current_ledger().unwrap();
            let record = &ledger.request_tails["trace"];
            if stage == "directory-sync" {
                assert_ne!(published, before);
                assert_eq!(
                    record.remaining.memory_bytes,
                    tail.memory_bytes - write.memory_bytes
                );
                assert_eq!(record.in_flight.len(), 1);
                let (id, allocation) = record.in_flight.first_key_value().unwrap();
                assert!(allocation.receipt_required);
                assert!(matches!(
                    budget.finish_tail_sync("trace", id, RequestWalTailOutcome::RolledBack, None),
                    Err(ClawError::Execution(ref message))
                        if message == "WAL receipt required to settle request tail"
                ));
            } else {
                assert_eq!(published, before);
                assert_eq!(record.remaining, tail);
                assert!(record.in_flight.is_empty());
                let orphan_bytes: u64 = fs::read_dir(&budget.layout.root)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        path.file_name().is_some_and(|name| {
                            let name = name.to_string_lossy();
                            name.starts_with(".claw-storage-") && name.ends_with(".tmp")
                        })
                    })
                    .map(|path| fs::metadata(path).unwrap().len())
                    .sum();
                assert!(orphan_bytes > 0);
                assert!(budget.status().await.unwrap().unknown_bytes >= orphan_bytes);
            }
            assert_eq!(fs::read(&path).unwrap(), published);
        }
    }

    fn settlement_reservation(budget: &Arc<StorageBudget>, tail: bool, wal: bool) -> Reservation {
        let kind = if tail {
            budget
                .reserve_tail_sync(
                    "owner",
                    RequestWalTail {
                        memory_bytes: 200_000,
                        graph_bytes: 0,
                    },
                    None,
                )
                .unwrap();
            let write = RequestWalTail {
                memory_bytes: 50_000,
                graph_bytes: 0,
            };
            if wal {
                return budget
                    .replenish_request_tail_and_wal_sync("owner", write, &[])
                    .unwrap()
                    .unwrap();
            }
            ReservationKind::Tail {
                trace_id: "owner".into(),
                allocation_id: budget
                    .consume_tail_sync("owner", write, None, &[])
                    .unwrap()
                    .unwrap(),
            }
        } else if wal {
            return budget
                .reserve_wal_write_sync(WalWriteScope::Independent, &fused_memory_demands())
                .unwrap();
        } else {
            ReservationKind::Ordinary(
                budget
                    .reserve_sync(
                        &[StorageDemand {
                            class: StorageClass::LogsAndAudit,
                            bytes: 1,
                        }],
                        None,
                    )
                    .unwrap(),
            )
        };
        Reservation {
            budget: Arc::clone(budget),
            kind,
            finished: false,
            wal_expected: None,
            ready_allocation: None,
            settlement: None,
        }
    }

    fn unstarted_wal_receipt(reservation: &mut Reservation) -> WalAllocationReceipt {
        let grant =
            claw_memory::sqlite_vfs::WalGrant::new(reservation.wal_allocation_blocking().unwrap())
                .unwrap();
        // The VFS proves that no worker ever claimed this allocation.
        grant.finish_unbound().unwrap();
        let mut receipts = grant.take_receipts().unwrap().receipts;
        assert_eq!(receipts.len(), 1);
        receipts.remove(0)
    }

    async fn settle_for_test(
        reservation: &mut Reservation,
        receipt: Option<&WalAllocationReceipt>,
        outcome: RequestWalTailOutcome,
        blocking: bool,
    ) -> Result<(), ClawError> {
        match (receipt, blocking) {
            (Some(receipt), true) => reservation.finish_with_receipt_blocking(receipt, outcome),
            (Some(receipt), false) => reservation.finish_with_receipt(receipt, outcome).await,
            (None, true) => reservation.finish_blocking(outcome),
            (None, false) => reservation.finish(outcome).await,
        }
    }

    #[tokio::test]
    async fn ledger_settlement_retry_preserves_frozen_outcome_and_current_canonical() {
        use RequestWalTailOutcome::{Committed, RolledBack};
        // Tail/ordinary, receipt/no receipt, async/blocking and both outcomes.
        for (tail, wal, blocking, outcome) in [
            (false, false, false, Committed),
            (false, false, false, RolledBack),
            (false, false, true, Committed),
            (false, false, true, RolledBack),
            (false, true, false, Committed),
            (false, true, false, RolledBack),
            (false, true, true, Committed),
            (false, true, true, RolledBack),
            (true, false, false, Committed),
            (true, false, false, RolledBack),
            (true, false, true, Committed),
            (true, false, true, RolledBack),
            (true, true, false, Committed),
            (true, true, false, RolledBack),
            (true, true, true, Committed),
            (true, true, true, RolledBack),
        ] {
            for stage in [
                "file-sync",
                "rename",
                #[cfg(unix)]
                "directory-sync",
            ] {
                let (_directory, budget, _) = fixture();
                let mut reservation = settlement_reservation(&budget, tail, wal);
                let receipt = if wal {
                    // A receipt-free probe must not freeze an attempt or consume its ready grant.
                    assert!(reservation.release_blocking().is_err());
                    assert!(reservation.settlement.is_none());
                    let receipt = unstarted_wal_receipt(&mut reservation);
                    assert!(reservation.release().await.is_err());
                    assert!(reservation.settlement.is_none());
                    let wrong = WalAllocation::from_persisted(
                        "wrong-allocation".into(),
                        WalDatabase::Memory,
                        1,
                        1,
                    )
                    .unwrap()
                    .receipt_from_vfs(0)
                    .unwrap();
                    assert!(
                        reservation
                            .finish_with_receipt_blocking(&wrong, outcome)
                            .is_err()
                    );
                    assert!(reservation.settlement.is_none());
                    Some(receipt)
                } else {
                    None
                };
                let path = budget.layout.root.join(".claw-storage-ledger.json");
                *budget.ledger_io_fail_once.lock().unwrap() = Some(stage);
                let first =
                    settle_for_test(&mut reservation, receipt.as_ref(), outcome, blocking).await;
                assert!(matches!(first, Err(ClawError::Io(ref message))
                    if message.contains("injected ledger") && message.contains(stage)));
                assert!(!reservation.finished);
                let attempt = Arc::clone(reservation.settlement.as_ref().unwrap());
                assert_eq!(
                    attempt.published.load(Ordering::Acquire),
                    stage == "directory-sync"
                );
                assert!(reservation.wal_allocation_blocking().is_err());
                assert!(reservation.wal_allocation().await.is_err());
                let failed = fs::read(&path).unwrap();
                let other = if outcome == Committed {
                    RolledBack
                } else {
                    Committed
                };
                assert!(
                    settle_for_test(&mut reservation, receipt.as_ref(), other, blocking)
                        .await
                        .is_err()
                );
                // A zero VFS measurement is distinct from no measurement.
                assert!(
                    reservation
                        .settlement_attempt(outcome, if wal { None } else { Some(0) })
                        .is_err()
                );
                if let Some(receipt) = &receipt {
                    let changed = WalAllocation::from_persisted(
                        receipt.allocation_id().into(),
                        receipt.database(),
                        1,
                        1,
                    )
                    .unwrap()
                    .receipt_from_vfs(1)
                    .unwrap();
                    assert!(
                        reservation
                            .finish_with_receipt_blocking(&changed, outcome)
                            .is_err()
                    );
                }
                assert!(Arc::ptr_eq(
                    &attempt,
                    reservation.settlement.as_ref().unwrap()
                ));
                assert_eq!(fs::read(&path).unwrap(), failed);
                if stage == "directory-sync" {
                    *budget.ledger_io_fail_once.lock().unwrap() = Some(stage);
                    assert!(matches!(
                        settle_for_test(&mut reservation, receipt.as_ref(), outcome, blocking)
                            .await,
                        Err(ClawError::Io(_))
                    ));
                    assert_eq!(fs::read(&path).unwrap(), failed);
                }
                settle_for_test(&mut reservation, receipt.as_ref(), outcome, blocking)
                    .await
                    .unwrap();
                assert!(reservation.finished);
                let settled = fs::read(&path).unwrap();
                assert!(
                    settle_for_test(&mut reservation, receipt.as_ref(), outcome, blocking)
                        .await
                        .is_err()
                );
                assert_eq!(fs::read(&path).unwrap(), settled);
                if tail {
                    let status = budget.request_tail_status("owner").await.unwrap().unwrap();
                    assert!(status.in_flight.is_empty());
                    assert_eq!(
                        status.remaining.memory_bytes,
                        if wal || outcome == RolledBack {
                            200_000
                        } else {
                            150_000
                        }
                    );
                    budget.release_request_tail("owner").await.unwrap();
                }
                assert_eq!(budget.status().await.unwrap().reservations, 0);
            }
        }
    }

    #[tokio::test]
    async fn ledger_settlement_retry_rejects_missing_or_conflicting_canonical() {
        for (tail, wal) in [(false, false), (false, true), (true, false), (true, true)] {
            let (_directory, budget, _) = fixture();
            let mut reservation = settlement_reservation(&budget, tail, wal);
            let receipt = wal.then(|| unstarted_wal_receipt(&mut reservation));
            let path = budget.layout.root.join(".claw-storage-ledger.json");
            let before = fs::read(&path).unwrap();
            let attempt = reservation
                .settlement_attempt(
                    RequestWalTailOutcome::Committed,
                    receipt.as_ref().map(WalAllocationReceipt::net_growth_bytes),
                )
                .unwrap();
            // Model a completed worker whose waiting future did not mark its guard finished.
            finish_reservation(&budget, &reservation.kind, &attempt).unwrap();
            assert!(attempt.published.load(Ordering::Acquire));
            assert!(!reservation.finished);
            let peer = StorageBudget::new(
                &budget.layout.root,
                &budget.layout.memory,
                &budget.layout.graph,
                &budget.layout.memory_backups,
                &budget.layout.graph_backups,
                &budget.layout.logs,
                budget.layout.limits,
            )
            .unwrap();
            let mut other = peer
                .reserve_blocking(&[StorageDemand {
                    class: StorageClass::LogsAndAudit,
                    bytes: 7,
                }])
                .unwrap();
            let current = fs::read(&path).unwrap();
            for condition in [
                "missing",
                "malformed",
                "wrong-layout",
                "original-allocation",
            ] {
                match condition {
                    "missing" => fs::remove_file(&path).unwrap(),
                    "malformed" => fs::write(&path, b"{").unwrap(),
                    "wrong-layout" => {
                        let mut ledger: serde_json::Value =
                            serde_json::from_slice(&current).unwrap();
                        ledger["layout"]["root"] =
                            serde_json::to_value(budget.layout.root.join("different-root"))
                                .unwrap();
                        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
                    }
                    "original-allocation" => fs::write(&path, &before).unwrap(),
                    _ => unreachable!(),
                }
                let invalid = fs::read(&path).ok();
                assert!(
                    settle_for_test(
                        &mut reservation,
                        receipt.as_ref(),
                        RequestWalTailOutcome::Committed,
                        false,
                    )
                    .await
                    .is_err(),
                    "published retry accepted {condition}"
                );
                assert!(!reservation.finished);
                assert_eq!(fs::read(&path).ok(), invalid);
                assert!(attempt.published.load(Ordering::Acquire));
                fs::write(&path, &current).unwrap();
            }
            settle_for_test(
                &mut reservation,
                receipt.as_ref(),
                RequestWalTailOutcome::Committed,
                false,
            )
            .await
            .unwrap();
            assert_eq!(fs::read(&path).unwrap(), current);
            assert_eq!(
                peer.status().await.unwrap().reserved_bytes,
                if !tail {
                    7
                } else if wal {
                    200_007
                } else {
                    150_007
                }
            );
            other.release_blocking().unwrap();
            if tail {
                budget.release_request_tail("owner").await.unwrap();
            }
            assert_eq!(peer.status().await.unwrap().reservations, 0);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ledger_settlement_retry_survives_cancelled_waiter() {
        for (tail, wal, outcome) in [
            (false, false, RequestWalTailOutcome::Committed),
            (true, true, RequestWalTailOutcome::RolledBack),
        ] {
            let (_directory, budget, _) = fixture();
            let mut reservation = settlement_reservation(&budget, tail, wal);
            let receipt = wal.then(|| unstarted_wal_receipt(&mut reservation));
            let (published_tx, published_rx) = std::sync::mpsc::channel();
            let (resume_tx, resume_rx) = std::sync::mpsc::channel();
            *budget.ledger_after_rename.lock().unwrap() = Some(WalWritePublishBarrier {
                published: published_tx,
                resume: resume_rx,
            });
            let mut pending = Box::pin(settle_for_test(
                &mut reservation,
                receipt.as_ref(),
                outcome,
                false,
            ));
            let reached = tokio::select! {
                result = &mut pending => Err(format!("settlement missed its barrier: {result:?}")),
                result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        match published_rx.try_recv() {
                            Ok(()) => return Ok(()),
                            Err(std::sync::mpsc::TryRecvError::Empty) => {
                                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                            }
                            Err(error) => return Err(error.to_string()),
                        }
                    }
                }) => result.map_err(|error| error.to_string()).and_then(|result| result),
            };
            // Drop only the borrowing future; its worker and the original guard survive.
            drop(pending);
            let attempt = reservation.settlement.as_ref().map(Arc::clone);
            let resumed = resume_tx.send(());
            // The guard and this test own the remaining two references only
            // after the detached worker has returned and dropped its attempt.
            let drained = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                if let Some(attempt) = &attempt {
                    while Arc::strong_count(attempt) > 2 {
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                }
            })
            .await;
            assert!(reached.is_ok(), "{}", reached.unwrap_err());
            resumed.unwrap();
            drained.unwrap();
            assert!(!reservation.finished);
            assert!(
                reservation
                    .settlement
                    .as_ref()
                    .unwrap()
                    .published
                    .load(Ordering::Acquire)
            );
            let path = budget.layout.root.join(".claw-storage-ledger.json");
            let published = fs::read(&path).unwrap();
            // Acquiring the same accounting/OS locks also drains the detached worker.
            settle_for_test(&mut reservation, receipt.as_ref(), outcome, false)
                .await
                .unwrap();
            assert!(reservation.finished);
            assert_eq!(fs::read(&path).unwrap(), published);
            if tail {
                let status = budget.request_tail_status("owner").await.unwrap().unwrap();
                assert!(status.in_flight.is_empty());
                assert_eq!(status.remaining.memory_bytes, 200_000);
                budget.release_request_tail("owner").await.unwrap();
            }
            assert_eq!(budget.status().await.unwrap().reservations, 0);
        }
    }

    #[tokio::test]
    async fn recovered_tail_settlement_retains_owner_and_explicit_retry() {
        for stage in [
            "file-sync",
            "rename",
            #[cfg(unix)]
            "directory-sync",
        ] {
            let (_directory, budget, _) = fixture();
            let reservation = settlement_reservation(&budget, true, false);
            let ReservationKind::Tail { allocation_id, .. } = &reservation.kind else {
                panic!("expected a request-tail reservation");
            };
            let id = allocation_id.clone();
            let layout = budget.layout.clone();
            assert!(matches!(
                budget
                    .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
                    .await,
                Err(ClawError::Busy { ref scope, .. }) if scope == "request_tail_recovery"
            ));
            assert!(budget.recoverable.lock().unwrap().is_empty());
            drop(reservation);
            drop(budget);
            // Every original writer is gone before reopening grants recovery eligibility.
            let budget = StorageBudget::new(
                &layout.root,
                &layout.memory,
                &layout.graph,
                &layout.memory_backups,
                &layout.graph_backups,
                &layout.logs,
                layout.limits,
            )
            .unwrap();
            let status = budget.request_tail_status("owner").await.unwrap().unwrap();
            assert_eq!(status.in_flight.len(), 1);
            assert_eq!(status.in_flight[0].allocation_id, id);
            assert!(status.in_flight[0].recovery_eligible);
            assert!(!status.in_flight[0].receipt_required);
            let path = layout.root.join(".claw-storage-ledger.json");
            let before = fs::read(&path).unwrap();
            assert!(
                budget
                    .recover_request_tail_step(
                        "wrong-owner",
                        &id,
                        RequestWalTailOutcome::RolledBack
                    )
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&path).unwrap(), before);
            assert!(budget.recoverable.lock().unwrap()[&id].settlement.is_none());
            *budget.ledger_io_fail_once.lock().unwrap() = Some(stage);
            let first = budget
                .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
                .await;
            assert!(matches!(first, Err(ClawError::Io(ref message))
                if message.contains("injected ledger") && message.contains(stage)));
            let failed = fs::read(&path).unwrap();
            if stage == "directory-sync" {
                assert_ne!(failed, before);
            } else {
                assert_eq!(failed, before);
            }
            let attempt = Arc::clone(
                budget.recoverable.lock().unwrap()[&id]
                    .settlement
                    .as_ref()
                    .unwrap(),
            );
            assert!(
                budget
                    .recover_request_tail_step(
                        "wrong-owner",
                        &id,
                        RequestWalTailOutcome::RolledBack
                    )
                    .await
                    .is_err()
            );
            assert!(
                budget
                    .recover_request_tail_step("owner", &id, RequestWalTailOutcome::Committed)
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&path).unwrap(), failed);
            assert!(Arc::ptr_eq(
                &attempt,
                budget.recoverable.lock().unwrap()[&id]
                    .settlement
                    .as_ref()
                    .unwrap(),
            ));
            budget
                .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
                .await
                .unwrap_or_else(|error| panic!("same recovery retry after {stage}: {error}"));
            let status = budget.request_tail_status("owner").await.unwrap().unwrap();
            assert!(status.in_flight.is_empty());
            assert_eq!(status.remaining.memory_bytes, 200_000);
            assert!(!budget.recoverable.lock().unwrap().contains_key(&id));
            let settled = fs::read(&path).unwrap();
            assert!(
                budget
                    .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&path).unwrap(), settled);
            budget.release_request_tail("owner").await.unwrap();
        }

        let (_directory, budget, _) = fixture();
        let reservation = settlement_reservation(&budget, true, true);
        let ReservationKind::Tail { allocation_id, .. } = &reservation.kind else {
            panic!("expected a request-tail reservation");
        };
        let id = allocation_id.clone();
        let layout = budget.layout.clone();
        drop(reservation);
        drop(budget);
        let budget = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        let path = layout.root.join(".claw-storage-ledger.json");
        let before = fs::read(&path).unwrap();
        assert!(matches!(
            budget
                .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
                .await,
            Err(ClawError::Execution(ref message))
                if message == "WAL receipt required to settle request tail"
        ));
        assert!(budget.recoverable.lock().unwrap()[&id].settlement.is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recovered_tail_settlement_retry_survives_cancelled_waiter() {
        let (_directory, budget, _) = fixture();
        let reservation = settlement_reservation(&budget, true, false);
        let ReservationKind::Tail { allocation_id, .. } = &reservation.kind else {
            panic!("expected a request-tail reservation");
        };
        let id = allocation_id.clone();
        let layout = budget.layout.clone();
        let path = layout.root.join(".claw-storage-ledger.json");
        let before = fs::read(&path).unwrap();
        drop(reservation);
        drop(budget);
        let budget = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        let (published_tx, published_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        *budget.ledger_after_rename.lock().unwrap() = Some(WalWritePublishBarrier {
            published: published_tx,
            resume: resume_rx,
        });
        let mut pending = Box::pin(budget.recover_request_tail_step(
            "owner",
            &id,
            RequestWalTailOutcome::RolledBack,
        ));
        let reached = tokio::select! {
            result = &mut pending => Err(format!("recovery missed its barrier: {result:?}")),
            result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    match published_rx.try_recv() {
                        Ok(()) => return Ok(()),
                        Err(std::sync::mpsc::TryRecvError::Empty) => {
                            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                }
            }) => result.map_err(|error| error.to_string()).and_then(|result| result),
        };
        drop(pending);
        let attempt = budget.recoverable.lock().ok().and_then(|recoverable| {
            recoverable
                .get(&id)
                .and_then(|entry| entry.settlement.as_ref().map(Arc::clone))
        });
        // Release the worker before any assertion can leave it blocked.
        let resumed = resume_tx.send(());
        let drained = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            if let Some(attempt) = &attempt {
                while Arc::strong_count(attempt) > 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            }
        })
        .await;
        assert!(reached.is_ok(), "{}", reached.unwrap_err());
        resumed.unwrap();
        drained.unwrap();
        let attempt = attempt.unwrap();
        assert!(attempt.published.load(Ordering::Acquire));
        assert!(Arc::ptr_eq(
            &attempt,
            budget.recoverable.lock().unwrap()[&id]
                .settlement
                .as_ref()
                .unwrap(),
        ));
        let published = fs::read(&path).unwrap();
        assert!(
            budget
                .recover_request_tail_step("wrong-owner", &id, RequestWalTailOutcome::RolledBack)
                .await
                .is_err()
        );
        assert!(
            budget
                .recover_request_tail_step("owner", &id, RequestWalTailOutcome::Committed)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), published);

        let peer = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        let mut other = peer
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::LogsAndAudit,
                bytes: 7,
            }])
            .unwrap();
        let current = fs::read(&path).unwrap();
        for condition in ["missing", "malformed", "original-allocation"] {
            match condition {
                "missing" => fs::remove_file(&path).unwrap(),
                "malformed" => fs::write(&path, b"{").unwrap(),
                "original-allocation" => fs::write(&path, &before).unwrap(),
                _ => unreachable!(),
            }
            let invalid = fs::read(&path).ok();
            assert!(
                budget
                    .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
                    .await
                    .is_err(),
                "published recovery retry accepted {condition}"
            );
            assert_eq!(fs::read(&path).ok(), invalid);
            assert!(Arc::ptr_eq(
                &attempt,
                budget.recoverable.lock().unwrap()[&id]
                    .settlement
                    .as_ref()
                    .unwrap(),
            ));
            fs::write(&path, &current).unwrap();
        }
        budget
            .recover_request_tail_step("owner", &id, RequestWalTailOutcome::RolledBack)
            .await
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), current);
        assert!(!budget.recoverable.lock().unwrap().contains_key(&id));
        let status = budget.request_tail_status("owner").await.unwrap().unwrap();
        assert!(status.in_flight.is_empty());
        assert_eq!(status.remaining.memory_bytes, 200_000);
        assert_eq!(peer.status().await.unwrap().reserved_bytes, 200_007);
        other.release_blocking().unwrap();
        budget.release_request_tail("owner").await.unwrap();
        assert_eq!(peer.status().await.unwrap().reservations, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fused_wal_process_kill_keeps_issued_recovery_boundary() {
        const CHILD_ROOT: &str = "CLAW_FUSED_WAL_KILL_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let budget = StorageBudget::new(
                &root,
                &root.join("memory.db"),
                &root.join("graph.db"),
                &root.join("memory-backups"),
                &root.join("graph-backups"),
                &root.join("logs"),
                limits(),
            )
            .unwrap();
            let _reservation = budget
                .reserve_wal_write_sync(
                    WalWriteScope::InitialRequest {
                        trace_id: "killed".to_string(),
                        tail: RequestWalTail {
                            memory_bytes: 100_000,
                            graph_bytes: 0,
                        },
                    },
                    &fused_memory_demands(),
                )
                .unwrap();
            let mut marker = File::create(root.join("wal-published.marker")).unwrap();
            marker.write_all(b"published").unwrap();
            marker.sync_all().unwrap();
            loop {
                std::thread::park();
            }
        }
        let (directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        drop(budget);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage_budget::tests::fused_wal_process_kill_keeps_issued_recovery_boundary",
            ])
            .env(CHILD_ROOT, directory.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        while !directory.path().join("wal-published.marker").exists()
            && started.elapsed() < std::time::Duration::from_secs(5)
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let published = directory.path().join("wal-published.marker").exists();
        let killed = child.kill();
        let exited = child.wait();
        assert!(published, "child never reached the durable boundary");
        killed.unwrap();
        assert!(!exited.unwrap().success());
        let reopened = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        let current = reopened
            .request_tail_status("killed")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.in_flight.len(), 1);
        assert!(current.in_flight[0].receipt_required);
        assert!(current.in_flight[0].recovery_eligible);
        assert!(
            reopened
                .recover_request_tail_step(
                    "killed",
                    &current.in_flight[0].allocation_id,
                    RequestWalTailOutcome::RolledBack
                )
                .await
                .is_err()
        );
        assert_eq!(
            reopened
                .request_tail_status("killed")
                .await
                .unwrap()
                .unwrap(),
            current
        );
    }

    #[tokio::test]
    async fn exclusive_restart_retires_local_backups_and_preserves_recovery_records() {
        let (_directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        let local = budget
            .reserve_sync(
                &[StorageDemand {
                    class: StorageClass::BackupsAndTemporary,
                    bytes: 8192,
                }],
                None,
            )
            .unwrap();
        let partial = layout.graph_backups.join("interrupted.sqlite3");
        fs::write(&partial, vec![0_u8; 4096]).unwrap();
        for class in [
            StorageClass::MemoryDatabase,
            StorageClass::GraphDatabase,
            StorageClass::MediaFiles,
            StorageClass::LogsAndAudit,
        ] {
            budget
                .reserve_sync(&[StorageDemand { class, bytes: 128 }], None)
                .unwrap();
        }
        budget
            .reserve_sync(
                &[
                    StorageDemand {
                        class: StorageClass::BackupsAndTemporary,
                        bytes: 128,
                    },
                    StorageDemand {
                        class: StorageClass::MediaFiles,
                        bytes: 128,
                    },
                ],
                None,
            )
            .unwrap();
        budget
            .reserve_request_tail(
                "protected-trace",
                RequestWalTail {
                    memory_bytes: 8192,
                    graph_bytes: 8192,
                },
            )
            .await
            .unwrap();
        let wal = budget
            .reserve_sync(
                &[StorageDemand {
                    class: StorageClass::MemoryWal,
                    bytes: 128,
                }],
                Some("protected-trace"),
            )
            .unwrap();
        budget
            .issue_wal_allocation_sync(&ReservationKind::Ordinary(wal))
            .unwrap();
        let mut expected = budget.read_current_ledger().unwrap();
        expected.reservations.remove(&local).unwrap();
        let expected = serde_json::to_value(expected).unwrap();
        drop(budget);
        for _ in 0..2 {
            let reopened = StorageBudget::new(
                &layout.root,
                &layout.memory,
                &layout.graph,
                &layout.memory_backups,
                &layout.graph_backups,
                &layout.logs,
                layout.limits,
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(reopened.read_current_ledger().unwrap()).unwrap(),
                expected
            );
            let status = reopened.status().await.unwrap();
            assert_eq!(
                status.backup_temp_bytes, 4096,
                "partial files remain accounted"
            );
            assert_eq!(status.reservation_records.unwrap().ordinary_reservations, 6);
            assert_eq!(fs::metadata(&partial).unwrap().len(), 4096);
            drop(reopened);
        }
    }

    #[tokio::test]
    async fn shared_restart_keeps_live_local_backup_reservation() {
        let (_directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        let local = budget
            .reserve_sync(
                &[StorageDemand {
                    class: StorageClass::BackupsAndTemporary,
                    bytes: 8192,
                }],
                None,
            )
            .unwrap();
        let ledger_path = layout.root.join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        let shared = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        assert_eq!(fs::read(&ledger_path).unwrap(), before);
        assert_eq!(
            shared
                .status()
                .await
                .unwrap()
                .reservation_records
                .unwrap()
                .ordinary_reservations,
            1
        );
        finish_reservation(
            &budget,
            &ReservationKind::Ordinary(local),
            &SettlementAttempt {
                outcome: RequestWalTailOutcome::Committed,
                measured_wal_growth: None,
                published: AtomicBool::new(false),
            },
        )
        .unwrap();
        assert_eq!(shared.status().await.unwrap().reservations, 0);
    }

    #[test]
    fn checkpoint_headroom_charges_only_databases_with_actual_or_reserved_wal() {
        let (_directory, budget, _) = fixture();
        let limit = budget.layout.limits.volume_bytes - budget.layout.limits.reserve_bytes;
        let mut usage = Usage::default();
        usage.classes[0] = 256 * 1024;
        usage.classes[1] = 256 * 1024;
        usage.unknown = limit - usage.total().unwrap() - 900 * 1024;
        // Neither database has WAL, so neither remaining page limit is charged.
        budget
            .check_capacity(usage, usage, usage, usage, &[])
            .unwrap();
        let actual = usage;
        usage.classes[2] = 1;
        // A reserved memory WAL alone must charge memory, not graph.
        budget
            .check_capacity(actual, actual, usage, usage, &[])
            .unwrap();
        let mut graph_only = usage;
        graph_only.classes[2] = 0;
        graph_only.classes[3] = 1;
        budget
            .check_capacity(actual, actual, graph_only, graph_only, &[])
            .unwrap();
        usage.classes[3] = 1;
        let Err(error) = budget.check_capacity(actual, actual, usage, usage, &[]) else {
            panic!("both WAL files require both database headrooms");
        };
        assert!(matches!(error, ClawError::ResourceLimit(message)
            if message.contains("dimension=volume") && message.contains("database_headroom_bytes=1572864")));
    }

    #[test]
    fn checkpoint_headroom_does_not_charge_an_existing_database_reservation_twice() {
        let (_directory, budget, _) = fixture();
        let limit = budget.layout.limits.volume_bytes - budget.layout.limits.reserve_bytes;
        let mut actual = Usage::default();
        actual.classes[0] = 128 * 1024;
        actual.classes[2] = 1;
        actual.unknown = limit - 1024 * 1024 - 1;
        let mut reserved = actual;
        reserved.classes[0] += 512 * 1024;
        // The existing 512 KiB reservation already covers part of the maximum
        // database growth; total actual + reservation + remaining headroom is
        // exactly the ordinary volume threshold.
        budget
            .check_capacity(actual, reserved, reserved, reserved, &[])
            .unwrap();
        actual.unknown += 1;
        reserved.unknown += 1;
        let Err(error) = budget.check_capacity(actual, reserved, reserved, reserved, &[]) else {
            panic!("one byte beyond the database headroom must be rejected");
        };
        assert!(matches!(error, ClawError::ResourceLimit(message)
            if message.contains("dimension=volume") && message.contains("database_headroom_bytes=393216")));
    }

    #[test]
    fn reservation_rejection_reports_actual_reserved_and_requested_bytes() {
        let (directory, budget, memory) = fixture();
        fs::write(memory, vec![0_u8; 100_000]).unwrap();
        let mut reservation = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 600_000,
            }])
            .unwrap();
        let mut at_limit = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 348_576,
            }])
            .unwrap();
        at_limit.release_blocking().unwrap();
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger).unwrap();
        let Err(error) = budget.reserve_blocking(&[
            StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 150_000,
            },
            StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 250_000,
            },
        ]) else {
            panic!("reservation should exceed the budget");
        };
        assert!(
            matches!(&error, ClawError::ResourceLimit(message) if message ==
                "storage reservation exceeds the configured budget: dimension=memory_database used_bytes=100000 reserved_bytes=600000 requested_bytes=400000 limit_bytes=1048576"),
            "unexpected error: {error:?}"
        );
        assert_eq!(fs::read(&ledger).unwrap(), before);
        reservation.release_blocking().unwrap();
    }

    #[test]
    fn reservation_rejection_identifies_each_storage_class() {
        for (class, dimension, limit) in [
            (StorageClass::MemoryDatabase, "memory_database", 1_048_576),
            (StorageClass::GraphDatabase, "graph_database", 1_048_576),
            (StorageClass::MemoryWalRecovery, "memory_wal", 2_097_152),
            (StorageClass::GraphWalRecovery, "graph_wal", 2_097_152),
            (
                StorageClass::BackupsAndTemporary,
                "backups_and_temporary",
                4_194_304,
            ),
            (StorageClass::LogsAndAudit, "logs_and_audit", 1_048_576),
        ] {
            let (_directory, budget, _) = fixture();
            let Err(error) = budget.reserve_blocking(&[StorageDemand {
                class,
                bytes: limit + 1,
            }]) else {
                panic!("reservation should exceed the budget");
            };
            let expected = format!(
                "storage reservation exceeds the configured budget: dimension={dimension} used_bytes=0 reserved_bytes=0 requested_bytes={} limit_bytes={limit}",
                limit + 1,
            );
            assert!(
                matches!(&error, ClawError::ResourceLimit(message) if message == &expected),
                "unexpected error: {error:?}"
            );
        }
    }

    #[test]
    fn reservation_rejection_identifies_shared_wal_limits() {
        for (first, first_bytes, next, next_bytes, dimension, limit) in [
            (
                StorageClass::MemoryWal,
                600_000,
                StorageClass::GraphWal,
                400_000,
                "wal_soft",
                1_048_576,
            ),
            (
                StorageClass::MemoryWalRecovery,
                1_200_000,
                StorageClass::GraphWalRecovery,
                1_000_000,
                "wal_hard",
                2_097_152,
            ),
        ] {
            let (directory, budget, _) = fixture();
            File::create(directory.path().join("memory.db-wal"))
                .unwrap()
                .set_len(100_000)
                .unwrap();
            let mut reservation = budget
                .reserve_blocking(&[StorageDemand {
                    class: first,
                    bytes: first_bytes,
                }])
                .unwrap();
            let Err(error) = budget.reserve_blocking(&[StorageDemand {
                class: next,
                bytes: next_bytes,
            }]) else {
                panic!("reservation should exceed the budget");
            };
            let expected = format!(
                "storage reservation exceeds the configured budget: dimension={dimension} used_bytes=100000 reserved_bytes={first_bytes} requested_bytes={next_bytes} limit_bytes={limit}"
            );
            assert!(
                matches!(&error, ClawError::ResourceLimit(message) if message == &expected),
                "unexpected error: {error:?}"
            );
            reservation.release_blocking().unwrap();
        }
    }

    #[test]
    fn reservation_rejection_reports_volume_including_unknown_files() {
        let (directory, budget, _) = fixture();
        let unknown_bytes = 14 * 1024 * 1024 - 300_000;
        File::create(directory.path().join("unknown-history.bin"))
            .unwrap()
            .set_len(unknown_bytes)
            .unwrap();
        let mut reservation = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 100_000,
            }])
            .unwrap();
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let used = unknown_bytes + fs::metadata(ledger).unwrap().len();
        let Err(error) = budget.reserve_blocking(&[StorageDemand {
            class: StorageClass::GraphDatabase,
            bytes: 300_000,
        }]) else {
            panic!("reservation should exceed the budget");
        };
        let expected = format!(
            "storage reservation exceeds the configured budget: dimension=volume used_bytes={used} reserved_bytes=100000 requested_bytes=300000 limit_bytes=14680064"
        );
        assert!(
            matches!(&error, ClawError::ResourceLimit(message) if message == &expected),
            "unexpected error: {error:?}"
        );
        reservation.release_blocking().unwrap();
    }

    #[test]
    fn accounting_lock_waits_for_a_short_writer() {
        let (_directory, budget, _) = fixture();
        let guard = budget.lock().unwrap();
        let worker_budget = Arc::clone(&budget);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let probe = OpenOptions::new()
                .read(true)
                .write(true)
                .open(worker_budget.layout.root.join(".claw-storage.lock"))
                .unwrap();
            assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
            started_tx.send(()).unwrap();
            let result = worker_budget.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 1,
            }]);
            assert!(finished_tx.send(result).is_ok());
        });
        started_rx.recv().unwrap();
        assert!(matches!(
            finished_rx.recv_timeout(std::time::Duration::from_millis(20)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        drop(guard);
        let mut reservation = finished_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
            .unwrap();
        reservation.release_blocking().unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn accounting_lock_reports_busy_after_its_deadline() {
        let (_directory, budget, _) = fixture();
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .open(budget.layout.root.join(".claw-storage.lock"))
            .unwrap();
        guard.try_lock().unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(
            budget.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 1,
            }]),
            Err(ClawError::Busy { ref scope, .. }) if scope == "storage_accounting"
        ));
        assert!(started.elapsed() >= std::time::Duration::from_millis(100));
    }

    #[test]
    fn local_accounting_waiter_survives_a_long_running_writer() {
        let (_directory, budget, _) = fixture();
        let guard = budget.lock().unwrap();
        let worker_budget = Arc::new(budget.as_ref().clone());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            assert!(matches!(
                worker_budget.accounting.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            started_tx.send(()).unwrap();
            let result = worker_budget.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 1,
            }]);
            assert!(finished_tx.send(result).is_ok());
        });
        started_rx.recv().unwrap();
        assert!(matches!(
            finished_rx.recv_timeout(std::time::Duration::from_millis(150)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        drop(guard);
        let mut reservation = finished_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
            .unwrap();
        reservation.release_blocking().unwrap();
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn ledger_publication_process_kill_preserves_canonical_owner_and_unknown_receipt() {
        let tail = RequestWalTail {
            memory_bytes: 200_000,
            graph_bytes: 0,
        };
        let write = RequestWalTail {
            memory_bytes: 50_000,
            graph_bytes: 0,
        };
        let open = |root: &Path| {
            StorageBudget::new(
                root,
                &root.join("memory.db"),
                &root.join("graph.db"),
                &root.join("memory-backups"),
                &root.join("graph-backups"),
                &root.join("logs"),
                limits(),
            )
            .unwrap()
        };
        if let Some(root) = std::env::var_os(LEDGER_KILL_ROOT) {
            open(Path::new(&root))
                .replenish_request_tail_and_wal("trace", write, &[])
                .await
                .unwrap();
            panic!("ledger kill helper missed the publication boundary");
        }
        for stage in ["before-rename", "after-rename"] {
            let (directory, budget, _) = fixture();
            budget.reserve_request_tail("trace", tail).await.unwrap();
            let root = budget.layout.root.clone();
            let path = root.join(".claw-storage-ledger.json");
            let before = fs::read(&path).unwrap();
            drop(budget);
            let child_log = File::create(root.join("ledger-child.log")).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "storage_budget::tests::ledger_publication_process_kill_preserves_canonical_owner_and_unknown_receipt",
                    "--nocapture",
                ])
                .env(LEDGER_KILL_ROOT, &root)
                .env(LEDGER_KILL_STAGE, stage)
                .stdout(child_log.try_clone().unwrap())
                .stderr(child_log)
                .spawn()
                .unwrap();
            let started = std::time::Instant::now();
            let reached = async {
                while started.elapsed() < std::time::Duration::from_secs(5) {
                    if fs::read(root.join("ledger-publish.marker"))
                        .is_ok_and(|data| data == stage.as_bytes())
                    {
                        return Ok(true);
                    }
                    if child.try_wait()?.is_some() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                Ok::<_, std::io::Error>(false)
            }
            .await;
            let killed = child.kill();
            let exited = child.wait();
            assert!(
                reached.unwrap(),
                "child missed {stage}: {}",
                fs::read_to_string(root.join("ledger-child.log")).unwrap()
            );
            killed.unwrap();
            assert!(!exited.unwrap().success());
            let published = fs::read(&path).unwrap();
            for reopen in 0..2 {
                let budget = open(&root);
                let ledger = budget.read_ledger().unwrap();
                assert_eq!(fs::read(&path).unwrap(), published, "reopen {reopen}");
                assert_eq!(ledger.request_tails.len(), 1);
                let record = &ledger.request_tails["trace"];
                if stage == "before-rename" {
                    assert_eq!(published, before);
                    assert_eq!(record.remaining, tail);
                    assert!(record.in_flight.is_empty());
                    assert!(budget.recoverable.lock().unwrap().is_empty());
                    let orphan = fs::read_dir(&root)
                        .unwrap()
                        .map(|entry| entry.unwrap().path())
                        .find(|path| {
                            path.file_name().is_some_and(|name| {
                                let name = name.to_string_lossy();
                                name.starts_with(".claw-storage-") && name.ends_with(".tmp")
                            })
                        })
                        .unwrap();
                    let candidate: Ledger =
                        serde_json::from_slice(&fs::read(&orphan).unwrap()).unwrap();
                    assert_eq!(candidate.request_tails["trace"].in_flight.len(), 1);
                    assert!(
                        budget.status().await.unwrap().unknown_bytes
                            >= fs::metadata(orphan).unwrap().len()
                    );
                } else {
                    assert_ne!(published, before);
                    assert_eq!(
                        record.remaining.memory_bytes,
                        tail.memory_bytes - write.memory_bytes
                    );
                    assert_eq!(record.in_flight.len(), 1);
                    let (id, allocation) = record.in_flight.first_key_value().unwrap();
                    assert!(allocation.receipt_required);
                    assert!(budget.recoverable.lock().unwrap().contains_key(id));
                    assert!(matches!(
                        budget.finish_tail_sync("trace", id, RequestWalTailOutcome::RolledBack, None),
                        Err(ClawError::Execution(ref message)) if message == "WAL receipt required to settle request tail"
                    ));
                    assert_eq!(fs::read(&path).unwrap(), published);
                    let counts = budget.status().await.unwrap().reservation_records.unwrap();
                    assert_eq!(counts.in_flight_allocations, 1);
                    assert_eq!(counts.allocation_wal_writes, 1);
                }
                assert_eq!(fs::read(&path).unwrap(), published, "reopen {reopen}");
                drop(budget);
            }
            drop(directory);
        }
    }

    #[tokio::test]
    async fn durable_reservations_remain_after_cancellation_and_count_real_files() {
        let (_directory, budget, memory) = fixture();
        let demand = |bytes| {
            [StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes,
            }]
        };
        let mut reservation = budget.reserve(&demand(800_000)).await.unwrap();
        assert!(matches!(
            budget.reserve(&demand(300_000)).await,
            Err(ClawError::ResourceLimit(_))
        ));
        fs::write(&memory, vec![1_u8; 800_000]).unwrap();
        reservation.commit().await.unwrap();
        assert!(matches!(
            budget.reserve(&demand(300_000)).await,
            Err(ClawError::ResourceLimit(_))
        ));
        let pending = budget.reserve(&demand(200_000)).await.unwrap();
        drop(pending);
        let other_process = StorageBudget {
            layout: budget.layout.clone(),
            writers: Arc::clone(&budget.writers),
            accounting: Arc::clone(&budget.accounting),
            recoverable: Arc::clone(&budget.recoverable),
            scan_remove_after_enumeration: Arc::clone(&budget.scan_remove_after_enumeration),
            wal_write_after_publish: Arc::clone(&budget.wal_write_after_publish),
            ledger_io_fail_once: Arc::clone(&budget.ledger_io_fail_once),
            ledger_after_rename: Arc::clone(&budget.ledger_after_rename),
        };
        assert!(matches!(
            other_process.reserve(&demand(100_000)).await,
            Err(ClawError::ResourceLimit(_))
        ));
    }

    #[tokio::test]
    async fn unknown_files_reduce_total_available_space_without_being_deleted() {
        let (directory, budget, _) = fixture();
        let unknown = directory.path().join("unknown-history.bin");
        fs::write(&unknown, vec![0_u8; 13 * 1024 * 1024 + 1]).unwrap();
        let demand = [StorageDemand {
            class: StorageClass::LogsAndAudit,
            bytes: 1024 * 1024,
        }];
        assert!(matches!(
            budget.reserve(&demand).await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert!(unknown.exists());
    }

    #[test]
    fn live_open_log_file_counts_toward_the_shared_limit() {
        let (directory, budget, _) = fixture();
        let path = directory.path().join("logs/live.log");
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        // Prime the directory entry at its initial size before the writer grows it.
        for entry in fs::read_dir(directory.path().join("logs")).unwrap() {
            let _ = entry.unwrap().metadata().unwrap();
        }
        writer.write_all(&vec![b'x'; 700_000]).unwrap();
        writer.flush().unwrap();
        assert!(matches!(
            budget.reserve_blocking(&[StorageDemand {
                class: StorageClass::LogsAndAudit,
                bytes: 400_000,
            }]),
            Err(ClawError::ResourceLimit(_))
        ));
        drop(writer);
    }

    #[tokio::test]
    async fn scan_allows_only_known_sqlite_sidecars_to_disappear_after_enumeration() {
        for name in [
            "memory.db-wal",
            "memory.db-shm",
            "memory.db-journal",
            "graph.db-wal",
            "graph.db-shm",
            "graph.db-journal",
        ] {
            let (_directory, budget, _) = fixture();
            let path = budget.layout.root.join(name);
            fs::write(&path, b"transient").unwrap();
            *budget.scan_remove_after_enumeration.lock().unwrap() = Some(path.clone());
            budget.status().await.unwrap();
            assert!(!path.exists());
        }
        for name in ["unknown.bin", "memory.db"] {
            let (_directory, budget, _) = fixture();
            let path = budget.layout.root.join(name);
            if name != "memory.db" {
                fs::write(&path, b"unknown").unwrap();
            }
            *budget.scan_remove_after_enumeration.lock().unwrap() = Some(path.clone());
            assert!(matches!(budget.status().await, Err(ClawError::Io(_))));
            assert!(!path.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn rotating_log_is_reopened_until_measured_or_confirmed_missing() {
        let (_directory, budget, _) = fixture();
        let path = budget.layout.logs.join("audit.manifest.json.previous");
        fs::write(&path, b"manifest").unwrap();
        for exists in [true, false] {
            if !exists {
                fs::remove_file(&path).unwrap();
            }
            let mut attempts = 0;
            let result = budget.entry_size(&path, |candidate| {
                attempts += 1;
                if attempts == 1 {
                    Err(std::io::Error::from_raw_os_error(5))
                } else {
                    live_file_size(candidate)
                }
            });
            assert_eq!(attempts, 2);
            if exists {
                assert_eq!(result.unwrap(), 8);
            } else {
                assert!(budget.disappeared_sidecar(&path, &result.unwrap_err()));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn log_size_retries_are_bounded_and_other_read_errors_fail_immediately() {
        let (_directory, budget, memory) = fixture();
        let log = budget.layout.logs.join("audit.manifest.json.previous");
        for (path, code, expected_attempts) in [(&log, 5, 4), (&log, 32, 1), (&memory, 5, 1)] {
            let mut attempts = 0;
            let error = budget
                .entry_size(path, |_| {
                    attempts += 1;
                    Err(std::io::Error::from_raw_os_error(code))
                })
                .unwrap_err();
            assert_eq!(attempts, expected_attempts);
            assert_eq!(error.raw_os_error(), Some(code));
            assert!(!budget.disappeared_sidecar(path, &error));
        }
    }

    #[cfg(windows)]
    #[test]
    fn unreadable_storage_file_fails_accounting_closed() {
        use std::os::windows::fs::OpenOptionsExt;

        let (directory, budget, _) = fixture();
        let path = directory.path().join("logs/locked.log");
        let locked = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(matches!(
            budget.reserve_blocking(&[StorageDemand {
                class: StorageClass::LogsAndAudit,
                bytes: 1,
            }]),
            Err(ClawError::Io(ref message)) if message.contains("inspect storage size")
        ));
        drop(locked);
    }

    #[tokio::test]
    async fn wal_soft_limit_is_shared_and_recovery_can_use_reserve() {
        let (_directory, budget, _) = fixture();
        let mut first = budget
            .reserve(&[StorageDemand {
                class: StorageClass::MemoryWal,
                bytes: 700_000,
            }])
            .await
            .unwrap();
        assert!(matches!(
            budget
                .reserve(&[StorageDemand {
                    class: StorageClass::GraphWal,
                    bytes: 400_000
                }])
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        let mut recovery = budget
            .reserve(&[StorageDemand {
                class: StorageClass::GraphWalRecovery,
                bytes: 400_000,
            }])
            .await
            .unwrap();
        recovery.release().await.unwrap();
        first.release().await.unwrap();
    }

    #[tokio::test]
    async fn synchronous_and_async_writers_share_the_same_limit() {
        let (_directory, budget, _) = fixture();
        let demand = |bytes| {
            [StorageDemand {
                class: StorageClass::LogsAndAudit,
                bytes,
            }]
        };
        let mut synchronous = budget.reserve_blocking(&demand(700_000)).unwrap();
        assert!(matches!(
            budget.reserve(&demand(400_000)).await,
            Err(ClawError::ResourceLimit(_))
        ));
        synchronous.commit_blocking().unwrap();
        let mut asynchronous = budget.reserve(&demand(400_000)).await.unwrap();
        assert!(matches!(
            budget.reserve_blocking(&demand(700_000)),
            Err(ClawError::ResourceLimit(_))
        ));
        asynchronous.release().await.unwrap();
    }

    #[tokio::test]
    async fn reservation_record_capacity_preserves_live_owners_and_recovers_after_release() {
        let (directory, budget, _) = fixture();
        let tail = RequestWalTail {
            memory_bytes: 8192,
            graph_bytes: 8192,
        };
        budget
            .reserve_request_tail("protected-trace", tail)
            .await
            .unwrap();
        let mut writer = budget
            .consume_request_tail(
                "protected-trace",
                RequestWalTail {
                    memory_bytes: 1,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let demand = [StorageDemand {
            class: StorageClass::LogsAndAudit,
            bytes: 1,
        }];
        let mut reservations = Vec::new();
        for _ in 0..MAX_RESERVATIONS - 2 {
            reservations.push(budget.reserve_blocking(&demand).unwrap());
        }
        let status = budget.status().await.unwrap();
        assert_eq!(status.reservations, MAX_RESERVATIONS);
        assert!(status.reserved_bytes < limits().wal_soft_bytes);
        let encoded = serde_json::to_value(&status).unwrap();
        assert_eq!(
            encoded["reservation_records"],
            serde_json::json!({
                "ordinary_reservations": MAX_RESERVATIONS - 2,
                "request_tails": 1,
                "in_flight_allocations": 1,
                "ordinary_wal_writes": 0,
                "allocation_wal_writes": 0,
                "ack_pending_tails": 0,
                "release_pending_tails": 0,
                "capacity": MAX_RESERVATIONS,
            }),
        );
        let mut legacy = encoded;
        legacy
            .as_object_mut()
            .unwrap()
            .remove("reservation_records");
        let legacy: StorageStatus = serde_json::from_value(legacy).unwrap();
        assert!(legacy.reservation_records.is_none());
        let ledger_path = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        budget.status().await.unwrap();
        assert_eq!(fs::read(&ledger_path).unwrap(), before);
        assert!(matches!(
            budget.reserve_blocking(&demand),
            Err(ClawError::ResourceLimit(ref message))
                if message == "storage reservation capacity is full"
        ));
        assert!(matches!(
            budget.reserve_request_tail_and_write(
                "rejected-trace",
                tail,
                &[StorageDemand { class: StorageClass::MemoryWal, bytes: 1 }],
            ).await,
            Err(ClawError::ResourceLimit(ref message))
                if message == "storage reservation capacity is full"
        ));
        assert_eq!(fs::read(&ledger_path).unwrap(), before);
        assert!(
            budget
                .request_tail_status("rejected-trace")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            budget
                .request_tail_status("protected-trace")
                .await
                .unwrap()
                .unwrap()
                .in_flight
                .len(),
            1,
        );
        assert!(matches!(
            budget.release_request_tail("protected-trace").await,
            Err(ClawError::Busy { .. })
        ));
        reservations.pop().unwrap().release_blocking().unwrap();
        let mut replacement = budget.reserve_blocking(&demand).unwrap();
        replacement.release_blocking().unwrap();
        writer.release().await.unwrap();
        budget
            .release_request_tail("protected-trace")
            .await
            .unwrap();
        for mut reservation in reservations {
            reservation.release_blocking().unwrap();
        }
        assert_eq!(budget.status().await.unwrap().reservations, 0);
    }

    #[tokio::test]
    async fn terminal_tail_waits_for_last_ordinary_writer_and_preserves_ack() {
        let mut stranded = Vec::new();
        for ack_pending in [false, true] {
            for blocking in [false, true] {
                for committed in [false, true] {
                    let (_directory, budget, _) = fixture();
                    budget
                        .reserve_request_tail(
                            "terminal-trace",
                            RequestWalTail {
                                memory_bytes: 8192,
                                graph_bytes: 8192,
                            },
                        )
                        .await
                        .unwrap();
                    let demand = [StorageDemand {
                        class: StorageClass::MemoryWal,
                        bytes: 1,
                    }];
                    let mut first = budget
                        .reserve_request_write("terminal-trace", &demand)
                        .await
                        .unwrap();
                    let mut last = budget
                        .reserve_request_write("terminal-trace", &demand)
                        .await
                        .unwrap();
                    let mut tail_writer = budget
                        .consume_request_tail(
                            "terminal-trace",
                            RequestWalTail {
                                memory_bytes: 0,
                                graph_bytes: 1,
                            },
                        )
                        .await
                        .unwrap();
                    if ack_pending {
                        budget.settle_request_tail("terminal-trace").await.unwrap();
                    } else {
                        budget
                            .settle_request_tail_without_acknowledgment("terminal-trace")
                            .await
                            .unwrap();
                    }
                    let records = budget.status().await.unwrap().reservation_records.unwrap();
                    assert_eq!(records.ordinary_reservations, 2);
                    assert_eq!(records.request_tails, 1);
                    assert_eq!(records.in_flight_allocations, 1);
                    assert_eq!(records.ack_pending_tails, usize::from(ack_pending));
                    assert_eq!(records.release_pending_tails, usize::from(!ack_pending));
                    tail_writer.release().await.unwrap();
                    first.release().await.unwrap();
                    assert!(
                        budget
                            .request_tail_status("terminal-trace")
                            .await
                            .unwrap()
                            .is_some()
                    );
                    assert!(matches!(
                        budget.release_request_tail("terminal-trace").await,
                        Err(ClawError::Busy { .. })
                    ));
                    match (blocking, committed) {
                        (true, true) => last.commit_blocking().unwrap(),
                        (true, false) => last.release_blocking().unwrap(),
                        (false, true) => last.commit().await.unwrap(),
                        (false, false) => last.release().await.unwrap(),
                    }
                    let retained = budget
                        .request_tail_status("terminal-trace")
                        .await
                        .unwrap()
                        .is_some();
                    if retained != ack_pending {
                        stranded.push((ack_pending, blocking, committed));
                    }
                    if ack_pending {
                        budget.release_request_tail("terminal-trace").await.unwrap();
                        assert_eq!(budget.status().await.unwrap().reservations, 0);
                    }
                }
            }
        }
        assert!(
            stranded.is_empty(),
            "unexpected terminal tail retention (ack_pending, blocking, committed): {stranded:?}"
        );
    }

    #[tokio::test]
    async fn initial_write_and_tail_are_atomic_and_settle_without_double_counting() {
        let (_directory, budget, _) = fixture();
        let tail = RequestWalTail {
            memory_bytes: 400_000,
            graph_bytes: 200_000,
        };
        let first = [
            StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 100_000,
            },
            StorageDemand {
                class: StorageClass::MemoryWal,
                bytes: 100_000,
            },
        ];
        let mut initial = budget
            .reserve_request_tail_and_write("trace", tail, &first)
            .await
            .unwrap();
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 800_000);
        assert!(matches!(
            budget.release_request_tail("trace").await,
            Err(ClawError::Busy { .. })
        ));
        assert!(budget.reserve_request_tail("trace", tail).await.is_err());
        assert!(
            budget
                .reserve_request_tail_and_write(
                    "too-large",
                    tail,
                    &[StorageDemand {
                        class: StorageClass::MemoryWal,
                        bytes: 900_000
                    },]
                )
                .await
                .is_err()
        );
        assert!(
            budget
                .request_tail_status("too-large")
                .await
                .unwrap()
                .is_none()
        );
        initial.commit().await.unwrap();
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 600_000);

        let before = budget.request_tail_status("trace").await.unwrap();
        assert!(
            budget
                .consume_request_tail(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 400_001,
                        graph_bytes: 0
                    }
                )
                .await
                .is_err()
        );
        assert!(
            budget
                .consume_request_tail_and_write(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 1,
                        graph_bytes: 0
                    },
                    &[StorageDemand {
                        class: StorageClass::MemoryWalRecovery,
                        bytes: 1
                    },]
                )
                .await
                .is_err()
        );
        assert_eq!(budget.request_tail_status("trace").await.unwrap(), before);

        let portion = RequestWalTail {
            memory_bytes: 150_000,
            graph_bytes: 50_000,
        };
        let mut step = budget
            .consume_request_tail_and_write(
                "trace",
                portion,
                &[StorageDemand {
                    class: StorageClass::GraphDatabase,
                    bytes: 100_000,
                }],
            )
            .await
            .unwrap();
        let state = budget.request_tail_status("trace").await.unwrap().unwrap();
        assert_eq!(
            state.remaining,
            RequestWalTail {
                memory_bytes: 250_000,
                graph_bytes: 150_000
            }
        );
        assert_eq!(state.in_flight.len(), 1);
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 700_000);
        assert!(matches!(
            budget.release_request_tail("trace").await,
            Err(ClawError::Busy { .. })
        ));
        step.release().await.unwrap();
        assert_eq!(
            budget
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .remaining,
            tail
        );
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 600_000);
        let mut committed = budget.consume_request_tail("trace", portion).await.unwrap();
        committed.commit().await.unwrap();
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 400_000);
        assert_eq!(
            budget
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .remaining,
            RequestWalTail {
                memory_bytes: 250_000,
                graph_bytes: 150_000
            }
        );
        budget.release_request_tail("trace").await.unwrap();
        assert!(budget.request_tail_status("trace").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn abandoned_tail_waits_for_exclusive_reopen_and_explicit_outcome() {
        let (_directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        let tail = RequestWalTail {
            memory_bytes: 400_000,
            graph_bytes: 100_000,
        };
        budget.reserve_request_tail("trace", tail).await.unwrap();
        let step = budget
            .consume_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 100_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        drop(step);
        let state = budget.request_tail_status("trace").await.unwrap().unwrap();
        let id = state.in_flight[0].allocation_id.clone();
        assert!(!state.in_flight[0].recovery_eligible);
        assert!(matches!(
            budget
                .recover_request_tail_step("trace", &id, RequestWalTailOutcome::RolledBack)
                .await,
            Err(ClawError::Busy { .. })
        ));
        let peer = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        assert!(
            !peer
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .in_flight[0]
                .recovery_eligible
        );
        drop(peer);
        drop(budget);
        let reopened = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        assert!(
            reopened
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .in_flight[0]
                .recovery_eligible
        );
        reopened
            .recover_request_tail_step("trace", &id, RequestWalTailOutcome::RolledBack)
            .await
            .unwrap();
        let state = reopened
            .request_tail_status("trace")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.remaining, tail);
        assert!(state.in_flight.is_empty());
        reopened.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn tail_settlement_retains_inflight_when_measured_wal_exceeds_hard_limit() {
        for outcome in [
            RequestWalTailOutcome::RolledBack,
            RequestWalTailOutcome::Committed,
        ] {
            let mut configured = limits();
            configured.wal_per_database_soft_bytes = 500_000;
            configured.wal_per_database_hard_bytes = 900_000;
            let (directory, budget, _) = fixture_with_limits(configured);
            budget
                .reserve_request_tail(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 400_000,
                        graph_bytes: 0,
                    },
                )
                .await
                .unwrap();
            let mut step = budget
                .consume_request_tail(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 200_000,
                        graph_bytes: 0,
                    },
                )
                .await
                .unwrap();
            let wal = File::create(directory.path().join("memory.db-wal")).unwrap();
            // Both cases exceed the hard limit even after the proposed outcome:
            // rollback keeps 400k reserved, while commit keeps 200k reserved.
            wal.set_len(800_000).unwrap();
            let ledger_path = directory.path().join(".claw-storage-ledger.json");
            let before = fs::read(&ledger_path).unwrap();
            let settled = match outcome {
                RequestWalTailOutcome::RolledBack => step.release().await,
                RequestWalTailOutcome::Committed => step.commit().await,
            };
            assert!(
                matches!(settled, Err(ClawError::ResourceLimit(ref message)) if message.contains("memory_wal_hard"))
            );
            assert_eq!(fs::read(&ledger_path).unwrap(), before);
            assert!(matches!(
                budget.release_request_tail("trace").await,
                Err(ClawError::Busy { .. })
            ));
            wal.set_len(400_000).unwrap();
            match outcome {
                RequestWalTailOutcome::RolledBack => step.release().await.unwrap(),
                RequestWalTailOutcome::Committed => step.commit().await.unwrap(),
            }
            let remaining = budget
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .remaining
                .memory_bytes;
            assert_eq!(
                remaining,
                if outcome == RequestWalTailOutcome::RolledBack {
                    400_000
                } else {
                    200_000
                }
            );
            budget.release_request_tail("trace").await.unwrap();
        }
    }

    #[tokio::test]
    async fn cancelled_outcome_operation_keeps_real_durable_reservation() {
        let (_directory, budget, _) = fixture();
        let worker_budget = Arc::clone(&budget);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            claw_api::storage_budget::with_storage_reservation_outcome(
                Some(worker_budget.as_ref()),
                &[StorageDemand {
                    class: StorageClass::MemoryDatabase,
                    bytes: 100_000,
                }],
                async move {
                    let _ = started_tx.send(());
                    std::future::pending::<claw_api::storage_budget::StorageWriteOutcome<()>>()
                        .await
                },
            )
            .await
        });
        started_rx.await.unwrap();
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 100_000);
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        let status = budget.status().await.unwrap();
        assert_eq!(status.reserved_bytes, 100_000);
        assert_eq!(status.reservations, 1);
    }

    #[tokio::test]
    async fn measured_growth_refunds_only_unused_tail_for_commit_and_rollback() {
        for outcome in [
            RequestWalTailOutcome::Committed,
            RequestWalTailOutcome::RolledBack,
        ] {
            let (directory, budget, _) = fixture();
            budget
                .reserve_request_tail(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 400_000,
                        graph_bytes: 0,
                    },
                )
                .await
                .unwrap();
            let mut step = budget
                .consume_request_tail_and_write(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 300_000,
                        graph_bytes: 0,
                    },
                    &[StorageDemand {
                        class: StorageClass::MemoryDatabase,
                        bytes: 100_000,
                    }],
                )
                .await
                .unwrap();
            let allocation = step.wal_allocation().await.unwrap();
            assert_eq!(allocation.database(), WalDatabase::Memory);
            assert_eq!(allocation.reserved_growth_bytes(), 300_000);
            assert_eq!(allocation.transaction_growth_limit_bytes(), 2 * 1024 * 1024);
            let receipt = allocation.receipt_from_vfs(75_000).unwrap();
            assert!(step.commit().await.is_err());
            assert!(step.release().await.is_err());
            let other = WalAllocation::from_persisted(
                "other".to_string(),
                WalDatabase::Memory,
                300_000,
                2 * 1024 * 1024,
            )
            .unwrap()
            .receipt_from_vfs(0)
            .unwrap();
            assert!(step.commit_with_wal_receipt(&other).await.is_err());
            assert_eq!(budget.status().await.unwrap().reserved_bytes, 500_000);
            File::create(directory.path().join("memory.db-wal"))
                .unwrap()
                .set_len(75_000)
                .unwrap();
            match outcome {
                RequestWalTailOutcome::Committed => {
                    step.commit_with_wal_receipt(&receipt).await.unwrap()
                }
                RequestWalTailOutcome::RolledBack => {
                    step.release_with_wal_receipt(&receipt).await.unwrap()
                }
            }
            let status = budget.request_tail_status("trace").await.unwrap().unwrap();
            assert_eq!(status.remaining.memory_bytes, 325_000);
            assert!(status.in_flight.is_empty());
            assert_eq!(budget.status().await.unwrap().reserved_bytes, 325_000);
            budget.release_request_tail("trace").await.unwrap();
        }
    }

    #[tokio::test]
    async fn first_write_receipt_settles_first_grant_without_spending_future_tail() {
        let (directory, budget, _) = fixture();
        let mut initial = budget
            .reserve_request_tail_and_write(
                "trace",
                RequestWalTail {
                    memory_bytes: 200_000,
                    graph_bytes: 0,
                },
                &[
                    StorageDemand {
                        class: StorageClass::MemoryWal,
                        bytes: 100_000,
                    },
                    StorageDemand {
                        class: StorageClass::MemoryDatabase,
                        bytes: 100_000,
                    },
                ],
            )
            .await
            .unwrap();
        let allocation = initial.wal_allocation().await.unwrap();
        assert_eq!(allocation.reserved_growth_bytes(), 100_000);
        assert!(initial.wal_allocation().await.is_err());
        let receipt = allocation.receipt_from_vfs(50_000).unwrap();
        File::create(directory.path().join("memory.db-wal"))
            .unwrap()
            .set_len(50_000)
            .unwrap();
        initial.commit_with_wal_receipt(&receipt).await.unwrap();
        assert_eq!(
            budget
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .remaining
                .memory_bytes,
            200_000
        );
        assert_eq!(budget.status().await.unwrap().reserved_bytes, 200_000);
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn allocations_keep_original_owner_and_ordinary_writes_do_not_spend_tail() {
        let (directory, budget, _) = fixture();
        let first_write = [StorageDemand {
            class: StorageClass::MemoryWal,
            bytes: 50_000,
        }];
        let tail = RequestWalTail {
            memory_bytes: 200_000,
            graph_bytes: 0,
        };
        let mut first = budget
            .reserve_request_tail_and_write("first", tail, &first_write)
            .await
            .unwrap();
        let mut second = budget
            .reserve_request_tail_and_write("second", tail, &first_write)
            .await
            .unwrap();
        let mut ordinary = budget
            .reserve_request_write("first", &first_write)
            .await
            .unwrap();
        let before_top_up = budget.request_tail_status("first").await.unwrap().unwrap();
        assert_eq!(before_top_up.remaining, tail);
        let mut tail_step = budget
            .consume_request_tail_with_top_up(
                "first",
                RequestWalTail {
                    memory_bytes: 150_000,
                    graph_bytes: 0,
                },
                RequestWalTail {
                    memory_bytes: 50_000,
                    graph_bytes: 0,
                },
                &[],
            )
            .await
            .unwrap();
        let mut maintenance = budget.reserve(&first_write).await.unwrap();
        let first_alloc = first.wal_allocation().await.unwrap();
        let second_alloc = second.wal_allocation().await.unwrap();
        let ordinary_alloc = ordinary.wal_allocation().await.unwrap();
        let tail_alloc = tail_step.wal_allocation().await.unwrap();
        let maintenance_alloc = maintenance.wal_allocation().await.unwrap();
        assert_eq!(first_alloc.request_trace_id(), Some("first"));
        assert_eq!(ordinary_alloc.request_trace_id(), Some("first"));
        assert_eq!(tail_alloc.request_trace_id(), Some("first"));
        assert_eq!(second_alloc.request_trace_id(), Some("second"));
        assert_eq!(maintenance_alloc.request_trace_id(), None);
        assert_ne!(first_alloc.allocation_id(), ordinary_alloc.allocation_id());
        assert!(matches!(
            budget.release_request_tail("first").await,
            Err(ClawError::Busy { .. })
        ));
        let ledger_path = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        assert!(budget.reserve_request_tail("first", tail).await.is_err());
        assert!(matches!(
            budget.reserve_request_write("unknown", &first_write).await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert!(matches!(
            budget
                .reserve_request_write(
                    "first",
                    &[StorageDemand {
                        class: StorageClass::MemoryWal,
                        bytes: 900_000,
                    }]
                )
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(fs::read(&ledger_path).unwrap(), before);

        // The test has not started SQLite, so zero-growth receipts are known.
        first
            .release_with_wal_receipt(&first_alloc.receipt_from_vfs(0).unwrap())
            .await
            .unwrap();
        second
            .release_with_wal_receipt(&second_alloc.receipt_from_vfs(0).unwrap())
            .await
            .unwrap();
        tail_step
            .release_with_wal_receipt(&tail_alloc.receipt_from_vfs(0).unwrap())
            .await
            .unwrap();
        // The ordinary write still owns this trace, even after tail writes stop.
        assert!(matches!(
            budget.release_request_tail("first").await,
            Err(ClawError::Busy { .. })
        ));
        ordinary
            .release_with_wal_receipt(&ordinary_alloc.receipt_from_vfs(0).unwrap())
            .await
            .unwrap();
        maintenance
            .release_with_wal_receipt(&maintenance_alloc.receipt_from_vfs(0).unwrap())
            .await
            .unwrap();
        assert_eq!(
            budget
                .request_tail_status("first")
                .await
                .unwrap()
                .unwrap()
                .remaining
                .memory_bytes,
            250_000
        );
        budget.release_request_tail("first").await.unwrap();
        budget.release_request_tail("second").await.unwrap();
    }

    #[tokio::test]
    async fn old_unowned_wal_reservation_is_preserved_without_guessing_a_trace() {
        let (_directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        let pending = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryWal,
                bytes: 100_000,
            }])
            .unwrap();
        drop(pending);
        drop(budget);
        let reopened = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        {
            let _guard = reopened.lock().unwrap();
            let ledger = reopened.read_current_ledger().unwrap();
            assert_eq!(ledger.reservations.len(), 1);
            assert!(ledger.request_wal_owners.is_empty());
        }
        assert_eq!(reopened.status().await.unwrap().reserved_bytes, 100_000);
        assert!(reopened.request_tail_owners().await.unwrap().is_empty());
    }

    async fn recovery_tail_capacity_after_interleaved_writer(tail: RequestWalTail) {
        let (directory, budget, _) = fixture();
        budget.reserve_request_tail("trace", tail).await.unwrap();
        let observed = budget.request_tail_status("trace").await.unwrap().unwrap();
        // Hold the competing writer after the caller read its tail snapshot.
        let mut first = budget.consume_request_tail("trace", tail).await.unwrap();
        assert_eq!(observed.remaining, tail);
        let before = fs::read(directory.path().join(".claw-storage-ledger.json")).unwrap();
        assert!(matches!(
            budget.consume_request_tail("trace", tail).await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(
            fs::read(directory.path().join(".claw-storage-ledger.json")).unwrap(),
            before
        );
        let mut second = budget
            .replenish_request_tail_and_write("trace", tail, &[])
            .await
            .unwrap()
            .unwrap();
        let status = budget.request_tail_status("trace").await.unwrap().unwrap();
        assert_eq!(status.remaining, RequestWalTail::default());
        assert_eq!(status.in_flight.len(), 2);
        for writer in [&mut first, &mut second] {
            let allocation = writer.wal_allocation().await.unwrap();
            assert_eq!(allocation.request_trace_id(), Some("trace"));
            let receipt = allocation.receipt_from_vfs(0).unwrap(); // No SQLite writer started.
            writer.release_with_wal_receipt(&receipt).await.unwrap();
        }
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn recovery_memory_tail_capacity_survives_another_writer() {
        recovery_tail_capacity_after_interleaved_writer(RequestWalTail {
            memory_bytes: 200_000,
            graph_bytes: 0,
        })
        .await;
    }

    #[tokio::test]
    async fn recovery_graph_tail_capacity_survives_another_writer() {
        recovery_tail_capacity_after_interleaved_writer(RequestWalTail {
            memory_bytes: 0,
            graph_bytes: 200_000,
        })
        .await;
    }

    #[tokio::test]
    async fn replenishment_does_not_recreate_retired_tails_or_accept_invalid_demands() {
        let (directory, budget, _) = fixture();
        let tail = RequestWalTail {
            memory_bytes: 200_000,
            graph_bytes: 0,
        };
        budget.reserve_request_tail("trace", tail).await.unwrap();
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger).unwrap();
        for (trace, demand, items) in [
            ("", tail, Vec::new()),
            ("trace", RequestWalTail::default(), Vec::new()),
            (
                "trace",
                tail,
                vec![StorageDemand {
                    class: StorageClass::MemoryWal,
                    bytes: 1,
                }],
            ),
            (
                "trace",
                tail,
                vec![StorageDemand {
                    class: StorageClass::MemoryDatabase,
                    bytes: u64::MAX,
                }],
            ),
        ] {
            assert!(
                budget
                    .replenish_request_tail_and_write(trace, demand, &items)
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&ledger).unwrap(), before);
        }
        budget.release_request_tail("trace").await.unwrap();
        let before = fs::read(&ledger).unwrap();
        assert!(
            budget
                .replenish_request_tail_and_write("trace", tail, &[])
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read(&ledger).unwrap(), before);
        assert!(budget.request_tail_status("trace").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn replenishment_cannot_exceed_the_existing_shared_tail_limit() {
        const MIB: u64 = 1024 * 1024;
        let (directory, budget, _) = fixture_with_limits(StorageLimits {
            wal_reserve_bytes: 8 * MIB,
            ..Default::default()
        });
        budget
            .reserve_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 6 * MIB,
                    graph_bytes: 2 * MIB,
                },
            )
            .await
            .unwrap();
        let mut first = budget
            .consume_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 6 * MIB,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let ledger = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger).unwrap();
        assert!(
            matches!(budget.replenish_request_tail_and_write("trace", RequestWalTail { memory_bytes: MIB, graph_bytes: 0 }, &[]).await,
            Err(ClawError::ResourceLimit(ref message)) if message.contains("dimension=request_tail_shared"))
        );
        assert_eq!(fs::read(&ledger).unwrap(), before);
        first.release().await.unwrap(); // No VFS grant or SQLite writer was started.
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_replenishment_preserves_each_writer_and_receipt_owner() {
        let (_directory, budget, _) = fixture();
        let tail = RequestWalTail {
            memory_bytes: 0,
            graph_bytes: 200_000,
        };
        budget.reserve_request_tail("trace", tail).await.unwrap();
        let mut first = budget.consume_request_tail("trace", tail).await.unwrap();
        let (left, right) = tokio::join!(
            budget.replenish_request_tail_and_write("trace", tail, &[]),
            budget.replenish_request_tail_and_write("trace", tail, &[])
        );
        let mut left = left.unwrap().unwrap();
        let mut right = right.unwrap().unwrap();
        let status = budget.request_tail_status("trace").await.unwrap().unwrap();
        assert_eq!(status.remaining, RequestWalTail::default());
        assert_eq!(status.in_flight.len(), 3);
        assert_eq!(
            status
                .in_flight
                .iter()
                .map(|writer| writer.tail.graph_bytes)
                .sum::<u64>(),
            600_000
        );
        for writer in [&mut first, &mut left, &mut right] {
            let allocation = writer.wal_allocation().await.unwrap();
            assert_eq!(allocation.request_trace_id(), Some("trace"));
            assert_eq!(allocation.database(), WalDatabase::Graph);
            writer
                .release_with_wal_receipt(&allocation.receipt_from_vfs(0).unwrap())
                .await
                .unwrap();
        }
        let status = budget.request_tail_status("trace").await.unwrap().unwrap();
        assert!(status.in_flight.is_empty());
        assert_eq!(status.remaining.graph_bytes, 600_000);
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn tail_top_up_and_writer_allocation_are_atomic() {
        let (directory, budget, _) = fixture();
        budget
            .reserve_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 200_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let before = fs::read(directory.path().join(".claw-storage-ledger.json")).unwrap();
        assert!(
            budget
                .consume_request_tail_with_top_up(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 300_000,
                        graph_bytes: 0
                    },
                    RequestWalTail {
                        memory_bytes: 2_000_000,
                        graph_bytes: 0
                    },
                    &[]
                )
                .await
                .is_err()
        );
        assert_eq!(
            fs::read(directory.path().join(".claw-storage-ledger.json")).unwrap(),
            before
        );
        let mut step = budget
            .consume_request_tail_with_top_up(
                "trace",
                RequestWalTail {
                    memory_bytes: 300_000,
                    graph_bytes: 0,
                },
                RequestWalTail {
                    memory_bytes: 100_000,
                    graph_bytes: 0,
                },
                &[],
            )
            .await
            .unwrap();
        let status = budget.request_tail_status("trace").await.unwrap().unwrap();
        assert_eq!(status.remaining.memory_bytes, 0);
        assert_eq!(status.in_flight[0].tail.memory_bytes, 300_000);
        let receipt = step
            .wal_allocation()
            .await
            .unwrap()
            .receipt_from_vfs(100_000)
            .unwrap();
        File::create(directory.path().join("memory.db-wal"))
            .unwrap()
            .set_len(100_000)
            .unwrap();
        step.commit_with_wal_receipt(&receipt).await.unwrap();
        assert_eq!(
            budget
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .remaining
                .memory_bytes,
            200_000
        );
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn request_tail_shared_limit_covers_both_databases_and_inflight_writers() {
        const MIB: u64 = 1024 * 1024;
        let (directory, budget, _) = fixture_with_limits(StorageLimits {
            wal_reserve_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });
        budget
            .reserve_request_tail(
                "first",
                RequestWalTail {
                    memory_bytes: 3 * MIB,
                    graph_bytes: MIB,
                },
            )
            .await
            .unwrap();
        budget
            .reserve_request_tail(
                "second",
                RequestWalTail {
                    memory_bytes: 2 * MIB,
                    graph_bytes: 2 * MIB,
                },
            )
            .await
            .unwrap();

        // Moving one MiB into a real guard must not count it twice.
        let mut writer = budget
            .consume_request_tail_and_write_blocking(
                "first",
                RequestWalTail {
                    memory_bytes: MIB,
                    graph_bytes: 0,
                },
                &[StorageDemand {
                    class: StorageClass::MemoryDatabase,
                    bytes: 128 * 1024,
                }],
            )
            .unwrap();
        let allocation = writer.wal_allocation_blocking().unwrap();
        let state = budget.request_tail_status("first").await.unwrap().unwrap();
        assert_eq!(state.remaining.memory_bytes, 2 * MIB);
        assert_eq!(state.in_flight[0].tail.memory_bytes, MIB);
        let ledger_path = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        assert!(matches!(
            budget
                .reserve_request_tail(
                    "third",
                    RequestWalTail {
                        memory_bytes: 0,
                        graph_bytes: 1
                    }
                )
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(fs::read(&ledger_path).unwrap(), before);
        let receipt = allocation.receipt_from_vfs(0).unwrap(); // No SQLite writer was started.
        writer.release_with_wal_receipt_blocking(&receipt).unwrap();
        budget.release_request_tail("first").await.unwrap();
        budget.release_request_tail("second").await.unwrap();
    }

    #[tokio::test]
    async fn request_tail_shared_limit_rejects_atomic_top_up_over_eight_mib() {
        const MIB: u64 = 1024 * 1024;
        let (directory, budget, _) = fixture_with_limits(StorageLimits {
            wal_reserve_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });
        budget
            .reserve_request_tail(
                "first",
                RequestWalTail {
                    memory_bytes: 4 * MIB,
                    graph_bytes: MIB,
                },
            )
            .await
            .unwrap();
        budget
            .reserve_request_tail(
                "second",
                RequestWalTail {
                    memory_bytes: 2 * MIB,
                    graph_bytes: MIB,
                },
            )
            .await
            .unwrap();
        let ledger_path = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        assert!(matches!(
            budget
                .consume_request_tail_with_top_up(
                    "second",
                    RequestWalTail {
                        memory_bytes: MIB,
                        graph_bytes: 0
                    },
                    RequestWalTail {
                        memory_bytes: 1,
                        graph_bytes: 0
                    },
                    &[]
                )
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(fs::read(&ledger_path).unwrap(), before);
        budget.release_request_tail("first").await.unwrap();
        budget.release_request_tail("second").await.unwrap();
    }

    #[tokio::test]
    async fn request_tail_shared_limit_excludes_ordinary_and_maintenance_reservations() {
        const MIB: u64 = 1024 * 1024;
        let (_directory, budget, _) = fixture_with_limits(StorageLimits {
            wal_reserve_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });
        let mut initial = budget
            .reserve_request_tail_and_write(
                "trace",
                RequestWalTail {
                    memory_bytes: 4 * MIB,
                    graph_bytes: 4 * MIB,
                },
                &[StorageDemand {
                    class: StorageClass::MemoryWal,
                    bytes: MIB,
                }],
            )
            .await
            .unwrap();
        let mut maintenance = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::GraphWalRecovery,
                bytes: 4 * MIB,
            }])
            .unwrap();
        let mut ordinary = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryWal,
                bytes: 4 * MIB,
            }])
            .unwrap();
        // At the exact tail limit, allocating a part to the same writer is allowed.
        let mut writer = budget
            .consume_request_tail_blocking(
                "trace",
                RequestWalTail {
                    memory_bytes: 3 * MIB,
                    graph_bytes: 0,
                },
            )
            .unwrap();
        assert!(matches!(
            budget
                .reserve_request_tail(
                    "overflow",
                    RequestWalTail {
                        memory_bytes: 0,
                        graph_bytes: 1
                    }
                )
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        writer.release_blocking().unwrap();
        initial.release().await.unwrap();
        maintenance.release_blocking().unwrap();
        ordinary.release_blocking().unwrap();
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn request_tail_shared_limit_counts_unused_after_actual_wal_growth() {
        const MIB: u64 = 1024 * 1024;
        const GROWTH: u64 = 256 * 1024;
        for committed in [true, false] {
            let (directory, budget, _) = fixture_with_limits(StorageLimits {
                wal_reserve_bytes: 8 * 1024 * 1024,
                ..Default::default()
            });
            budget
                .reserve_request_tail(
                    "first",
                    RequestWalTail {
                        memory_bytes: 4 * MIB,
                        graph_bytes: 4 * MIB,
                    },
                )
                .await
                .unwrap();
            let mut writer = budget
                .consume_request_tail_blocking(
                    "first",
                    RequestWalTail {
                        memory_bytes: MIB,
                        graph_bytes: 0,
                    },
                )
                .unwrap();
            let allocation = writer.wal_allocation_blocking().unwrap();
            File::create(directory.path().join("memory.db-wal"))
                .unwrap()
                .set_len(GROWTH)
                .unwrap();
            let receipt = allocation.receipt_from_vfs(GROWTH).unwrap();
            if committed {
                writer.commit_with_wal_receipt_blocking(&receipt).unwrap();
            } else {
                writer.release_with_wal_receipt_blocking(&receipt).unwrap();
            }
            assert_eq!(
                budget
                    .request_tail_status("first")
                    .await
                    .unwrap()
                    .unwrap()
                    .remaining
                    .memory_bytes,
                4 * MIB - GROWTH
            );
            // The physical WAL growth is checked separately; it is not also an unused tail.
            budget
                .reserve_request_tail(
                    "second",
                    RequestWalTail {
                        memory_bytes: 0,
                        graph_bytes: GROWTH,
                    },
                )
                .await
                .unwrap();
            assert!(matches!(
                budget
                    .reserve_request_tail(
                        "excess",
                        RequestWalTail {
                            memory_bytes: 1,
                            graph_bytes: 0
                        }
                    )
                    .await,
                Err(ClawError::ResourceLimit(_))
            ));
            budget.release_request_tail("first").await.unwrap();
            budget.release_request_tail("second").await.unwrap();
        }
    }

    #[tokio::test]
    async fn request_tail_shared_limit_respects_smaller_wal_reserve() {
        const MIB: u64 = 1024 * 1024;
        let limits = StorageLimits {
            wal_reserve_bytes: MIB,
            ..Default::default()
        };
        let (directory, budget, _) = fixture_with_limits(limits);
        budget
            .reserve_request_tail(
                "first",
                RequestWalTail {
                    memory_bytes: MIB / 2,
                    graph_bytes: MIB / 2,
                },
            )
            .await
            .unwrap();
        let ledger_path = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        let error = budget
            .reserve_request_tail(
                "extra",
                RequestWalTail {
                    memory_bytes: 1,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ClawError::ResourceLimit(ref message)
            if message.contains("dimension=request_tail_shared") && message.contains("limit_bytes=1048576")));
        assert_eq!(fs::read(&ledger_path).unwrap(), before);
        budget.release_request_tail("first").await.unwrap();
    }

    #[tokio::test]
    async fn request_tail_shared_limit_preserves_legacy_excess_and_allows_reduction() {
        const MIB: u64 = 1024 * 1024;
        let (directory, budget, _) = fixture_with_limits(StorageLimits {
            wal_reserve_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });
        budget
            .reserve_request_tail(
                "legacy",
                RequestWalTail {
                    memory_bytes: 4 * MIB,
                    graph_bytes: 4 * MIB,
                },
            )
            .await
            .unwrap();
        // Simulate an older durable ledger written before the shared cap existed.
        {
            let _guard = budget.lock().unwrap();
            let mut ledger = budget.read_current_ledger().unwrap();
            ledger
                .request_tails
                .get_mut("legacy")
                .unwrap()
                .remaining
                .memory_bytes += 1;
            budget.write_ledger(&ledger).unwrap();
        }
        let ledger_path = directory.path().join(".claw-storage-ledger.json");
        let before = fs::read(&ledger_path).unwrap();
        let error = budget
            .reserve_request_tail(
                "new",
                RequestWalTail {
                    memory_bytes: 1,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ClawError::ResourceLimit(ref message)
            if message.contains("dimension=request_tail_shared")));
        assert!(matches!(
            budget
                .consume_request_tail_with_top_up(
                    "legacy",
                    RequestWalTail {
                        memory_bytes: 1,
                        graph_bytes: 0
                    },
                    RequestWalTail {
                        memory_bytes: 1,
                        graph_bytes: 0
                    },
                    &[]
                )
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(fs::read(&ledger_path).unwrap(), before);

        // Moving existing commitment to a writer remains allowed. A verified
        // byte of WAL growth reduces the previously excessive commitment.
        let mut writer = budget
            .consume_request_tail_blocking(
                "legacy",
                RequestWalTail {
                    memory_bytes: 1,
                    graph_bytes: 0,
                },
            )
            .unwrap();
        let allocation = writer.wal_allocation_blocking().unwrap();
        File::create(directory.path().join("memory.db-wal"))
            .unwrap()
            .set_len(1)
            .unwrap();
        let receipt = allocation.receipt_from_vfs(1).unwrap();
        writer.commit_with_wal_receipt_blocking(&receipt).unwrap();
        let remaining = budget
            .request_tail_status("legacy")
            .await
            .unwrap()
            .unwrap()
            .remaining;
        assert_eq!(remaining.memory_bytes + remaining.graph_bytes, 8 * MIB);
        assert!(matches!(
            budget
                .reserve_request_tail(
                    "new",
                    RequestWalTail {
                        memory_bytes: 1,
                        graph_bytes: 0,
                    }
                )
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        budget.release_request_tail("legacy").await.unwrap();
        budget
            .reserve_request_tail(
                "new",
                RequestWalTail {
                    memory_bytes: 1,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        budget.release_request_tail("new").await.unwrap();
    }

    #[tokio::test]
    async fn issued_tail_keeps_receipt_requirement_across_reopen() {
        let (_directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        budget
            .reserve_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 400_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let mut step = budget
            .consume_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 200_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let allocation = step.wal_allocation().await.unwrap();
        let id = allocation.allocation_id().to_string();
        drop(allocation);
        drop(step);
        drop(budget);
        let reopened = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        let before = reopened
            .request_tail_status("trace")
            .await
            .unwrap()
            .unwrap();
        assert!(before.in_flight[0].receipt_required);
        assert!(before.in_flight[0].recovery_eligible);
        assert!(
            reopened
                .recover_request_tail_step("trace", &id, RequestWalTailOutcome::RolledBack)
                .await
                .is_err()
        );
        assert_eq!(
            reopened
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn measured_receipt_is_reusable_after_capacity_rejection() {
        let mut configured = limits();
        configured.wal_per_database_soft_bytes = 500_000;
        configured.wal_per_database_hard_bytes = 900_000;
        let (directory, budget, _) = fixture_with_limits(configured);
        budget
            .reserve_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 400_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let mut step = budget
            .consume_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 300_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        let receipt = step
            .wal_allocation()
            .await
            .unwrap()
            .receipt_from_vfs(75_000)
            .unwrap();
        let wal = File::create(directory.path().join("memory.db-wal")).unwrap();
        wal.set_len(800_000).unwrap();
        let before = fs::read(directory.path().join(".claw-storage-ledger.json")).unwrap();
        assert!(matches!(
            step.commit_with_wal_receipt(&receipt).await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(
            fs::read(directory.path().join(".claw-storage-ledger.json")).unwrap(),
            before
        );
        wal.set_len(75_000).unwrap();
        step.commit_with_wal_receipt(&receipt).await.unwrap();
        assert_eq!(
            budget
                .request_tail_status("trace")
                .await
                .unwrap()
                .unwrap()
                .remaining
                .memory_bytes,
            325_000
        );
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_request_tail_claim_has_one_owner() {
        let (_directory, budget, _) = fixture();
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let budget = Arc::clone(&budget);
            let barrier = Arc::clone(&barrier);
            workers.push(tokio::spawn(async move {
                barrier.wait().await;
                budget
                    .reserve_request_tail(
                        "same-trace",
                        RequestWalTail {
                            memory_bytes: 100_000,
                            graph_bytes: 0,
                        },
                    )
                    .await
            }));
        }
        barrier.wait().await;
        let first = workers.remove(0).await.unwrap();
        let second = workers.remove(0).await.unwrap();
        assert_ne!(first.is_ok(), second.is_ok());
        assert_eq!(
            budget.request_tail_owners().await.unwrap(),
            vec!["same-trace"]
        );
        budget.release_request_tail("same-trace").await.unwrap();
    }

    #[tokio::test]
    async fn database_wal_limits_count_only_each_database_and_keep_shared_limits() {
        let mut configured = limits();
        configured.wal_per_database_soft_bytes = 500_000;
        configured.wal_per_database_hard_bytes = 900_000;
        let (_directory, budget, _) = fixture_with_limits(configured);
        assert!(
            matches!(budget.reserve_blocking(&[StorageDemand { class: StorageClass::MemoryWal, bytes: 500_001 }]),
            Err(ClawError::ResourceLimit(ref message)) if message.contains("dimension=memory_wal_soft"))
        );
        budget
            .reserve_request_tail(
                "trace",
                RequestWalTail {
                    memory_bytes: 800_000,
                    graph_bytes: 0,
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(budget.reserve_blocking(&[StorageDemand { class: StorageClass::MemoryWalRecovery, bytes: 100_001 }]),
            Err(ClawError::ResourceLimit(ref message)) if message.contains("dimension=memory_wal_hard"))
        );
        let mut graph = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::GraphWalRecovery,
                bytes: 100_000,
            }])
            .unwrap();
        graph.release_blocking().unwrap();
        budget.release_request_tail("trace").await.unwrap();
    }

    #[tokio::test]
    async fn migration_keeps_old_reservations_and_rejects_missing_v2_tail_map() {
        let mut configured = limits();
        configured.wal_per_database_soft_bytes = 500_000;
        configured.wal_per_database_hard_bytes = 900_000;
        let (directory, budget, _) = fixture_with_limits(configured);
        let layout = budget.layout.clone();
        let pending = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 800_000,
            }])
            .unwrap();
        drop(pending);
        drop(budget);
        let path = directory.path().join(".claw-storage-ledger.json");
        let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        old["version"] = 1.into();
        old.as_object_mut().unwrap().remove("request_tails");
        for key in [
            "wal_per_database_soft_bytes",
            "wal_per_database_hard_bytes",
            "wal_transaction_growth_bytes",
            "backup_read_bytes_per_second",
            "backup_write_bytes_per_second",
            "backup_deadline_ms",
            "backup_burst_bytes",
        ] {
            old["layout"]["limits"].as_object_mut().unwrap().remove(key);
        }
        let original = old["reservations"].clone();
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let old_writer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(layout.root.join(".claw-storage-writers.lock"))
            .unwrap();
        old_writer.try_lock_shared().unwrap();
        assert!(
            matches!(StorageBudget::new(&layout.root, &layout.memory, &layout.graph, &layout.memory_backups, &layout.graph_backups, &layout.logs, layout.limits),
            Err(ClawError::Busy { ref scope, .. }) if scope == "storage_ledger_migration")
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            old
        );
        drop(old_writer);
        assert!(
            StorageBudget::new(
                &layout.root,
                &layout.memory,
                &layout.graph,
                &layout.memory_backups,
                &layout.graph_backups,
                &layout.logs,
                layout.limits
            )
            .is_err(),
            "normal startup must not migrate an old ledger"
        );
        let candidate = directory.path().join("candidate");
        fs::create_dir(&candidate).unwrap();
        for name in ["backups", "memory-backups", "logs"] {
            fs::create_dir(candidate.join(name)).unwrap();
        }
        fs::copy(&layout.memory, candidate.join("memory.db")).unwrap();
        fs::copy(&layout.graph, candidate.join("graph.db")).unwrap();
        let candidate_ledger = candidate.join(".claw-storage-ledger.json");
        fs::copy(&path, &candidate_ledger).unwrap();
        migrate_candidate_ledger(
            &candidate,
            &layout.root,
            &candidate.join("memory.db"),
            &candidate.join("graph.db"),
            &candidate.join("logs"),
            layout.limits,
        )
        .unwrap();
        let reopened = StorageBudget::new(
            &candidate,
            &candidate.join("memory.db"),
            &candidate.join("graph.db"),
            &candidate.join("memory-backups"),
            &candidate.join("backups"),
            &candidate.join("logs"),
            layout.limits,
        )
        .unwrap();
        let migrated: serde_json::Value =
            serde_json::from_slice(&fs::read(&candidate_ledger).unwrap()).unwrap();
        assert_eq!(migrated["version"], 3);
        assert_eq!(migrated["reservations"], original);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            old
        );
        assert_eq!(reopened.status().await.unwrap().reserved_bytes, 800_000);
        assert!(matches!(
            reopened.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 300_000
            }]),
            Err(ClawError::ResourceLimit(_))
        ));
        drop(reopened);
        let mut corrupt = migrated;
        corrupt.as_object_mut().unwrap().remove("request_tails");
        fs::write(&candidate_ledger, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(
            migrate_candidate_ledger(
                &candidate,
                &layout.root,
                &candidate.join("memory.db"),
                &candidate.join("graph.db"),
                &candidate.join("logs"),
                layout.limits
            )
            .is_err()
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(candidate_ledger).unwrap())
                .unwrap(),
            corrupt
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(),
            old
        );
    }
    #[tokio::test]
    async fn stale_reservations_remain_after_the_actual_writer_exits() {
        let (_directory, budget, _) = fixture();
        let layout = budget.layout.clone();
        let demand = [StorageDemand {
            class: StorageClass::MemoryDatabase,
            bytes: 800_000,
        }];
        let reservation = budget.reserve_blocking(&demand).unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _reservation = reservation;
            started_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
        });
        started_rx.recv().unwrap();
        drop(budget);
        let peer = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        assert_eq!(peer.status().await.unwrap().reservations, 1);
        assert!(matches!(
            peer.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 300_000
            }]),
            Err(ClawError::ResourceLimit(_))
        ));
        drop(peer);
        finish_tx.send(()).unwrap();
        writer.join().unwrap();
        let reopened = StorageBudget::new(
            &layout.root,
            &layout.memory,
            &layout.graph,
            &layout.memory_backups,
            &layout.graph_backups,
            &layout.logs,
            layout.limits,
        )
        .unwrap();
        assert_eq!(reopened.status().await.unwrap().reservations, 1);
        assert!(matches!(
            reopened.reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 300_000,
            }]),
            Err(ClawError::ResourceLimit(_))
        ));
    }

    #[test]
    fn storage_writer_lifecycle_is_shared_between_processes() {
        const CHILD_ROOT: &str = "CLAW_STORAGE_LOCK_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let peer = StorageBudget::new(
                &root,
                &root.join("memory.db"),
                &root.join("graph.db"),
                &root.join("memory-backups"),
                &root.join("graph-backups"),
                &root.join("logs"),
                limits(),
            )
            .unwrap();
            assert!(matches!(
                peer.reserve_blocking(&[StorageDemand {
                    class: StorageClass::MemoryDatabase,
                    bytes: 300_000
                }]),
                Err(ClawError::ResourceLimit(_))
            ));
            return;
        }
        let (directory, budget, _) = fixture();
        let reservation = budget
            .reserve_blocking(&[StorageDemand {
                class: StorageClass::MemoryDatabase,
                bytes: 800_000,
            }])
            .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage_budget::tests::storage_writer_lifecycle_is_shared_between_processes",
            ])
            .env(CHILD_ROOT, directory.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        drop(reservation);
    }

    #[test]
    fn request_tail_is_shared_between_processes() {
        const CHILD_ROOT: &str = "CLAW_STORAGE_TAIL_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let peer = StorageBudget::new(
                &root,
                &root.join("memory.db"),
                &root.join("graph.db"),
                &root.join("memory-backups"),
                &root.join("graph-backups"),
                &root.join("logs"),
                limits(),
            )
            .unwrap();
            assert!(
                peer.reserve_tail_sync(
                    "trace",
                    RequestWalTail {
                        memory_bytes: 1,
                        graph_bytes: 0
                    },
                    None
                )
                .is_err()
            );
            assert!(matches!(
                peer.release_tail_sync("trace"),
                Err(ClawError::Busy { .. })
            ));
            return;
        }
        let (directory, budget, _) = fixture();
        budget
            .reserve_tail_sync(
                "trace",
                RequestWalTail {
                    memory_bytes: 100_000,
                    graph_bytes: 0,
                },
                None,
            )
            .unwrap();
        let allocation = budget
            .consume_tail_sync(
                "trace",
                RequestWalTail {
                    memory_bytes: 50_000,
                    graph_bytes: 0,
                },
                Some(RequestWalTail::default()),
                &[],
            )
            .unwrap()
            .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage_budget::tests::request_tail_is_shared_between_processes",
            ])
            .env(CHILD_ROOT, directory.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        budget
            .finish_tail_sync(
                "trace",
                &allocation,
                RequestWalTailOutcome::RolledBack,
                None,
            )
            .unwrap();
        budget.release_tail_sync("trace").unwrap();
    }

    #[test]
    fn request_tail_shared_limit_is_enforced_between_processes() {
        const MIB: u64 = 1024 * 1024;
        const CHILD_ROOT: &str = "CLAW_STORAGE_SHARED_TAIL_LIMIT_TEST_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let peer = StorageBudget::new(
                &root,
                &root.join("memory.db"),
                &root.join("graph.db"),
                &root.join("memory-backups"),
                &root.join("graph-backups"),
                &root.join("logs"),
                StorageLimits {
                    wal_reserve_bytes: 8 * 1024 * 1024,
                    ..Default::default()
                },
            )
            .unwrap();
            peer.reserve_tail_sync(
                "child",
                RequestWalTail {
                    memory_bytes: MIB,
                    graph_bytes: MIB,
                },
                None,
            )
            .unwrap();
            assert!(matches!(
                peer.reserve_tail_sync(
                    "excess",
                    RequestWalTail {
                        memory_bytes: 0,
                        graph_bytes: 1
                    },
                    None
                ),
                Err(ClawError::ResourceLimit(_))
            ));
            return;
        }
        let (directory, budget, _) = fixture_with_limits(StorageLimits {
            wal_reserve_bytes: 8 * 1024 * 1024,
            ..Default::default()
        });
        budget
            .reserve_tail_sync(
                "parent",
                RequestWalTail {
                    memory_bytes: 3 * MIB,
                    graph_bytes: 3 * MIB,
                },
                None,
            )
            .unwrap();
        let mut writer = budget
            .consume_request_tail_blocking(
                "parent",
                RequestWalTail {
                    memory_bytes: MIB,
                    graph_bytes: 0,
                },
            )
            .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage_budget::tests::request_tail_shared_limit_is_enforced_between_processes",
            ])
            .env(CHILD_ROOT, directory.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        writer.release_blocking().unwrap();
        budget.release_tail_sync("parent").unwrap();
        budget.release_tail_sync("child").unwrap();
    }
}
