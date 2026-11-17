use super::{
    MemoryWriteFailure, SessionManager, memory_storage_demands, serialize_budget_checkpoint,
    validate_budget_advance, with_memory_reservation,
};
use crate::GraphOwner;
use claw_api::ClawError;
use claw_api::budget::{BudgetCheckpoint, ResourceLimits, WorkReservation};
use claw_api::storage_budget::{RequestWalTail, StorageClass, WalDatabase};
use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};
use sqlx::{Connection, Sqlite, SqliteConnection, Transaction};
use std::sync::Arc;

enum DependencyMutation {
    Budget {
        owner: GraphOwner,
        checkpoint: BudgetCheckpoint,
        encoded: String,
    },
    Begin {
        owner: GraphOwner,
        call_id: String,
        resource: String,
        checkpoint: BudgetCheckpoint,
        payload: usize,
    },
    Status {
        owner: GraphOwner,
        call_id: String,
        status: &'static str,
    },
}

impl DependencyMutation {
    fn owner(&self) -> &GraphOwner {
        match self {
            Self::Budget { owner, .. } | Self::Begin { owner, .. } | Self::Status { owner, .. } => {
                owner
            }
        }
    }

    fn recovery(&self) -> bool {
        match self {
            Self::Budget { checkpoint, .. } => checkpoint.cancelled,
            Self::Begin { .. } => false,
            Self::Status { .. } => true,
        }
    }

    fn payload(&self) -> usize {
        match self {
            Self::Budget { encoded, .. } => encoded.len(),
            Self::Begin { payload, .. } => *payload,
            Self::Status { call_id, .. } => call_id.len(),
        }
    }

    async fn execute(&self, connection: &mut SqliteConnection) -> Result<(), MemoryWriteFailure> {
        match self {
            Self::Budget {
                owner,
                checkpoint,
                encoded,
            } => {
                write_budget(
                    connection,
                    BudgetTarget {
                        namespace: &owner.namespace,
                        thread_id: &owner.thread_id,
                        request_id: &owner.request_id,
                        expected_trace: Some(&owner.trace_id),
                    },
                    checkpoint,
                    encoded,
                )
                .await
            }
            Self::Begin {
                owner,
                call_id,
                resource,
                checkpoint,
                ..
            } => write_begin(connection, owner, call_id, resource, checkpoint, true).await,
            Self::Status {
                owner,
                call_id,
                status,
            } => write_status(connection, owner, call_id, status, true).await,
        }
    }
}

#[derive(Clone)]
enum DependencyWritePermit {
    Request(WorkReservation),
    Control {
        _permit: Arc<crate::budget::ActivePermit>,
    },
}

impl From<WorkReservation> for DependencyWritePermit {
    fn from(work: WorkReservation) -> Self {
        Self::Request(work)
    }
}

impl DependencyWritePermit {
    fn mark_retained(&self) {
        if let Self::Request(work) = self {
            work.mark_retained();
        }
    }
}

struct DependencyWait {
    work: DependencyWritePermit,
    finished: bool,
}

impl Drop for DependencyWait {
    fn drop(&mut self) {
        if !self.finished {
            self.work.mark_retained();
        }
    }
}

fn unavailable() -> ClawError {
    ClawError::Execution(
        "managed dependency write unavailable without its original work and request identity"
            .to_string(),
    )
}

fn validate_identity(owner: &GraphOwner, extra: &[&str]) -> Result<(), ClawError> {
    let values = [
        owner.namespace.as_str(),
        owner.thread_id.as_str(),
        owner.request_id.as_str(),
        owner.trace_id.as_str(),
    ];
    let mut total = 0_usize;
    for value in values.into_iter().chain(extra.iter().copied()) {
        if value.trim().is_empty() || value.len() > ResourceLimits::default().max_item_bytes {
            return Err(ClawError::Config(
                "dependency work identity is empty or too large".to_string(),
            ));
        }
        total = total.checked_add(value.len()).ok_or_else(|| {
            ClawError::ResourceLimit("dependency work identity is too large".to_string())
        })?;
    }
    if total > ResourceLimits::default().max_retained_bytes {
        return Err(ClawError::ResourceLimit(
            "dependency work identity is too large".to_string(),
        ));
    }
    Ok(())
}

fn validate_begin(checkpoint: &BudgetCheckpoint) -> Result<(), ClawError> {
    let _ = serialize_budget_checkpoint(checkpoint)?;
    if checkpoint.cancelled || chrono::Utc::now() >= checkpoint.deadline_utc {
        return Err(ClawError::ResourceLimit(
            "dependency work is cancelled or its deadline has expired".to_string(),
        ));
    }
    Ok(())
}

async fn finish_transaction(
    transaction: Transaction<'_, Sqlite>,
    result: Result<(), ClawError>,
    managed: bool,
) -> Result<(), MemoryWriteFailure> {
    match result {
        Ok(()) => transaction
            .commit()
            .await
            .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))),
        Err(error) => match transaction.rollback().await {
            Ok(()) => Err(MemoryWriteFailure::NotCommitted(error)),
            Err(rollback) if managed => Err(MemoryWriteFailure::Unknown(ClawError::Database(
                format!("{error}; rollback failed: {rollback}"),
            ))),
            Err(_) => Err(MemoryWriteFailure::Unknown(error)),
        },
    }
}

struct BudgetTarget<'a> {
    namespace: &'a str,
    thread_id: &'a str,
    request_id: &'a str,
    expected_trace: Option<&'a str>,
}

async fn write_budget(
    connection: &mut SqliteConnection,
    target: BudgetTarget<'_>,
    checkpoint: &BudgetCheckpoint,
    encoded: &str,
) -> Result<(), MemoryWriteFailure> {
    let BudgetTarget {
        namespace,
        thread_id,
        request_id,
        expected_trace,
    } = target;
    let managed = expected_trace.is_some();
    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
    let result: Result<(), ClawError> = async {
        let previous: Option<(Option<String>,)> = if let Some(expected_trace) = expected_trace {
            let row: Option<(String, Option<String>)> = sqlx::query_as(
                "SELECT trace_id, budget_json FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
            )
            .bind(namespace).bind(thread_id).bind(request_id)
            .fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            match row {
                Some((trace_id, budget)) if trace_id == expected_trace => Some((budget,)),
                Some(_) => return Err(ClawError::Execution("dependency work request identity mismatch".to_string())),
                None => None,
            }
        } else {
            sqlx::query_as("SELECT budget_json FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?")
                .bind(namespace).bind(thread_id).bind(request_id)
                .fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?
        };
        let previous = previous
            .ok_or_else(|| ClawError::NotFound(format!("request {namespace}/{thread_id}/{request_id}")))?
            .0
            .ok_or_else(|| ClawError::Execution("cannot initialize an existing request's unknown budget".to_string()))?;
        let old: BudgetCheckpoint = serde_json::from_str(&previous)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        validate_budget_advance(&old, checkpoint)?;
        let result = sqlx::query("UPDATE runtime_requests SET budget_json = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND budget_json = ?")
            .bind(encoded).bind(namespace).bind(thread_id).bind(request_id).bind(previous)
            .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if result.rows_affected() != 1 {
            return Err(ClawError::Execution("request budget changed during update".to_string()));
        }
        Ok(())
    }.await;
    finish_transaction(tx, result, managed).await
}

async fn write_begin(
    connection: &mut SqliteConnection,
    owner: &GraphOwner,
    call_id: &str,
    resource: &str,
    checkpoint: &BudgetCheckpoint,
    managed: bool,
) -> Result<(), MemoryWriteFailure> {
    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
    let result: Result<(), ClawError> = async {
        let request: Option<(String, Option<String>, String)> = sqlx::query_as("SELECT trace_id, budget_json, lifecycle_state FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?")
            .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id)
            .fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        let (trace_id, previous, lifecycle_state) = request.ok_or_else(|| ClawError::NotFound("dependency work request".to_string()))?;
        if trace_id != owner.trace_id {
            return Err(ClawError::Execution("dependency work request identity mismatch".to_string()));
        }
        if !matches!(lifecycle_state.as_str(), "accepted" | "running") {
            return Err(ClawError::Execution("dependency work request is not active".to_string()));
        }
        let previous = previous.ok_or_else(|| ClawError::Execution("dependency work requires the original request budget".to_string()))?;
        let old: BudgetCheckpoint = serde_json::from_str(&previous).map_err(|error| ClawError::Serialization(error.to_string()))?;
        if old != *checkpoint {
            return Err(ClawError::Execution("dependency work budget is not the persisted checkpoint".to_string()));
        }
        let (active, duplicate): (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM runtime_dependency_work WHERE resource = ? AND (status IS NULL OR status != 'completed')), EXISTS(SELECT 1 FROM runtime_dependency_work WHERE namespace = ? AND thread_id = ? AND request_id = ? AND call_id = ?)")
            .bind(resource).bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(call_id)
            .fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if duplicate != 0 {
            return Err(ClawError::Busy { scope: "dependency_call".to_string(), limit: 1, active: 1 });
        }
        let active = usize::try_from(active).map_err(|_| ClawError::Serialization("invalid dependency work count".to_string()))?;
        let limit = checkpoint.limits.active_tasks.min(8);
        if active >= limit {
            return Err(ClawError::Busy { scope: "dependency_resource".to_string(), limit, active });
        }
        sqlx::query("INSERT INTO runtime_dependency_work (namespace, thread_id, request_id, trace_id, call_id, resource, deadline_utc, status, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, 'prepared', ?)")
            .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&owner.trace_id)
            .bind(call_id).bind(resource).bind(checkpoint.deadline_utc.to_rfc3339()).bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
    }.await;
    finish_transaction(tx, result, managed).await
}

async fn write_status(
    connection: &mut SqliteConnection,
    owner: &GraphOwner,
    call_id: &str,
    status: &str,
    managed: bool,
) -> Result<(), MemoryWriteFailure> {
    let query = sqlx::query("UPDATE runtime_dependency_work SET status = ?, updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND call_id = ? AND (status IN ('prepared', 'uncertain') OR status = ?)")
        .bind(status).bind(chrono::Utc::now().to_rfc3339()).bind(&owner.namespace).bind(&owner.thread_id)
        .bind(&owner.request_id).bind(&owner.trace_id).bind(call_id).bind(status);
    if managed {
        let mut tx = connection
            .begin()
            .await
            .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
        let result = query
            .execute(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))
            .and_then(|result| {
                if result.rows_affected() == 1 {
                    Ok(())
                } else {
                    Err(ClawError::Execution(
                        "dependency work is missing or already ended".to_string(),
                    ))
                }
            });
        finish_transaction(tx, result, true).await
    } else {
        let result = query
            .execute(connection)
            .await
            .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
        if result.rows_affected() != 1 {
            return Err(MemoryWriteFailure::NotCommitted(ClawError::Execution(
                "dependency work is missing or already ended".to_string(),
            )));
        }
        Ok(())
    }
}

impl SessionManager {
    async fn managed_dependency_write(
        &self,
        mutation: DependencyMutation,
        work: impl Into<DependencyWritePermit> + Send,
    ) -> Result<(), ClawError> {
        let work = work.into();
        let limits = self
            .storage
            .get()
            .ok_or_else(|| {
                ClawError::Execution("managed session storage limits are unavailable".to_string())
            })?
            .limits;
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ClawError::Execution("managed session accounting is unavailable".to_string())
        })?;
        let vfs = self.wal_vfs.get().cloned().ok_or_else(unavailable)?;
        let pool = self.pool.clone();
        let gate = Arc::clone(&self.runtime_write_gate);
        let mut wait = DependencyWait {
            work: work.clone(),
            finished: false,
        };
        let worker = tokio::spawn(async move {
            let _work = work;
            let _gate = gate.lock_owned().await;
            let trace_id = mutation.owner().trace_id.as_str();
            let recovery = mutation.recovery();
            let mut demands = memory_storage_demands(mutation.payload(), recovery, true);
            let mut request_bound = true;
            let guard = if recovery {
                demands.retain(|demand| demand.class != StorageClass::MemoryWalRecovery);
                match limiter.request_tail_status(trace_id).await? {
                    // The request's tail record already retired (a failed or
                    // cancelled terminal released it). Reserve the same
                    // single-transaction WAL growth ceiling on the shared
                    // budget so the dependency ledger still records the call's
                    // outcome — an unresolved row would permanently hold the
                    // resource hostage in `begin_dependency_work`. The plain
                    // reservation carries no request owner, so the WAL
                    // allocation binds to no request below.
                    None => {
                        request_bound = false;
                        let mut fallback = memory_storage_demands(mutation.payload(), false, true);
                        for demand in &mut fallback {
                            if demand.class == StorageClass::MemoryWal {
                                demand.bytes = limits.wal_transaction_growth_bytes;
                            }
                        }
                        limiter.reserve(&fallback).await?
                    }
                    Some(available) => {
                        let tail = RequestWalTail {
                            memory_bytes: limits.wal_transaction_growth_bytes,
                            graph_bytes: 0,
                        };
                        let top_up = RequestWalTail {
                            memory_bytes: tail
                                .memory_bytes
                                .saturating_sub(available.remaining.memory_bytes),
                            graph_bytes: 0,
                        };
                        limiter
                            .consume_request_tail_with_top_up(trace_id, tail, top_up, &demands)
                            .await?
                    }
                }
            } else {
                for demand in &mut demands {
                    if demand.class == StorageClass::MemoryWal {
                        demand.bytes = limits.wal_transaction_growth_bytes;
                    }
                }
                limiter.reserve_request_write(trace_id, &demands).await?
            };
            let reservation = ManagedWalReservation::new(
                guard,
                WalDatabase::Memory,
                request_bound.then_some(trace_id),
            )
            .await
            .map_err(|error| {
                ClawError::Execution(format!("dependency WAL allocation is uncertain: {error}"))
            })?;
            let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let outcome = match connection.parts() {
                Ok((connection, _)) => mutation.execute(connection).await,
                Err(error) => Err(MemoryWriteFailure::Unknown(error)),
            };
            match outcome {
                Ok(()) => connection.finish(ManagedWalOutcome::Committed).await,
                Err(MemoryWriteFailure::NotCommitted(error)) => {
                    connection.finish(ManagedWalOutcome::RolledBack).await?;
                    Err(error)
                }
                Err(MemoryWriteFailure::Unknown(error)) => Err(connection.discard(error).await),
            }
        });
        let result = worker.await.map_err(|error| {
            ClawError::Execution(format!("dependency write worker failed: {error}"))
        });
        wait.finished = true;
        result?
    }

    /// Advance an existing request's budget without resetting its original limits.
    pub async fn update_request_budget(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        checkpoint: &BudgetCheckpoint,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(unavailable());
        }
        let encoded = serialize_budget_checkpoint(checkpoint)?;
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            encoded.len(),
            checkpoint.cancelled,
            true,
            async {
                let _gate = self.runtime_write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                write_budget(
                    &mut connection,
                    BudgetTarget {
                        namespace,
                        thread_id,
                        request_id,
                        expected_trace: None,
                    },
                    checkpoint,
                    &encoded,
                )
                .await
                .map_err(MemoryWriteFailure::into_error)
            },
        )
        .await
    }

    pub(crate) async fn update_request_budget_for_owner(
        &self,
        owner: &GraphOwner,
        checkpoint: &BudgetCheckpoint,
        work: WorkReservation,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_none() {
            let _work = work;
            return self
                .update_request_budget(
                    &owner.namespace,
                    &owner.thread_id,
                    &owner.request_id,
                    checkpoint,
                )
                .await;
        }
        validate_identity(owner, &[])?;
        let encoded = serialize_budget_checkpoint(checkpoint)?;
        self.managed_dependency_write(
            DependencyMutation::Budget {
                owner: owner.clone(),
                checkpoint: checkpoint.clone(),
                encoded,
            },
            work,
        )
        .await
    }

    pub(crate) async fn update_request_budget_for_control(
        &self,
        owner: &GraphOwner,
        checkpoint: &BudgetCheckpoint,
        permit: Arc<crate::budget::ActivePermit>,
    ) -> Result<(), ClawError> {
        if !checkpoint.cancelled {
            return Err(ClawError::Config(
                "control work can only persist a cancelled request budget".to_string(),
            ));
        }
        if self.wal_vfs.get().is_none() {
            let _permit = permit;
            return self
                .update_request_budget(
                    &owner.namespace,
                    &owner.thread_id,
                    &owner.request_id,
                    checkpoint,
                )
                .await;
        }
        validate_identity(owner, &[])?;
        let encoded = serialize_budget_checkpoint(checkpoint)?;
        self.managed_dependency_write(
            DependencyMutation::Budget {
                owner: owner.clone(),
                checkpoint: checkpoint.clone(),
                encoded,
            },
            DependencyWritePermit::Control { _permit: permit },
        )
        .await
    }

    /// Reserve a trusted dependency resource before starting external work.
    pub async fn begin_dependency_work(
        &self,
        owner: &GraphOwner,
        call_id: &str,
        resource: &str,
        checkpoint: &BudgetCheckpoint,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(unavailable());
        }
        let size = serialize_budget_checkpoint(checkpoint)?
            .len()
            .saturating_add(resource.len())
            .saturating_add(call_id.len());
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            size,
            false,
            true,
            async {
                validate_identity(owner, &[call_id, resource])?;
                validate_begin(checkpoint)?;
                let _gate = self.runtime_write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                write_begin(&mut connection, owner, call_id, resource, checkpoint, false)
                    .await
                    .map_err(MemoryWriteFailure::into_error)
            },
        )
        .await
    }

    pub(crate) async fn begin_dependency_work_for_owner(
        &self,
        owner: &GraphOwner,
        call_id: &str,
        resource: &str,
        checkpoint: &BudgetCheckpoint,
        work: WorkReservation,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_none() {
            let _work = work;
            return self
                .begin_dependency_work(owner, call_id, resource, checkpoint)
                .await;
        }
        validate_identity(owner, &[call_id, resource])?;
        validate_begin(checkpoint)?;
        let payload = serialize_budget_checkpoint(checkpoint)?
            .len()
            .saturating_add(resource.len())
            .saturating_add(call_id.len());
        self.managed_dependency_write(
            DependencyMutation::Begin {
                owner: owner.clone(),
                call_id: call_id.to_string(),
                resource: resource.to_string(),
                checkpoint: checkpoint.clone(),
                payload,
            },
            work,
        )
        .await
    }

    /// Preserve an unconfirmed dependency call as uncertain.
    pub async fn mark_dependency_uncertain(
        &self,
        owner: &GraphOwner,
        call_id: &str,
    ) -> Result<(), ClawError> {
        self.set_dependency_status(owner, call_id, "uncertain")
            .await
    }

    /// Mark work complete only after the caller has proof that it ended.
    pub async fn complete_dependency_work(
        &self,
        owner: &GraphOwner,
        call_id: &str,
    ) -> Result<(), ClawError> {
        self.set_dependency_status(owner, call_id, "completed")
            .await
    }

    async fn set_dependency_status(
        &self,
        owner: &GraphOwner,
        call_id: &str,
        status: &str,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(unavailable());
        }
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            call_id.len(),
            true,
            true,
            async {
                let _gate = self.runtime_write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                write_status(&mut connection, owner, call_id, status, false)
                    .await
                    .map_err(MemoryWriteFailure::into_error)
            },
        )
        .await
    }

    pub(crate) async fn mark_dependency_uncertain_for_owner(
        &self,
        owner: &GraphOwner,
        call_id: &str,
        work: WorkReservation,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_none() {
            let _work = work;
            return self.mark_dependency_uncertain(owner, call_id).await;
        }
        validate_identity(owner, &[call_id])?;
        self.managed_dependency_write(
            DependencyMutation::Status {
                owner: owner.clone(),
                call_id: call_id.to_string(),
                status: "uncertain",
            },
            work,
        )
        .await
    }

    pub(crate) async fn complete_dependency_work_for_owner(
        &self,
        owner: &GraphOwner,
        call_id: &str,
        work: WorkReservation,
    ) -> Result<(), ClawError> {
        if self.wal_vfs.get().is_none() {
            let _work = work;
            return self.complete_dependency_work(owner, call_id).await;
        }
        validate_identity(owner, &[call_id])?;
        self.managed_dependency_write(
            DependencyMutation::Status {
                owner: owner.clone(),
                call_id: call_id.to_string(),
                status: "completed",
            },
            work,
        )
        .await
    }
}
