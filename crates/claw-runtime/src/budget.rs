//! Bounded in-process admission for work and its waiters.

use std::sync::Arc;

use claw_api::ClawError;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// In-process limits; this does not impose a cross-process memory limit.
#[derive(Debug, Clone)]
pub struct AdmissionBudget {
    active: Arc<Semaphore>,
    waiting: Arc<Semaphore>,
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
            active_limit: active,
            waiting_limit: waiting,
        })
    }

    /// Reserve an active slot immediately or one of the bounded waiting slots.
    pub fn try_enter(&self) -> Result<WaitingPermit, ClawError> {
        if let Ok(active) = Arc::clone(&self.active).try_acquire_owned() {
            return Ok(WaitingPermit {
                active: Some(active),
                waiting: None,
                budget: self.clone(),
            });
        }
        let waiting = Arc::clone(&self.waiting).try_acquire_owned().map_err(|_| {
            let snapshot = self.snapshot();
            ClawError::Busy {
                scope: "runtime_tasks".to_string(),
                limit: self.active_limit.saturating_add(self.waiting_limit),
                active: snapshot.active.saturating_add(snapshot.waiting),
            }
        })?;
        Ok(WaitingPermit {
            active: None,
            waiting: Some(waiting),
            budget: self.clone(),
        })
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
    active: Option<OwnedSemaphorePermit>,
    waiting: Option<OwnedSemaphorePermit>,
    budget: AdmissionBudget,
}

impl WaitingPermit {
    /// Start work and transfer the execution slot to its actual owner.
    pub async fn start(mut self) -> Result<ActivePermit, ClawError> {
        let active = match self.active.take() {
            Some(active) => active,
            None => Arc::clone(&self.budget.active)
                .acquire_owned()
                .await
                .map_err(|_| ClawError::Execution("admission is closed".to_string()))?,
        };
        drop(self.waiting.take());
        Ok(ActivePermit { _permit: active })
    }
}

/// Holds an execution slot until the real work ends.
#[derive(Debug)]
pub struct ActivePermit {
    _permit: OwnedSemaphorePermit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
