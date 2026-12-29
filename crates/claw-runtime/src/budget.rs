//! Bounded in-process admission for work and its waiters.

use std::sync::Arc;

use claw_api::{BudgetPhase, ClawError, TaskBudget};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

/// Only for cancellable permit acquisition. Dropping a partial acquisition returns its slots.
pub(crate) async fn wait_for_permit<T>(
    budget: &TaskBudget,
    phase: BudgetPhase,
    acquire: impl Future<Output = T>,
) -> Option<T> {
    // Keep one FIFO position and defer the timer and subscription until contention.
    let permit = tokio::select! {
        biased;
        permit = acquire => permit,
        _ = budget.wait_cancelled(), if phase == BudgetPhase::Ordinary => return None,
        _ = async {
            let remaining = budget.remaining(phase);
            if !remaining.is_zero() {
                tokio::time::sleep(remaining).await;
            }
        } => return None,
    };
    // A permit can be assigned just before cancellation or expiry and polled afterwards.
    (!budget.remaining(phase).is_zero()).then_some(permit)
}

/// In-process limits; this does not impose a cross-process memory limit.
#[derive(Debug, Clone)]
pub struct AdmissionBudget {
    active: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
    released: Arc<Notify>,
    active_limit: usize,
    waiting_limit: usize,
}

/// Current occupied and available admission slots.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdmissionSnapshot {
    pub active: usize,
    pub waiting: usize,
    pub available_active: usize,
    pub available_waiting: usize,
}

impl AdmissionBudget {
    /// Create an admission boundary that rejects every request.
    #[must_use]
    pub fn closed() -> Self {
        let active = Arc::new(Semaphore::new(0));
        let waiting = Arc::new(Semaphore::new(0));
        active.close();
        waiting.close();
        Self {
            active,
            waiting,
            released: Arc::new(Notify::new()),
            active_limit: 0,
            waiting_limit: 0,
        }
    }

    /// Construct an admission boundary. Zero waiting slots are permitted.
    pub fn new(active: usize, waiting: usize) -> Result<Self, ClawError> {
        if active == 0
            || active > Semaphore::MAX_PERMITS
            || waiting > Semaphore::MAX_PERMITS
            || active.checked_add(waiting).is_none()
        {
            return Err(ClawError::Config("invalid admission limits".to_string()));
        }
        Ok(Self {
            active: Arc::new(Semaphore::new(active)),
            waiting: Arc::new(Semaphore::new(waiting)),
            released: Arc::new(Notify::new()),
            active_limit: active,
            waiting_limit: waiting,
        })
    }

    /// Reserve an active slot immediately or one of the bounded waiting slots.
    pub fn try_enter(&self) -> Result<WaitingPermit, ClawError> {
        let slot = Arc::clone(&self.active).try_acquire_owned().ok();
        let waiting = if slot.is_some() {
            None
        } else {
            let permit = Arc::clone(&self.waiting).try_acquire_owned().map_err(|_| {
                let snapshot = self.snapshot();
                ClawError::Busy {
                    scope: "runtime_tasks".to_string(),
                    limit: self.active_limit.saturating_add(self.waiting_limit),
                    active: snapshot.active.saturating_add(snapshot.waiting),
                }
            })?;
            Some((permit, Arc::clone(&self.active)))
        };
        Ok(WaitingPermit {
            active: ActivePermit {
                slot,
                released: Arc::clone(&self.released),
            },
            waiting,
        })
    }

    /// Observe drain without reserving any of the workers' capacity.
    pub(crate) async fn wait_until_idle(&self) {
        loop {
            // Register before inspecting capacity so the final release cannot be lost.
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if self.active.available_permits() == self.active_limit {
                return;
            }
            released.await;
        }
    }

    /// Observe occupied and free slots without changing admission.
    #[must_use]
    pub fn snapshot(&self) -> AdmissionSnapshot {
        let available_active = self.active.available_permits();
        let available_waiting = self.waiting.available_permits();
        AdmissionSnapshot {
            active: self.active_limit.saturating_sub(available_active),
            waiting: self.waiting_limit.saturating_sub(available_waiting),
            available_active,
            available_waiting,
        }
    }
}

/// Holds admission while a request has not started real work.
#[derive(Debug)]
pub struct WaitingPermit {
    active: ActivePermit,
    waiting: Option<(OwnedSemaphorePermit, Arc<Semaphore>)>,
}

impl WaitingPermit {
    pub(crate) fn has_active_slot(&self) -> bool {
        self.active.slot.is_some()
    }

    /// Start work and transfer the execution slot to its actual owner.
    pub async fn start(mut self) -> Result<ActivePermit, ClawError> {
        if let Some((_waiting, slots)) = self.waiting {
            let slot = slots
                .acquire_owned()
                .await
                .map_err(|_| ClawError::Execution("admission is closed".to_string()))?;
            self.active.slot = Some(slot);
        }
        Ok(self.active)
    }
}

/// Holds an execution slot until the real work ends.
#[derive(Debug)]
pub struct ActivePermit {
    slot: Option<OwnedSemaphorePermit>,
    released: Arc<Notify>,
}

impl Drop for ActivePermit {
    fn drop(&mut self) {
        // A cancelled acquisition may also return a slot assigned by the semaphore.
        drop(self.slot.take());
        self.released.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn ordinary_cancellation_preserves_queued_recovery_and_releases_assigned_slots() {
        let lanes = AdmissionBudget::new(1, 2).unwrap();
        let held = lanes.try_enter().unwrap().start().await.unwrap();
        let budget = TaskBudget::new(claw_api::ResourceLimits::default(), Instant::now()).unwrap();
        let acquire = |phase| wait_for_permit(&budget, phase, lanes.try_enter().unwrap().start());
        let mut ordinary = std::pin::pin!(acquire(BudgetPhase::Ordinary));
        let mut recovery = std::pin::pin!(acquire(BudgetPhase::Recovery));
        assert!(futures::poll!(&mut ordinary).is_pending());
        assert!(futures::poll!(&mut recovery).is_pending());
        drop(held);
        budget.cancel();
        assert!(futures::poll!(&mut recovery).is_pending());
        assert!(ordinary.await.is_none());
        let permit = recovery.await.unwrap().unwrap();
        assert_eq!(lanes.snapshot().waiting, 0);
        assert_eq!(lanes.snapshot().active, 1);
        drop(permit);
    }

    #[tokio::test]
    async fn drain_observes_abandoned_reservations_and_cancelled_handoffs() {
        let budget = AdmissionBudget::new(1, 1).unwrap();
        let reserved = budget.try_enter().unwrap();
        let mut queued = Box::pin(budget.try_enter().unwrap().start());
        assert!(futures::poll!(&mut queued).is_pending());
        let drain = budget.wait_until_idle();
        tokio::pin!(drain);
        assert!(futures::poll!(&mut drain).is_pending());
        drop(reserved);
        // The queued future has been assigned the slot but has not resumed yet.
        assert!(futures::poll!(&mut drain).is_pending());
        drop(queued);
        tokio::time::timeout(Duration::from_secs(1), drain)
            .await
            .unwrap();
        assert_eq!(budget.snapshot().available_waiting, 1);
        let active = budget.try_enter().unwrap().start().await.unwrap();
        let mut drain = Box::pin(budget.wait_until_idle());
        assert!(futures::poll!(&mut drain).is_pending());
        drop(active);
        assert!(futures::poll!(&mut drain).is_ready());
        let idle = std::pin::pin!(budget.wait_until_idle());
        assert!(futures::poll!(idle).is_ready());
    }

    #[tokio::test]
    async fn eight_active_and_sixteen_waiting_are_bounded() {
        let admission = AdmissionBudget::new(8, 16).unwrap();
        let mut active = Vec::new();
        for _ in 0..8 {
            active.push(admission.try_enter().unwrap().start().await.unwrap());
        }
        let mut waiting = Vec::new();
        for _ in 0..16 {
            waiting.push(admission.try_enter().unwrap());
        }
        assert_eq!(admission.snapshot().active, 8);
        assert_eq!(admission.snapshot().waiting, 16);
        assert!(matches!(admission.try_enter(), Err(ClawError::Busy { .. })));
        drop(waiting.pop());
        assert_eq!(admission.snapshot().waiting, 15);
        drop(active.pop());
        let next = waiting.pop().unwrap().start().await.unwrap();
        assert_eq!(admission.snapshot().active, 8);
        assert_eq!(admission.snapshot().waiting, 14);
        drop(next);
        drop(active);
        drop(waiting);
        assert_eq!(admission.snapshot().active, 0);
        assert_eq!(admission.snapshot().waiting, 0);
    }

    #[tokio::test]
    async fn zero_waiting_and_timeout_preserve_real_worker_slot() {
        let admission = AdmissionBudget::new(1, 0).unwrap();
        let permit = admission.try_enter().unwrap().start().await.unwrap();
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        let mut worker = tokio::spawn(async move {
            let _permit = permit;
            let _ = receive.await;
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut worker)
                .await
                .is_err()
        );
        assert_eq!(admission.snapshot().active, 1);
        assert!(matches!(admission.try_enter(), Err(ClawError::Busy { .. })));
        send.send(()).unwrap();
        worker.await.unwrap();
        assert!(admission.try_enter().is_ok());
    }

    #[test]
    fn closed_admission_rejects_entry() {
        let admission = AdmissionBudget::closed();
        assert!(admission.try_enter().is_err());
        assert_eq!(admission.snapshot().available_active, 0);
        assert_eq!(admission.snapshot().available_waiting, 0);
    }
}
