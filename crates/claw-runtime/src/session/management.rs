use super::{
    AgentToolProfile, ClawError, MemoryWriteFailure, Message, PersistedAgent, Session,
    SessionManager, get_agent_from_connection, get_session_from_connection, memory_storage_demands,
    with_memory_reservation,
};
use claw_api::storage_budget::WalDatabase;
use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};
use sqlx::{Connection, SqliteConnection};
use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;
use std::sync::Arc;

pub(super) type ManagementFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<ManagementSuccess<T>, MemoryWriteFailure>> + Send + 'a>>;

pub(super) enum ManagementSuccess<T> {
    Unwritten(Result<T, ClawError>),
    Committed(Result<T, ClawError>),
}

impl<T> ManagementSuccess<T> {
    fn into_result(self) -> Result<T, ClawError> {
        match self {
            Self::Unwritten(result) | Self::Committed(result) => result,
        }
    }
}

// Each management write was one autocommit statement. In managed mode the
// explicit transaction lets us prove rollback after a statement error; reads
// before or after the statement remain outside that transaction.
macro_rules! management_statement {
    ($connection:ident, $managed:ident, $query:expr, $map_error:expr) => {{
        let query = $query;
        if $managed {
            let mut transaction = $connection.begin().await.map_err(|error| {
                MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
            })?;
            match query.execute(&mut *transaction).await {
                Ok(result) => {
                    transaction.commit().await.map_err(|error| {
                        MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
                    })?;
                    result
                }
                Err(error) => {
                    let error: ClawError = ($map_error)(error);
                    return Err(match transaction.rollback().await {
                        Ok(()) => MemoryWriteFailure::NotCommitted(error),
                        Err(rollback) => MemoryWriteFailure::Unknown(ClawError::Database(format!(
                            "{error}; rollback failed: {rollback}"
                        ))),
                    });
                }
            }
        } else {
            query
                .execute(&mut *$connection)
                .await
                .map_err(|error| MemoryWriteFailure::NotCommitted(($map_error)(error)))?
        }
    }};
}
pub(super) use management_statement;

fn database_error(error: sqlx::Error) -> ClawError {
    ClawError::Database(error.to_string())
}

fn committed_read_error(error: ClawError) -> ClawError {
    ClawError::Execution(format!(
        "management write committed, but reading its result failed: {error}"
    ))
}

struct CountBytes(usize);

impl Write for CountBytes {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(data.len());
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SessionManager {
    pub(super) fn validate_management_input(&self, lengths: &[usize]) -> Result<usize, ClawError> {
        let total = lengths.iter().copied().fold(0_usize, usize::saturating_add);
        if self.wal_vfs.get().is_some() {
            self.storage.get().ok_or_else(|| {
                ClawError::Execution("managed session storage limits are unavailable".to_string())
            })?;
            // These are the hard ceilings enforced by ResourceLimits::validate.
            if lengths.iter().any(|length| *length > 256 * 1024) || total > 2 * 1024 * 1024 {
                return Err(ClawError::ResourceLimit(
                    "session management input exceeds the runtime hard limit".to_string(),
                ));
            }
        }
        Ok(total)
    }

    pub(super) async fn management_write<I, T, F>(
        &self,
        payload: usize,
        database_growth: bool,
        legacy_recovery: bool,
        input: I,
        operation: F,
    ) -> Result<T, ClawError>
    where
        I: Send + 'static,
        T: Send + 'static,
        F: for<'a> FnOnce(&'a mut SqliteConnection, I, bool) -> ManagementFuture<'a, T>
            + Send
            + 'static,
    {
        let Some(vfs) = self.wal_vfs.get().cloned() else {
            return with_memory_reservation(
                self.storage_limiter.get().map(AsRef::as_ref),
                payload,
                legacy_recovery,
                database_growth,
                async move {
                    let _write_gate = self.runtime_write_gate.lock().await;
                    let mut connection = self.pool.acquire().await.map_err(database_error)?;
                    operation(&mut connection, input, false)
                        .await
                        .map_err(MemoryWriteFailure::into_error)?
                        .into_result()
                },
            )
            .await;
        };
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ClawError::Execution("managed session accounting is unavailable".to_string())
        })?;
        let pool = self.pool.clone();
        let gate = Arc::clone(&self.runtime_write_gate);
        tokio::spawn(async move {
            let _write_gate = gate.lock_owned().await;
            let demands = memory_storage_demands(payload, false, database_growth);
            let guard = limiter.reserve(&demands).await?;
            let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None).await?;
            let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
            let outcome = match connection.parts() {
                Ok((connection, _)) => operation(connection, input, true).await,
                Err(error) => Err(MemoryWriteFailure::Unknown(error)),
            };
            match outcome {
                Ok(ManagementSuccess::Unwritten(result)) => {
                    connection.finish(ManagedWalOutcome::RolledBack).await?;
                    result
                }
                Ok(ManagementSuccess::Committed(result)) => {
                    connection.finish(ManagedWalOutcome::Committed).await?;
                    result
                }
                Err(MemoryWriteFailure::NotCommitted(error)) => {
                    connection.finish(ManagedWalOutcome::RolledBack).await?;
                    Err(error)
                }
                Err(MemoryWriteFailure::Unknown(error)) => Err(connection.discard(error).await),
            }
        })
        .await
        .map_err(|error| {
            ClawError::Execution(format!("session management worker failed: {error}"))
        })?
    }
}

impl SessionManager {
    /// Create a new session with the given name
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the database insert fails.
    pub async fn create(&self, name: &str) -> Result<Session, ClawError> {
        let payload = self.validate_management_input(&[name.len()])?;
        self.management_write(payload, true, false, name.to_string(), |connection, name, managed| {
            Box::pin(async move {
                let id = uuid::Uuid::new_v4().to_string();
                let now = chrono::Utc::now().to_rfc3339();
                let messages_json = serde_json::to_string(&Vec::<Message>::new())
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                management_statement!(connection, managed, sqlx::query("INSERT INTO sessions (id, name, created_at, updated_at, messages, pinned, tags, archived, agent_id, history_version) VALUES (?, ?, ?, ?, ?, 0, '[]', 0, NULL, randomblob(16))")
                    .bind(&id).bind(&name).bind(&now).bind(&now).bind(&messages_json), database_error);
                Ok(ManagementSuccess::Committed(Ok(Session {
                    id, name, created_at: now.clone(), updated_at: now,
                    messages: Vec::new(), pinned: false, tags: Vec::new(),
                    archived: false, agent_id: None,
                })))
            })
        }).await
    }

    /// Ensure a stable host-owned thread exists without replacing any durable
    /// messages. CLI/TUI use this for their long-lived session identity.
    pub async fn ensure_session(&self, id: &str, name: &str) -> Result<Session, ClawError> {
        let payload = self.validate_management_input(&[id.len(), name.len()])?;
        if let Some(existing) = self.get(id).await? {
            return Ok(existing);
        }
        self.management_write(payload, true, false, (id.to_string(), name.to_string()), |connection, (id, name), managed| {
            Box::pin(async move {
                if let Some(existing) = get_session_from_connection(connection, &id).await? {
                    return Ok(ManagementSuccess::Unwritten(Ok(existing)));
                }
                let now = chrono::Utc::now().to_rfc3339();
                management_statement!(connection, managed, sqlx::query("INSERT OR IGNORE INTO sessions (id, name, created_at, updated_at, messages, pinned, tags, archived, agent_id, history_version) VALUES (?, ?, ?, ?, '[]', 0, '[]', 0, NULL, randomblob(16))")
                    .bind(&id).bind(&name).bind(&now).bind(&now), database_error);
                let value = get_session_from_connection(connection, &id).await
                    .and_then(|value| value.ok_or_else(|| ClawError::NotFound(id)));
                let value = if managed { value.map_err(committed_read_error) } else { value };
                Ok(ManagementSuccess::Committed(value))
            })
        }).await
    }

    pub async fn ensure_agent(
        &self,
        id: &str,
        name: &str,
        model: &str,
    ) -> Result<PersistedAgent, ClawError> {
        let payload = self.validate_management_input(&[id.len(), name.len(), model.len()])?;
        if let Some(existing) = self.get_agent(id).await? {
            return Ok(existing);
        }
        self.management_write(payload, true, false, (id.to_string(), name.to_string(), model.to_string()), |connection, (id, name, model), managed| {
            Box::pin(async move {
                if let Some(existing) = get_agent_from_connection(connection, &id).await? {
                    return Ok(ManagementSuccess::Unwritten(Ok(existing)));
                }
                let now = chrono::Utc::now().to_rfc3339();
                let profile = serde_json::to_string(&AgentToolProfile::all())
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                management_statement!(connection, managed, sqlx::query("INSERT OR IGNORE INTO agents (id, name, status, model, archived, created_at, updated_at, tool_profile) VALUES (?, ?, 'running', ?, 0, ?, ?, ?)")
                    .bind(&id).bind(&name).bind(&model).bind(&now).bind(&now).bind(profile), database_error);
                let value = get_agent_from_connection(connection, &id).await
                    .and_then(|value| value.ok_or_else(|| ClawError::NotFound(id)));
                let value = if managed { value.map_err(committed_read_error) } else { value };
                Ok(ManagementSuccess::Committed(value))
            })
        }).await
    }

    pub async fn create_agent(
        &self,
        id: &str,
        name: &str,
        model: &str,
    ) -> Result<PersistedAgent, ClawError> {
        let payload = self.validate_management_input(&[id.len(), name.len(), model.len()])?;
        self.management_write(payload, true, false, (id.to_string(), name.to_string(), model.to_string()), |connection, (id, name, model), managed| {
            Box::pin(async move {
                let now = chrono::Utc::now().to_rfc3339();
                let profile = serde_json::to_string(&AgentToolProfile::all())
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                management_statement!(connection, managed, sqlx::query("INSERT INTO agents (id, name, status, model, archived, created_at, updated_at, tool_profile) VALUES (?, ?, 'running', ?, 0, ?, ?, ?)")
                    .bind(&id).bind(&name).bind(&model).bind(&now).bind(&now).bind(profile), |error: sqlx::Error| {
                        if error.to_string().contains("UNIQUE") {
                            ClawError::Config(format!("agent '{id}' already exists"))
                        } else { database_error(error) }
                    });
                let value = get_agent_from_connection(connection, &id).await
                    .and_then(|value| value.ok_or_else(|| ClawError::NotFound(id)));
                let value = if managed { value.map_err(committed_read_error) } else { value };
                Ok(ManagementSuccess::Committed(value))
            })
        }).await
    }

    pub async fn update_agent_tool_profile(
        &self,
        id: &str,
        profile: &AgentToolProfile,
    ) -> Result<(), ClawError> {
        self.validate_management_input(&[id.len()])?;
        let mut counter = CountBytes(0);
        serde_json::to_writer(&mut counter, profile)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let payload = self.validate_management_input(&[id.len(), counter.0])?;
        let serialized = serde_json::to_string(profile)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        self.management_write(payload, true, false, (id.to_string(), serialized), |connection, (id, serialized), managed| {
            Box::pin(async move {
                let result = management_statement!(connection, managed, sqlx::query("UPDATE agents SET tool_profile = ?, updated_at = ? WHERE id = ? AND archived = 0")
                    .bind(serialized).bind(chrono::Utc::now().to_rfc3339()).bind(&id), database_error);
                let result = if result.rows_affected() == 0 { Err(ClawError::NotFound(id)) } else { Ok(()) };
                Ok(ManagementSuccess::Committed(result))
            })
        }).await
    }

    pub async fn update_agent_status(
        &self,
        id: &str,
        status: &str,
        archived: bool,
    ) -> Result<(), ClawError> {
        let payload = self.validate_management_input(&[id.len(), status.len()])?;
        self.management_write(payload, true, false, (id.to_string(), status.to_string(), archived), |connection, (id, status, archived), managed| {
            Box::pin(async move {
                let result = management_statement!(connection, managed, sqlx::query("UPDATE agents SET status = ?, archived = ?, updated_at = ? WHERE id = ?")
                    .bind(status).bind(if archived { 1 } else { 0 }).bind(chrono::Utc::now().to_rfc3339()).bind(&id), database_error);
                let result = if result.rows_affected() == 0 { Err(ClawError::NotFound(id)) } else { Ok(()) };
                Ok(ManagementSuccess::Committed(result))
            })
        }).await
    }

    /// Update a session's name
    ///
    /// # Errors
    ///
    /// Returns `ClawError::NotFound` if the session does not exist,
    /// or `ClawError::Database` if the update fails.
    pub async fn update_name(&self, id: &str, name: &str) -> Result<(), ClawError> {
        let payload = self.validate_management_input(&[id.len(), name.len()])?;
        self.management_write(
            payload,
            true,
            false,
            (id.to_string(), name.to_string()),
            |connection, (id, name), managed| {
                Box::pin(async move {
                    let result = management_statement!(
                        connection,
                        managed,
                        sqlx::query("UPDATE sessions SET name = ?, updated_at = ? WHERE id = ?")
                            .bind(name)
                            .bind(chrono::Utc::now().to_rfc3339())
                            .bind(&id),
                        database_error
                    );
                    let result = if result.rows_affected() == 0 {
                        Err(ClawError::NotFound(id))
                    } else {
                        Ok(())
                    };
                    Ok(ManagementSuccess::Committed(result))
                })
            },
        )
        .await
    }

    /// Persist the default Agent selected for a thread. A null value keeps the
    /// legacy/default routing behaviour without inventing a presentation fact.
    pub async fn set_agent_id(&self, id: &str, agent_id: Option<&str>) -> Result<(), ClawError> {
        let payload = self.validate_management_input(&[id.len(), agent_id.map_or(0, str::len)])?;
        self.management_write(
            payload,
            true,
            false,
            (id.to_string(), agent_id.map(str::to_owned)),
            |connection, (id, agent_id), managed| {
                Box::pin(async move {
                    let result = management_statement!(
                        connection,
                        managed,
                        sqlx::query(
                            "UPDATE sessions SET agent_id = ?, updated_at = ? WHERE id = ?"
                        )
                        .bind(agent_id)
                        .bind(chrono::Utc::now().to_rfc3339())
                        .bind(&id),
                        database_error
                    );
                    let result = if result.rows_affected() == 0 {
                        Err(ClawError::NotFound(id))
                    } else {
                        Ok(())
                    };
                    Ok(ManagementSuccess::Committed(result))
                })
            },
        )
        .await
    }

    /// Toggle the durable pinned flag for a session.
    pub async fn toggle_pin(&self, id: &str) -> Result<bool, ClawError> {
        let payload = self.validate_management_input(&[id.len()])?;
        self.management_write(payload, true, false, id.to_string(), |connection, id, managed| {
            Box::pin(async move {
                let result = management_statement!(connection, managed, sqlx::query("UPDATE sessions SET pinned = CASE pinned WHEN 0 THEN 1 ELSE 0 END, updated_at = ? WHERE id = ? AND archived = 0")
                    .bind(chrono::Utc::now().to_rfc3339()).bind(&id), database_error);
                if result.rows_affected() == 0 {
                    return Ok(ManagementSuccess::Committed(Err(ClawError::NotFound(id))));
                }
                let value: Result<(i32,), ClawError> = sqlx::query_as("SELECT pinned FROM sessions WHERE id = ?")
                    .bind(&id).fetch_one(&mut *connection).await.map_err(database_error);
                let value = value.map(|(pinned,)| pinned != 0);
                let value = if managed { value.map_err(committed_read_error) } else { value };
                Ok(ManagementSuccess::Committed(value))
            })
        }).await
    }

    /// Add a normalized tag to a durable session.
    pub async fn add_tag(&self, id: &str, tag: &str) -> Result<Vec<String>, ClawError> {
        let payload = self.validate_management_input(&[id.len(), tag.len()])?;
        self.management_write(payload, true, false, (id.to_string(), tag.to_string()), |connection, (id, tag), managed| {
            Box::pin(async move {
                let tag = tag.trim();
                if tag.is_empty() || tag.len() > 64 {
                    return Err(ClawError::Config("session tag must contain 1-64 bytes".to_string()).into());
                }
                let session = get_session_from_connection(connection, &id).await?
                    .ok_or_else(|| ClawError::NotFound(id.clone()))?;
                let mut tags = session.tags;
                if !tags.iter().any(|existing| existing == tag) {
                    tags.push(tag.to_string());
                }
                let tags_json = serde_json::to_string(&tags)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                management_statement!(connection, managed, sqlx::query("UPDATE sessions SET tags = ?, updated_at = ? WHERE id = ? AND archived = 0")
                    .bind(tags_json).bind(chrono::Utc::now().to_rfc3339()).bind(&id), database_error);
                Ok(ManagementSuccess::Committed(Ok(tags)))
            })
        }).await
    }

    /// Archive a session without destroying its durable conversation history.
    pub async fn archive(&self, id: &str) -> Result<(), ClawError> {
        let payload = self.validate_management_input(&[id.len()])?;
        self.management_write(
            payload,
            true,
            false,
            id.to_string(),
            |connection, id, managed| {
                Box::pin(async move {
                    let result = management_statement!(
                        connection,
                        managed,
                        sqlx::query(
                            "UPDATE sessions SET archived = 1, updated_at = ? WHERE id = ?"
                        )
                        .bind(chrono::Utc::now().to_rfc3339())
                        .bind(&id),
                        database_error
                    );
                    let result = if result.rows_affected() == 0 {
                        Err(ClawError::NotFound(id))
                    } else {
                        Ok(())
                    };
                    Ok(ManagementSuccess::Committed(result))
                })
            },
        )
        .await
    }

    /// Delete a session by ID
    ///
    /// # Errors
    ///
    /// Returns `ClawError::NotFound` if the session does not exist,
    /// or `ClawError::Database` if the delete fails.
    pub async fn delete(&self, id: &str) -> Result<(), ClawError> {
        let payload = self.validate_management_input(&[id.len()])?;
        self.management_write(
            payload,
            false,
            false,
            id.to_string(),
            |connection, id, managed| {
                Box::pin(async move {
                    let result = management_statement!(
                        connection,
                        managed,
                        sqlx::query("DELETE FROM sessions WHERE id = ?").bind(&id),
                        database_error
                    );
                    let result = if result.rows_affected() == 0 {
                        Err(ClawError::NotFound(id))
                    } else {
                        Ok(())
                    };
                    Ok(ManagementSuccess::Committed(result))
                })
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::super::SessionManager;
    use crate::AgentToolProfile;
    use claw_api::ClawError;
    use claw_api::budget::StorageLimits;
    use claw_api::storage_budget::{
        StorageDemand, StorageLimiter, StorageReservation, WalDatabase,
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    struct BlockingLimiter {
        inner: Arc<crate::storage_budget::StorageBudget>,
        block_reservation: AtomicBool,
        reserved: Notify,
        release_reservation: Notify,
        block_receipt: AtomicBool,
        receipt_entered: Arc<Notify>,
        release_receipt: Arc<Notify>,
    }

    struct BlockingReceipt {
        inner: Box<dyn StorageReservation>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl StorageReservation for BlockingReceipt {
        async fn commit(&mut self) -> Result<(), ClawError> {
            self.inner.commit().await
        }

        async fn release(&mut self) -> Result<(), ClawError> {
            self.inner.release().await
        }

        async fn wal_allocation(
            &mut self,
        ) -> Result<claw_api::storage_budget::WalAllocation, ClawError> {
            self.inner.wal_allocation().await
        }

        async fn commit_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.entered.notify_one();
            self.release.notified().await;
            self.inner.commit_with_wal_receipt(receipt).await
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.inner.release_with_wal_receipt(receipt).await
        }
    }

    #[async_trait::async_trait]
    impl StorageLimiter for BlockingLimiter {
        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> Result<Box<dyn StorageReservation>, ClawError> {
            let guard = self.inner.reserve(demands).await?;
            if self.block_reservation.swap(false, Ordering::AcqRel) {
                self.reserved.notify_one();
                self.release_reservation.notified().await;
            }
            if self.block_receipt.swap(false, Ordering::AcqRel) {
                Ok(Box::new(BlockingReceipt {
                    inner: guard,
                    entered: Arc::clone(&self.receipt_entered),
                    release: Arc::clone(&self.release_receipt),
                }))
            } else {
                Ok(guard)
            }
        }
    }

    async fn fixture_with_binding(
        bind_limits: bool,
    ) -> (
        tempfile::TempDir,
        Arc<SessionManager>,
        Arc<BlockingLimiter>,
        std::path::PathBuf,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory = root.join("memory.sqlite3");
        let graph = root.join("graph.sqlite3");
        std::fs::File::create(&graph).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let legacy = SessionManager::open(&memory).await.unwrap();
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&legacy.pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_test_rename AFTER UPDATE OF name ON sessions \
             WHEN NEW.name = 'rollback-test' BEGIN SELECT RAISE(ABORT, 'test rollback'); END",
        )
        .execute(&legacy.pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER remove_after_test_pin AFTER UPDATE OF pinned ON sessions \
             WHEN NEW.name = 'force-readback-failure' BEGIN \
             UPDATE sessions SET name = name || 'x' WHERE id = 'pin-marker'; \
             DELETE FROM sessions WHERE id = NEW.id; END",
        )
        .execute(&legacy.pool)
        .await
        .unwrap();
        legacy.close().await;
        let limits = StorageLimits::default();
        let ledger = crate::storage_budget::StorageBudget::new(
            root,
            &memory,
            &graph,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let limiter = Arc::new(BlockingLimiter {
            inner: ledger,
            block_reservation: AtomicBool::new(false),
            reserved: Notify::new(),
            release_reservation: Notify::new(),
            block_receipt: AtomicBool::new(false),
            receipt_entered: Arc::new(Notify::new()),
            release_receipt: Arc::new(Notify::new()),
        });
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&memory)))
            .await
            .unwrap();
        let binding: Arc<dyn StorageLimiter> = limiter.clone();
        let manager = Arc::new(
            SessionManager::from_shared_pool(pool, &limits, binding, Some(vfs))
                .await
                .unwrap(),
        );
        if bind_limits {
            manager.bind_storage_limits(limits, 30).await.unwrap();
        }
        (directory, manager, limiter, memory)
    }

    async fn fixture() -> (
        tempfile::TempDir,
        Arc<SessionManager>,
        Arc<BlockingLimiter>,
        std::path::PathBuf,
    ) {
        fixture_with_binding(true).await
    }

    fn reservation_count(root: &std::path::Path) -> usize {
        let ledger: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join(".claw-storage-ledger.json")).unwrap())
                .unwrap();
        ledger["reservations"].as_object().unwrap().len()
    }

    #[tokio::test]
    async fn managed_management_writes_use_real_vfs_and_keep_existing_values_on_reentry() {
        let (directory, manager, _limiter, _memory) = fixture().await;
        let created = manager.create("new session").await.unwrap();
        assert_eq!(
            manager.get(&created.id).await.unwrap().unwrap().name,
            "new session"
        );
        let session = manager.ensure_session("stable", "first").await.unwrap();
        assert_eq!(
            manager
                .ensure_session("stable", "ignored")
                .await
                .unwrap()
                .name,
            "first"
        );
        let agent = manager
            .ensure_agent("agent", "first agent", "model")
            .await
            .unwrap();
        assert_eq!(
            manager
                .ensure_agent("agent", "ignored", "other")
                .await
                .unwrap()
                .name,
            agent.name
        );
        manager
            .create_agent("another", "other agent", "model")
            .await
            .unwrap();
        let mut profile = AgentToolProfile::all();
        profile.disabled_tools.insert("shell".to_string());
        manager
            .update_agent_tool_profile("agent", &profile)
            .await
            .unwrap();
        manager
            .update_agent_status("agent", "idle", false)
            .await
            .unwrap();
        let stored = manager.get_agent("agent").await.unwrap().unwrap();
        assert_eq!(stored.tool_profile, profile);
        assert_eq!(stored.status, "idle");
        manager.update_name(&session.id, "renamed").await.unwrap();
        manager
            .set_agent_id(&session.id, Some("agent"))
            .await
            .unwrap();
        assert!(manager.toggle_pin(&session.id).await.unwrap());
        assert_eq!(
            manager.add_tag(&session.id, "  hello  ").await.unwrap(),
            ["hello"]
        );
        assert!(manager.add_tag(&session.id, "   ").await.is_err());
        manager.archive(&session.id).await.unwrap();
        assert!(matches!(
            manager.toggle_pin(&session.id).await,
            Err(ClawError::NotFound(_))
        ));
        manager.add_tag(&session.id, "not-saved").await.unwrap();
        let archived = manager.get(&session.id).await.unwrap().unwrap();
        assert_eq!(archived.name, "renamed");
        assert_eq!(archived.agent_id.as_deref(), Some("agent"));
        assert_eq!(archived.tags, ["hello"]);
        assert!(archived.archived && archived.pinned);
        manager.delete(&session.id).await.unwrap();
        assert!(manager.get(&session.id).await.unwrap().is_none());
        assert_eq!(reservation_count(directory.path()), 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_management_sql_error_rolls_back_and_settles_receipt() {
        let (directory, manager, _limiter, _memory) = fixture().await;
        manager.ensure_session("stable", "original").await.unwrap();
        assert!(
            manager
                .update_name("stable", "rollback-test")
                .await
                .is_err()
        );
        assert_eq!(
            manager.get("stable").await.unwrap().unwrap().name,
            "original"
        );
        assert_eq!(reservation_count(directory.path()), 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_management_requires_bound_limits_and_rejects_oversized_input() {
        let (directory, manager, _limiter, _memory) = fixture_with_binding(false).await;
        assert!(
            matches!(manager.create("unavailable").await, Err(ClawError::Execution(message)) if message.contains("unavailable"))
        );
        assert_eq!(reservation_count(directory.path()), 0);
        manager
            .bind_storage_limits(StorageLimits::default(), 30)
            .await
            .unwrap();
        let oversized = "x".repeat(256 * 1024 + 1);
        assert!(matches!(
            manager.create(&oversized).await,
            Err(ClawError::ResourceLimit(_))
        ));
        let mut profile = AgentToolProfile::all();
        profile.id = oversized;
        assert!(matches!(
            manager.update_agent_tool_profile("agent", &profile).await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(reservation_count(directory.path()), 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_toggle_read_error_does_not_retry_or_release_as_rollback() {
        let (directory, manager, _limiter, _memory) = fixture().await;
        manager.ensure_session("pin-marker", "mark").await.unwrap();
        manager
            .ensure_session("stable", "force-readback-failure")
            .await
            .unwrap();
        let error = manager.toggle_pin("stable").await.unwrap_err();
        assert!(matches!(error, ClawError::Execution(message) if message.contains("committed")));
        assert!(manager.get("stable").await.unwrap().is_none());
        assert_eq!(
            manager.get("pin-marker").await.unwrap().unwrap().name,
            "markx"
        );
        assert_eq!(reservation_count(directory.path()), 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_management_cancelled_wait_keeps_gate_until_real_work_and_receipt_finish() {
        let (directory, manager, limiter, memory) = fixture().await;
        manager.ensure_session("stable", "initial").await.unwrap();
        limiter.block_reservation.store(true, Ordering::Release);
        let waiting = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.update_name("stable", "cancelled").await })
        };
        tokio::time::timeout(Duration::from_secs(5), limiter.reserved.notified())
            .await
            .unwrap();
        waiting.abort();
        assert!(manager.runtime_write_gate.try_lock().is_err());
        limiter.release_reservation.notify_one();
        let gate = tokio::time::timeout(Duration::from_secs(5), manager.runtime_write_gate.lock())
            .await
            .unwrap();
        drop(gate);
        assert_eq!(
            manager.get("stable").await.unwrap().unwrap().name,
            "cancelled"
        );
        assert_eq!(reservation_count(directory.path()), 0);

        limiter.block_receipt.store(true, Ordering::Release);
        let waiting = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.toggle_pin("stable").await })
        };
        tokio::time::timeout(Duration::from_secs(5), limiter.receipt_entered.notified())
            .await
            .unwrap();
        waiting.abort();
        assert!(manager.runtime_write_gate.try_lock().is_err());
        let observer = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(memory).read_only(true))
            .await
            .unwrap();
        let pinned: i64 = sqlx::query_scalar("SELECT pinned FROM sessions WHERE id = 'stable'")
            .fetch_one(&observer)
            .await
            .unwrap();
        assert_eq!(pinned, 1);
        assert_eq!(reservation_count(directory.path()), 1);
        limiter.release_receipt.notify_one();
        let gate = tokio::time::timeout(Duration::from_secs(5), manager.runtime_write_gate.lock())
            .await
            .unwrap();
        drop(gate);
        assert_eq!(reservation_count(directory.path()), 0);
        observer.close().await;
        manager.close().await;
    }
}
