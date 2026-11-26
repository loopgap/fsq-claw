//! Interfaces for reserving space before a controlled durable write.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// The file category to which reserved growth will be charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageClass {
    MemoryDatabase,
    GraphDatabase,
    MemoryWal,
    GraphWal,
    /// Memory WAL growth for ACK, collection, or recovery.
    MemoryWalRecovery,
    /// Graph WAL growth for ACK, collection, or recovery.
    GraphWalRecovery,
    BackupsAndTemporary,
    LogsAndAudit,
    /// File media shares the graph quota and has a quarter-sized sublimit.
    MediaFiles,
}

/// An upper estimate of one category's growth during a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageDemand {
    pub class: StorageClass,
    pub bytes: u64,
}

/// WAL space still needed by one original request in each database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestWalTail {
    pub memory_bytes: u64,
    pub graph_bytes: u64,
}

/// One in-flight write for a request's original WAL reservation.
/// The first ordinary write has a zero tail and carries its own demands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestWalTailAllocation {
    pub allocation_id: String,
    pub tail: RequestWalTail,
    /// Non-WAL growth reserved for the same write.
    pub demands: Vec<StorageDemand>,
    /// True only when an exclusive writer-lifetime check observed old work.
    pub recovery_eligible: bool,
    /// This allocation was issued to the managed VFS and requires a receipt.
    #[serde(default)]
    pub receipt_required: bool,
}

/// Remaining and in-flight WAL reservations for one original trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestWalTailStatus {
    pub remaining: RequestWalTail,
    pub in_flight: Vec<RequestWalTailAllocation>,
}

/// A stopped writer's outcome, established from durable request state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestWalTailOutcome {
    Committed,
    RolledBack,
}

/// The managed SQLite database to which a WAL allocation belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalDatabase {
    Memory,
    Graph,
}

/// A durable WAL reservation handed to the trusted SQLite VFS.
/// This value is not a client or plugin capability and is never serialized.
#[derive(Debug)]
pub struct WalAllocation {
    allocation_id: String,
    database: WalDatabase,
    reserved_growth_bytes: u64,
    transaction_growth_limit_bytes: u64,
    request_trace_id: Option<String>,
}

/// A measurement made by the trusted VFS after the actual writer stopped.
/// This value is not a client or plugin capability and is never serialized.
#[derive(Debug)]
pub struct WalAllocationReceipt {
    allocation_id: String,
    database: WalDatabase,
    net_growth_bytes: u64,
}

impl WalAllocation {
    /// Construct only after the corresponding allocation is durable in the ledger.
    #[doc(hidden)]
    pub fn from_persisted(
        allocation_id: String,
        database: WalDatabase,
        reserved_growth_bytes: u64,
        transaction_growth_limit_bytes: u64,
    ) -> crate::Result<Self> {
        if allocation_id.is_empty()
            || allocation_id.len() > 256
            || reserved_growth_bytes == 0
            || transaction_growth_limit_bytes == 0
            || transaction_growth_limit_bytes > 2 * 1024 * 1024
        {
            return Err(crate::ClawError::Config(
                "invalid WAL allocation".to_string(),
            ));
        }
        Ok(Self {
            allocation_id,
            database,
            reserved_growth_bytes,
            transaction_growth_limit_bytes,
            request_trace_id: None,
        })
    }

    /// Construct only for an allocation whose original request owner is
    /// already durable in the storage ledger.
    #[doc(hidden)]
    pub fn from_persisted_request(
        allocation_id: String,
        database: WalDatabase,
        reserved_growth_bytes: u64,
        transaction_growth_limit_bytes: u64,
        request_trace_id: String,
    ) -> crate::Result<Self> {
        if request_trace_id.is_empty() || request_trace_id.len() > 256 {
            return Err(crate::ClawError::Config(
                "invalid WAL request owner".to_string(),
            ));
        }
        let mut allocation = Self::from_persisted(
            allocation_id,
            database,
            reserved_growth_bytes,
            transaction_growth_limit_bytes,
        )?;
        allocation.request_trace_id = Some(request_trace_id);
        Ok(allocation)
    }

    /// Identifier persisted with this reservation.
    #[must_use]
    pub fn allocation_id(&self) -> &str {
        &self.allocation_id
    }
    /// The one database whose WAL may grow.
    #[must_use]
    pub fn database(&self) -> WalDatabase {
        self.database
    }
    /// Maximum additional WAL space approved for this allocation.
    #[must_use]
    pub fn reserved_growth_bytes(&self) -> u64 {
        self.reserved_growth_bytes
    }
    /// Cumulative positive growth permitted for the whole transaction.
    #[must_use]
    pub fn transaction_growth_limit_bytes(&self) -> u64 {
        self.transaction_growth_limit_bytes
    }

    /// Original durable request owner; independent maintenance has no owner.
    #[must_use]
    pub fn request_trace_id(&self) -> Option<&str> {
        self.request_trace_id.as_deref()
    }

    /// Called only by the trusted SQLite VFS after writer work has stopped and
    /// net growth has been established under the writer lock, or after proving
    /// the writer never started. Unknown or failed IO must not use this method.
    pub fn receipt_from_vfs(self, net_growth_bytes: u64) -> crate::Result<WalAllocationReceipt> {
        if net_growth_bytes > self.reserved_growth_bytes {
            return Err(crate::ClawError::ResourceLimit(
                "WAL growth exceeds allocation".to_string(),
            ));
        }
        Ok(WalAllocationReceipt {
            allocation_id: self.allocation_id,
            database: self.database,
            net_growth_bytes,
        })
    }
}

impl WalAllocationReceipt {
    /// Identifier of the allocation whose result was measured.
    #[must_use]
    pub fn allocation_id(&self) -> &str {
        &self.allocation_id
    }
    /// Database whose WAL was measured.
    #[must_use]
    pub fn database(&self) -> WalDatabase {
        self.database
    }
    /// Portion of this allocation assigned to final net WAL growth.
    #[must_use]
    pub fn net_growth_bytes(&self) -> u64 {
        self.net_growth_bytes
    }
}

/// A reservation must outlive the actual writer, including a detached worker.
/// Dropping it without finishing leaves its durable reservation in place.
#[async_trait]
pub trait StorageReservation: Send {
    /// The write finished; make the reservation available after accounting.
    async fn commit(&mut self) -> crate::Result<()>;

    /// The write has stopped without committing and can release its reservation.
    async fn release(&mut self) -> crate::Result<()>;

    /// Issue one durable allocation to the trusted SQLite VFS.
    async fn wal_allocation(&mut self) -> crate::Result<WalAllocation> {
        Err(crate::ClawError::Execution(
            "WAL allocation unavailable".to_string(),
        ))
    }

    /// Issue a durable allocation from a synchronous writer.
    fn wal_allocation_blocking(&mut self) -> crate::Result<WalAllocation> {
        Err(crate::ClawError::Execution(
            "WAL allocation unavailable".to_string(),
        ))
    }

    /// Settle a committed writer with its trusted WAL measurement.
    async fn commit_with_wal_receipt(
        &mut self,
        _receipt: &WalAllocationReceipt,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "WAL settlement unavailable".to_string(),
        ))
    }

    /// Settle a confirmed rollback with its trusted WAL measurement.
    async fn release_with_wal_receipt(
        &mut self,
        _receipt: &WalAllocationReceipt,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "WAL settlement unavailable".to_string(),
        ))
    }

    /// Synchronous committed-writer settlement.
    fn commit_with_wal_receipt_blocking(
        &mut self,
        _receipt: &WalAllocationReceipt,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "WAL settlement unavailable".to_string(),
        ))
    }

    /// Synchronous confirmed-rollback settlement.
    fn release_with_wal_receipt_blocking(
        &mut self,
        _receipt: &WalAllocationReceipt,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "WAL settlement unavailable".to_string(),
        ))
    }

    /// Finish a write from a synchronous writer thread.
    fn commit_blocking(&mut self) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "synchronous storage reservation unavailable".to_string(),
        ))
    }

    /// Release a reservation after a synchronous write stopped without commit.
    fn release_blocking(&mut self) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "synchronous storage reservation unavailable".to_string(),
        ))
    }
}

/// The existing reservation modes used by a trusted SQLite WAL writer.
/// This is an internal storage request, not a client or plugin capability.
#[derive(Debug, Clone)]
pub enum WalWriteScope {
    /// A database write outside an active request, such as schema maintenance.
    Independent,
    /// An ordinary write for an already durable original request.
    Request { trace_id: String },
    /// The first write and future WAL tail of a new request.
    InitialRequest {
        trace_id: String,
        tail: RequestWalTail,
    },
}

/// Coordinates space reservations across runtime processes using one data root.
#[async_trait]
pub trait StorageLimiter: Send + Sync {
    /// Reserve all categories atomically or return busy/over-limit.
    async fn reserve(
        &self,
        demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>>;

    /// Reserve for a trusted WAL writer. Implementations may issue its allocation
    /// in the same durable update; `wal_allocation` must still hand it out once.
    /// The default preserves existing adapters' separate reservation and issuance.
    async fn reserve_wal_write(
        &self,
        scope: WalWriteScope,
        demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        match scope {
            WalWriteScope::Independent => self.reserve(demands).await,
            WalWriteScope::Request { trace_id } => {
                self.reserve_request_write(&trace_id, demands).await
            }
            WalWriteScope::InitialRequest { trace_id, tail } => {
                self.reserve_request_tail_and_write(&trace_id, tail, demands)
                    .await
            }
        }
    }

    /// Allocate a recovery WAL writer using the original request's tail.
    /// A retired request returns `None`; it must never be silently recreated.
    /// The default preserves existing adapters' reservation behavior.
    async fn replenish_request_tail_and_wal(
        &self,
        trace_id: &str,
        tail: RequestWalTail,
        demands: &[StorageDemand],
    ) -> crate::Result<Option<Box<dyn StorageReservation>>> {
        self.replenish_request_tail_and_write(trace_id, tail, demands)
            .await
    }

    /// Reserve an ordinary write for an already durable original request.
    /// This does not consume the request's future WAL tail.
    async fn reserve_request_write(
        &self,
        _trace_id: &str,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Reserve an ordinary request write from a synchronous writer.
    fn reserve_request_write_blocking(
        &self,
        _trace_id: &str,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Reserve a request's future WAL work before its durable claim.
    /// Prefer `reserve_request_tail_and_write` when the first write is known.
    async fn reserve_request_tail(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Atomically reserve the first ordinary write and its future WAL tail.
    async fn reserve_request_tail_and_write(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Transfer part of the same request's tail to an actual writer.
    async fn consume_request_tail(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Transfer a tail slice and reserve non-WAL growth in one ledger update.
    async fn consume_request_tail_and_write(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Atomically add a request's future WAL budget and allocate this write.
    async fn consume_request_tail_with_top_up(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
        _top_up: RequestWalTail,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Replenish only the current WAL deficit and allocate one write atomically.
    /// Returns `None` without creating a tail if this request has already retired.
    /// Existing capacity, owner and durable receipt checks still apply.
    async fn replenish_request_tail_and_write(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
        _demands: &[StorageDemand],
    ) -> crate::Result<Option<Box<dyn StorageReservation>>> {
        Err(crate::ClawError::Execution(
            "atomic request WAL replenishment unavailable".to_string(),
        ))
    }

    /// Transfer a tail slice to a synchronous writer.
    fn consume_request_tail_blocking(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Transfer a tail slice and reserve non-WAL growth for a synchronous writer.
    fn consume_request_tail_and_write_blocking(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Atomically top up and allocate a tail for a synchronous writer.
    fn consume_request_tail_with_top_up_blocking(
        &self,
        _trace_id: &str,
        _tail: RequestWalTail,
        _top_up: RequestWalTail,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Read a request tail without treating a missing record as zero.
    async fn request_tail_status(
        &self,
        _trace_id: &str,
    ) -> crate::Result<Option<RequestWalTailStatus>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// List the original trace identities with outstanding tails.
    async fn request_tail_owners(&self) -> crate::Result<Vec<String>> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Settle an old in-flight write only after its durable outcome is proved.
    /// An absent durable row does not by itself establish a rollback.
    async fn recover_request_tail_step(
        &self,
        _trace_id: &str,
        _allocation_id: &str,
        _outcome: RequestWalTailOutcome,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Release an unused tail after proving that no further request writes are due.
    /// A missing row alone does not prove that the request never existed.
    /// In-flight writers must have stopped and been settled first.
    async fn release_request_tail(&self, _trace_id: &str) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Settle a terminal request: shrink its tail margin to the post-terminal
    /// acknowledgment reserve and return the rest to the shared request-tail
    /// budget, retaining a main-database growth commitment until a measured
    /// checkpoint realizes it.
    async fn settle_request_tail(&self, _trace_id: &str) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Settle a terminal request that can never reach the acknowledgment flow
    /// (failed or cancelled): release the tail outright when no write for the
    /// trace is in flight, otherwise mark the record so its last in-flight
    /// write retires it at settlement. Without this, every failed or
    /// cancelled run would strand its tail margin in the shared budget until
    /// an acknowledgment that never comes.
    async fn settle_request_tail_without_acknowledgment(
        &self,
        _trace_id: &str,
    ) -> crate::Result<()> {
        Err(crate::ClawError::Execution(
            "request WAL reservation unavailable".to_string(),
        ))
    }

    /// Reserve from a synchronous writer without entering a Tokio runtime.
    fn reserve_blocking(
        &self,
        _demands: &[StorageDemand],
    ) -> crate::Result<Box<dyn StorageReservation>> {
        Err(crate::ClawError::Execution(
            "synchronous storage reservation unavailable".to_string(),
        ))
    }
}

/// Settle a completed write without reporting a retryable pre-write error.
pub async fn commit_storage_reservation(
    reservation: &mut dyn StorageReservation,
) -> crate::Result<()> {
    reservation.commit().await.map_err(|error| {
        crate::ClawError::Execution(format!(
            "write completed; storage reservation remains unsettled: {error}"
        ))
    })
}

/// The observed outcome of a controlled write.
/// `RolledBack` requires proof that the writer stopped and did not commit.
#[must_use]
pub enum StorageWriteOutcome<T> {
    /// The writer completed and committed its changes.
    Committed(T),
    /// The writer stopped and its changes were confirmed not to have committed.
    RolledBack(crate::ClawError),
    /// The writer's durable outcome is unknown and its reservation must remain.
    Uncertain(crate::ClawError),
}

/// Settle an existing reservation only after the write's real outcome is known.
/// A settlement worker that has started may finish after its waiter is dropped.
pub async fn settle_storage_write_outcome<T>(
    reservation: Option<&mut dyn StorageReservation>,
    outcome: StorageWriteOutcome<T>,
) -> crate::Result<T> {
    match outcome {
        StorageWriteOutcome::Committed(value) => {
            if let Some(reservation) = reservation {
                commit_storage_reservation(reservation).await?;
            }
            Ok(value)
        }
        StorageWriteOutcome::RolledBack(error) => {
            if let Some(reservation) = reservation {
                reservation.release().await.map_err(|release| {
                    crate::ClawError::Execution(format!(
                        "{error}; write rolled back but storage reservation remains: {release}"
                    ))
                })?;
            }
            Err(error)
        }
        StorageWriteOutcome::Uncertain(error) => Err(crate::ClawError::Execution(format!(
            "write outcome is uncertain: {error}"
        ))),
    }
}

/// Reserve before a write and settle only a confirmed outcome.
/// Cancellation before settlement drops the guard without releasing it. Once
/// settlement starts, its worker may finish even if the waiter is dropped.
pub async fn with_storage_reservation_outcome<T>(
    limiter: Option<&dyn StorageLimiter>,
    demands: &[StorageDemand],
    operation: impl std::future::Future<Output = StorageWriteOutcome<T>>,
) -> crate::Result<T> {
    let Some(limiter) = limiter else {
        return settle_storage_write_outcome(None, operation.await).await;
    };
    let mut reservation = limiter.reserve(demands).await?;
    settle_storage_write_outcome(Some(reservation.as_mut()), operation.await).await
}

/// Keep a reservation until the durable operation has actually returned.
/// If the caller is cancelled during the operation, dropping the guard leaves
/// the durable reservation in place rather than understating future usage.
pub async fn with_storage_reservation<T>(
    limiter: Option<&dyn StorageLimiter>,
    demands: &[StorageDemand],
    operation: impl std::future::Future<Output = crate::Result<T>>,
) -> crate::Result<T> {
    let Some(limiter) = limiter else {
        return operation.await;
    };
    let mut reservation = limiter.reserve(demands).await?;
    let outcome = match operation.await {
        Ok(value) => StorageWriteOutcome::Committed(value),
        Err(error) => StorageWriteOutcome::Uncertain(error),
    };
    settle_storage_write_outcome(Some(reservation.as_mut()), outcome).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counts {
        commits: AtomicUsize,
        releases: AtomicUsize,
        drops: AtomicUsize,
    }

    struct CountedReservation(Arc<Counts>);

    impl Drop for CountedReservation {
        fn drop(&mut self) {
            self.0.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl StorageReservation for CountedReservation {
        async fn commit(&mut self) -> crate::Result<()> {
            self.0.commits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn release(&mut self) -> crate::Result<()> {
            self.0.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct CountedLimiter(Arc<Counts>);

    #[async_trait]
    impl StorageLimiter for CountedLimiter {
        async fn reserve(
            &self,
            _demands: &[StorageDemand],
        ) -> crate::Result<Box<dyn StorageReservation>> {
            Ok(Box::new(CountedReservation(Arc::clone(&self.0))))
        }
    }

    fn busy() -> crate::ClawError {
        crate::ClawError::Busy {
            scope: "test".to_string(),
            limit: 1,
            active: 1,
        }
    }

    struct BusyReservation;

    #[async_trait]
    impl StorageReservation for BusyReservation {
        async fn commit(&mut self) -> crate::Result<()> {
            Err(crate::ClawError::Busy {
                scope: "storage_accounting".to_string(),
                limit: 1,
                active: 1,
            })
        }

        async fn release(&mut self) -> crate::Result<()> {
            Ok(())
        }
    }

    struct BusyOnCommit;

    struct BusyOnRelease;

    #[async_trait]
    impl StorageReservation for BusyOnRelease {
        async fn commit(&mut self) -> crate::Result<()> {
            Ok(())
        }

        async fn release(&mut self) -> crate::Result<()> {
            Err(busy())
        }
    }

    #[async_trait]
    impl StorageLimiter for BusyOnCommit {
        async fn reserve(
            &self,
            _demands: &[StorageDemand],
        ) -> crate::Result<Box<dyn StorageReservation>> {
            Ok(Box::new(BusyReservation))
        }
    }

    #[tokio::test]
    async fn committed_write_is_not_reported_as_retryable_busy() {
        let writes = AtomicUsize::new(0);
        let error = with_storage_reservation(Some(&BusyOnCommit), &[], async {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert!(matches!(error, crate::ClawError::Execution(_)));
        assert!(error.to_string().contains("write completed"));
        assert!(error.to_string().contains("unsettled"));
    }

    #[tokio::test]
    async fn confirmed_and_uncertain_outcomes_settle_only_what_is_known() {
        let counts = Arc::new(Counts::default());
        let limiter = CountedLimiter(Arc::clone(&counts));
        let value = with_storage_reservation_outcome(Some(&limiter), &[], async {
            StorageWriteOutcome::Committed(7)
        })
        .await
        .unwrap();
        assert_eq!(value, 7);
        assert_eq!(counts.commits.load(Ordering::SeqCst), 1);
        let rolled_back: crate::Result<()> =
            with_storage_reservation_outcome(Some(&limiter), &[], async {
                StorageWriteOutcome::RolledBack(busy())
            })
            .await;
        assert!(matches!(rolled_back, Err(crate::ClawError::Busy { .. })));
        assert_eq!(counts.releases.load(Ordering::SeqCst), 1);
        let uncertain: crate::Result<()> =
            with_storage_reservation_outcome(Some(&limiter), &[], async {
                StorageWriteOutcome::Uncertain(busy())
            })
            .await;
        assert!(
            matches!(uncertain, Err(crate::ClawError::Execution(ref message)) if message.contains("test"))
        );
        assert_eq!(counts.releases.load(Ordering::SeqCst), 1);
        assert_eq!(counts.drops.load(Ordering::SeqCst), 3);

        let without_reservation: crate::Result<()> =
            settle_storage_write_outcome(None, StorageWriteOutcome::Uncertain(busy())).await;
        assert!(matches!(
            without_reservation,
            Err(crate::ClawError::Execution(_))
        ));
    }

    #[tokio::test]
    async fn legacy_errors_remain_unchanged_without_limiter_and_uncertain_with_one() {
        let without_limiter =
            with_storage_reservation(None, &[], async { Err::<(), _>(busy()) }).await;
        assert!(matches!(
            without_limiter,
            Err(crate::ClawError::Busy { .. })
        ));
        let counts = Arc::new(Counts::default());
        let limiter = CountedLimiter(Arc::clone(&counts));
        let with_limiter =
            with_storage_reservation(Some(&limiter), &[], async { Err::<(), _>(busy()) }).await;
        assert!(matches!(with_limiter, Err(crate::ClawError::Execution(_))));
        assert_eq!(counts.commits.load(Ordering::SeqCst), 0);
        assert_eq!(counts.releases.load(Ordering::SeqCst), 0);
        assert_eq!(counts.drops.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_release_is_not_exposed_as_retryable_busy() {
        let mut reservation = BusyOnRelease;
        let result: crate::Result<()> = settle_storage_write_outcome(
            Some(&mut reservation),
            StorageWriteOutcome::RolledBack(busy()),
        )
        .await;
        assert!(
            matches!(result, Err(crate::ClawError::Execution(ref message))
            if message.contains("reservation remains") && message.contains("test"))
        );
    }
}
