//! Per-writer WAL growth accounting for the managed SQLite VFS.

use std::sync::{Arc, Mutex};

use claw_api::ClawError;
use claw_api::storage_budget::{WalAllocation, WalAllocationReceipt, WalDatabase};

const MAX_ALLOCATIONS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Writing,
    Unlocking,
    Finished,
    Detached,
    Consumed,
    Unknown,
}

struct Charge {
    allocation: WalAllocation,
    positive_growth: u64,
}

struct PendingWrite {
    expected_size: u64,
}

struct GrantState {
    phase: Phase,
    bound: bool,
    allocations: Vec<Charge>,
    initial_size: u64,
    current_size: u64,
    hard_limit: u64,
    positive_growth: u64,
    net_growth: u64,
    pending: Option<PendingWrite>,
    wrote_wal: bool,
}

/// A single SQLite writer's durable allocations and frozen growth limit.
#[doc(hidden)]
pub struct WalGrant {
    database: WalDatabase,
    growth_limit: u64,
    request_trace_id: Option<String>,
    state: Mutex<GrantState>,
}

/// Measurements frozen before SQLite releases its actual WAL writer lock.
#[doc(hidden)]
pub struct WalReceipts {
    pub positive_growth_bytes: u64,
    pub net_growth_bytes: u64,
    pub receipts: Vec<WalAllocationReceipt>,
}

fn state_error(message: &str) -> ClawError {
    ClawError::Execution(format!("WAL grant: {message}"))
}

impl WalGrant {
    /// Create a writer grant from an allocation already persisted in the ledger.
    pub fn new(first: WalAllocation) -> Result<Arc<Self>, ClawError> {
        let database = first.database();
        let growth_limit = first.transaction_growth_limit_bytes();
        let request_trace_id = first.request_trace_id().map(str::to_owned);
        Ok(Arc::new(Self {
            database,
            growth_limit,
            request_trace_id,
            state: Mutex::new(GrantState {
                phase: Phase::Ready,
                bound: false,
                allocations: vec![Charge {
                    allocation: first,
                    positive_growth: 0,
                }],
                initial_size: 0,
                current_size: 0,
                hard_limit: 0,
                positive_growth: 0,
                net_growth: 0,
                pending: None,
                wrote_wal: false,
            }),
        }))
    }

    /// Add a second persisted allocation to this writer before it is settled.
    pub fn add_allocation(&self, allocation: WalAllocation) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if !matches!(state.phase, Phase::Ready | Phase::Writing)
            || state.pending.is_some()
            || allocation.database() != self.database
            || allocation.transaction_growth_limit_bytes() != self.growth_limit
            || allocation.request_trace_id() != self.request_trace_id.as_deref()
            || state.allocations.len() == MAX_ALLOCATIONS
            || state
                .allocations
                .iter()
                .any(|entry| entry.allocation.allocation_id() == allocation.allocation_id())
        {
            return Err(state_error("allocation does not match the active writer"));
        }
        state.allocations.push(Charge {
            allocation,
            positive_growth: 0,
        });
        Ok(())
    }

    /// The database category fixed by the durable allocation.
    #[must_use]
    pub fn database(&self) -> WalDatabase {
        self.database
    }

    /// Finish only if no connection has ever claimed this grant.
    pub fn finish_unbound(&self) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if state.bound || state.phase != Phase::Ready {
            return Err(state_error("grant was bound or may have started"));
        }
        state.phase = Phase::Detached;
        Ok(())
    }

    pub(super) fn claim_binding(&self) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if state.bound || state.phase != Phase::Ready {
            return Err(state_error("grant already bound or consumed"));
        }
        state.bound = true;
        Ok(())
    }

    // Only the VFS calls this after acquiring SQLite's actual WAL writer lock.
    pub(super) fn begin_locked(&self, size: u64, hard_limit: u64) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if !state.bound || state.phase != Phase::Ready || hard_limit == 0 || size > hard_limit {
            return Err(state_error("cannot start bounded writer"));
        }
        state.initial_size = size;
        state.current_size = size;
        state.hard_limit = hard_limit;
        state.phase = Phase::Writing;
        Ok(())
    }

    // Reserve the possible physical extension before calling the parent VFS.
    pub(super) fn before_resize(&self, before: u64, after: u64) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if state.phase != Phase::Writing || state.pending.is_some() {
            return Err(state_error("writer is not ready"));
        }
        if before != state.current_size {
            state.phase = Phase::Unknown;
            return Err(state_error("WAL size changed outside the writer"));
        }
        if after > state.hard_limit {
            return Err(ClawError::ResourceLimit("WAL hard limit exceeded".into()));
        }
        let growth = after.saturating_sub(before);
        let total = state
            .positive_growth
            .checked_add(growth)
            .ok_or_else(|| ClawError::ResourceLimit("WAL growth overflow".into()))?;
        if total > self.growth_limit {
            return Err(ClawError::ResourceLimit(
                "WAL transaction growth limit exceeded".into(),
            ));
        }
        let available = state
            .allocations
            .iter()
            .try_fold(0_u64, |sum, entry| {
                sum.checked_add(entry.allocation.reserved_growth_bytes() - entry.positive_growth)
            })
            .ok_or_else(|| ClawError::ResourceLimit("WAL allocation overflow".into()))?;
        if growth > available {
            return Err(ClawError::ResourceLimit("WAL allocation exhausted".into()));
        }
        let mut remaining = growth;
        for entry in &mut state.allocations {
            let available = entry.allocation.reserved_growth_bytes() - entry.positive_growth;
            let charged = remaining.min(available);
            entry.positive_growth += charged;
            remaining -= charged;
            if remaining == 0 {
                break;
            }
        }
        state.positive_growth = total;
        state.pending = Some(PendingWrite {
            expected_size: after,
        });
        Ok(())
    }

    // The caller checks file size again after a successful delegated operation.
    pub(super) fn after_resize(&self, size: u64) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        let expected = state.pending.take().map(|pending| pending.expected_size);
        if state.phase != Phase::Writing || expected != Some(size) {
            state.phase = Phase::Unknown;
            return Err(state_error("WAL operation outcome is unknown"));
        }
        state.current_size = size;
        state.wrote_wal = true;
        Ok(())
    }

    pub(super) fn mark_unknown(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.phase = Phase::Unknown;
        }
    }

    // Measure before delegating SQLITE_SHM_UNLOCK for WAL_WRITE_LOCK.
    pub(super) fn freeze_locked(&self, size: u64) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if state.phase != Phase::Writing || state.pending.is_some() || size != state.current_size {
            state.phase = Phase::Unknown;
            return Err(state_error(
                "cannot establish final WAL size under writer lock",
            ));
        }
        state.net_growth = size.saturating_sub(state.initial_size);
        if state.net_growth > state.positive_growth {
            state.phase = Phase::Unknown;
            return Err(state_error("unattributed WAL growth"));
        }
        state.phase = Phase::Unlocking;
        Ok(())
    }

    pub(super) fn unlock_finished(&self, success: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.phase = if success && state.phase == Phase::Unlocking {
                if state.wrote_wal {
                    Phase::Finished
                } else {
                    Phase::Ready
                }
            } else {
                Phase::Unknown
            };
        }
    }

    // Only called while SQLx has drained its worker and locked the handle.
    pub(super) fn prepare_unbind(&self) -> Result<(), ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if !state.bound {
            return Err(state_error("grant was not bound"));
        }
        match state.phase {
            Phase::Ready | Phase::Finished => state.phase = Phase::Detached,
            _ => return Err(state_error("writer may still be active or unknown")),
        }
        Ok(())
    }

    pub(super) fn is_writing(&self) -> Result<bool, ClawError> {
        let state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        Ok(state.phase == Phase::Writing)
    }

    /// Consume receipts only after the writer stopped with a known result.
    pub fn take_receipts(&self) -> Result<WalReceipts, ClawError> {
        let mut state = self.state.lock().map_err(|_| state_error("poisoned"))?;
        if state.phase != Phase::Detached {
            return Err(state_error("writer outcome is not established"));
        }
        let positive_growth_bytes = state.positive_growth;
        let net_growth_bytes = state.net_growth;
        let mut remaining = net_growth_bytes;
        let mut shares = Vec::with_capacity(state.allocations.len());
        for entry in &state.allocations {
            let net = remaining.min(entry.positive_growth);
            shares.push(net);
            remaining -= net;
        }
        if remaining != 0 {
            state.phase = Phase::Unknown;
            return Err(state_error("cannot attribute final WAL growth"));
        }
        state.phase = Phase::Consumed;
        let receipts = std::mem::take(&mut state.allocations)
            .into_iter()
            .zip(shares)
            .map(|(entry, net)| entry.allocation.receipt_from_vfs(net))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(WalReceipts {
            positive_growth_bytes,
            net_growth_bytes,
            receipts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allocation(id: &str, bytes: u64, limit: u64) -> WalAllocation {
        WalAllocation::from_persisted(id.into(), WalDatabase::Memory, bytes, limit).unwrap()
    }

    fn request_allocation(id: &str, trace: &str) -> WalAllocation {
        WalAllocation::from_persisted_request(id.into(), WalDatabase::Memory, 10, 100, trace.into())
            .unwrap()
    }

    #[test]
    fn allocation_owners_must_match_exactly() {
        let request = WalGrant::new(request_allocation("first", "trace-one")).unwrap();
        assert!(
            request
                .add_allocation(request_allocation("wrong", "trace-two"))
                .is_err()
        );
        assert!(
            request
                .add_allocation(allocation("unowned", 10, 100))
                .is_err()
        );
        assert!(
            request
                .add_allocation(request_allocation("same", "trace-one"))
                .is_ok()
        );

        let unowned = WalGrant::new(allocation("first", 10, 100)).unwrap();
        assert!(
            unowned
                .add_allocation(request_allocation("owned", "trace-one"))
                .is_err()
        );
        assert!(unowned.add_allocation(allocation("same", 10, 100)).is_ok());
    }

    #[test]
    fn finish_unbound_and_claim_are_mutually_exclusive() {
        let grant = WalGrant::new(allocation("first", 10, 100)).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let bind_grant = Arc::clone(&grant);
        let bind_barrier = Arc::clone(&barrier);
        let binding = std::thread::spawn(move || {
            bind_barrier.wait();
            bind_grant.claim_binding().is_ok()
        });
        let finish_grant = Arc::clone(&grant);
        let finish_barrier = Arc::clone(&barrier);
        let finishing = std::thread::spawn(move || {
            finish_barrier.wait();
            finish_grant.finish_unbound().is_ok()
        });
        barrier.wait();
        let bound = binding.join().unwrap();
        let finished = finishing.join().unwrap();
        assert_ne!(bound, finished);
        if finished {
            assert!(grant.claim_binding().is_err());
            assert_eq!(grant.take_receipts().unwrap().net_growth_bytes, 0);
        } else {
            assert!(grant.take_receipts().is_err());
        }
    }

    #[test]
    fn finish_unbound_rejects_active_and_unknown_writers() {
        let grant = WalGrant::new(allocation("first", 10, 100)).unwrap();
        grant.claim_binding().unwrap();
        assert!(grant.finish_unbound().is_err());
        grant.begin_locked(0, 100).unwrap();
        assert!(grant.finish_unbound().is_err());
        grant.mark_unknown();
        assert!(grant.finish_unbound().is_err());
        assert!(grant.take_receipts().is_err());
    }

    #[test]
    fn overwrites_and_regrowth_have_distinct_totals() {
        let grant = WalGrant::new(allocation("first", 100, 200)).unwrap();
        grant.claim_binding().unwrap();
        grant.begin_locked(1000, 10_000).unwrap();
        grant.before_resize(1000, 1000).unwrap();
        grant.after_resize(1000).unwrap();
        grant.before_resize(1000, 1100).unwrap();
        grant.after_resize(1100).unwrap();
        grant.before_resize(1100, 1050).unwrap();
        grant.after_resize(1050).unwrap();
        grant
            .add_allocation(allocation("second", 100, 200))
            .unwrap();
        grant.before_resize(1050, 1150).unwrap();
        grant.after_resize(1150).unwrap();
        assert!(grant.before_resize(1150, 1151).is_err());
        grant.freeze_locked(1150).unwrap();
        grant.unlock_finished(true);
        grant.prepare_unbind().unwrap();
        let result = grant.take_receipts().unwrap();
        assert_eq!(
            (result.positive_growth_bytes, result.net_growth_bytes),
            (200, 150)
        );
        assert_eq!(result.receipts[0].net_growth_bytes(), 100);
        assert_eq!(result.receipts[1].net_growth_bytes(), 50);
        assert!(grant.take_receipts().is_err());
    }

    #[test]
    fn hard_limit_and_unknown_io_never_emit_false_receipts() {
        let grant = WalGrant::new(allocation("first", 100, 100)).unwrap();
        grant.claim_binding().unwrap();
        grant.begin_locked(10, 20).unwrap();
        assert!(grant.before_resize(10, 21).is_err());
        grant.before_resize(10, 20).unwrap();
        grant.mark_unknown();
        assert!(grant.freeze_locked(10).is_err());
        assert!(grant.take_receipts().is_err());
    }

    #[test]
    fn only_proven_unstarted_work_produces_zero_receipt() {
        let grant = WalGrant::new(allocation("first", 10, 100)).unwrap();
        grant.claim_binding().unwrap();
        grant.prepare_unbind().unwrap();
        let result = grant.take_receipts().unwrap();
        assert_eq!(result.net_growth_bytes, 0);
        assert_eq!(result.receipts[0].net_growth_bytes(), 0);
        assert!(grant.begin_locked(0, 100).is_err());
    }

    #[test]
    fn empty_lock_can_repeat_but_successful_overwrite_finishes_grant() {
        let grant = WalGrant::new(allocation("first", 10, 100)).unwrap();
        grant.claim_binding().unwrap();

        grant.begin_locked(10, 100).unwrap();
        grant.freeze_locked(10).unwrap();
        grant.unlock_finished(true);

        grant.begin_locked(10, 100).unwrap();
        grant.before_resize(10, 10).unwrap();
        grant.after_resize(10).unwrap();
        grant.freeze_locked(10).unwrap();
        grant.unlock_finished(true);
        assert!(grant.begin_locked(10, 100).is_err());
        grant.prepare_unbind().unwrap();
        let result = grant.take_receipts().unwrap();
        assert_eq!(result.positive_growth_bytes, 0);
        assert_eq!(result.net_growth_bytes, 0);
    }

    #[test]
    fn failed_unlock_cannot_issue_a_receipt() {
        let grant = WalGrant::new(allocation("first", 100, 100)).unwrap();
        grant.claim_binding().unwrap();
        grant.begin_locked(10, 100).unwrap();
        grant.before_resize(10, 20).unwrap();
        grant.after_resize(20).unwrap();
        grant.freeze_locked(20).unwrap();
        grant.unlock_finished(false);
        assert!(grant.prepare_unbind().is_err());
        assert!(grant.take_receipts().is_err());
    }

    #[test]
    fn failed_empty_unlock_does_not_reopen_or_issue_a_receipt() {
        let grant = WalGrant::new(allocation("first", 100, 100)).unwrap();
        grant.claim_binding().unwrap();
        grant.begin_locked(10, 100).unwrap();
        grant.freeze_locked(10).unwrap();
        grant.unlock_finished(false);
        assert!(grant.begin_locked(10, 100).is_err());
        assert!(grant.prepare_unbind().is_err());
        assert!(grant.take_receipts().is_err());
    }

    #[test]
    fn dropping_a_waiter_does_not_drop_the_writer_grant() {
        let waiter = WalGrant::new(allocation("first", 100, 100)).unwrap();
        waiter.claim_binding().unwrap();
        waiter.begin_locked(0, 100).unwrap();
        let writer = Arc::clone(&waiter);
        drop(waiter);
        writer.before_resize(0, 10).unwrap();
        writer.after_resize(10).unwrap();
        writer.freeze_locked(10).unwrap();
        writer.unlock_finished(true);
        writer.prepare_unbind().unwrap();
        assert_eq!(writer.take_receipts().unwrap().net_growth_bytes, 10);
    }
}
