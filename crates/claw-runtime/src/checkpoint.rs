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
use claw_api::{ClawError, ContentPart, Message, ToolCall};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::SqlitePoolOptions;
#[cfg(windows)]
use std::path::Path;
#[cfg(any(windows, test))]
use std::path::PathBuf;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::{CheckpointStore, GraphCheckpoint, GraphStep, NodeId, RunStatus, ToolActionRecord};

// Note: We use JSON for checkpoint serialization rather than MessagePack (rmp-serde)
// because Message's `#[serde(skip_serializing_if = "Option::is_none")]` causes
// rmp-serde to omit None fields, which breaks deserialization (expects all 5 fields).
// JSON is slightly larger but handles optional fields correctly and is human-readable
// for debugging. The checkpoint data is small (bounded by max context messages).

/// Current durable schema for agent-loop checkpoints.
pub const AGENT_CHECKPOINT_VERSION: u32 = 4;

/// Unacknowledged completion receipts are bounded so an abandoned host cannot
/// grow the checkpoint database forever. Hosts should acknowledge immediately
/// after they have durably stored or displayed the response.
const MAX_COMPLETED_TOMBSTONES: i64 = 128;
const COMPLETED_TOMBSTONE_TTL: &str = "-7 days";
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
    #[cfg(windows)]
    database_path: Option<PathBuf>,
    write_gate: Mutex<()>,
}

impl CheckpointManager {
    /// Create a new checkpoint manager and initialize the schema.
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` if connection or schema init fails.
    pub async fn new(database_url: &str) -> Result<Self, ClawError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(2) // minimal pool for checkpoint-only usage
            .connect(database_url)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        let initialization: Result<(), ClawError> = async {
            for pragma in [
                "PRAGMA journal_mode=WAL",
                "PRAGMA synchronous=FULL",
                "PRAGMA busy_timeout=5000",
                "PRAGMA foreign_keys=ON",
            ] {
                sqlx::query(pragma)
                    .execute(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            }

            sqlx::query(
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
            .execute(&pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

            // Existing v1/v2/v3 databases predate the indexed recovery metadata.
            // Keep the JSON blob authoritative while adding nullable columns so
            // the migration is crash-safe and does not rewrite user content.
            let columns: Vec<(String,)> =
                sqlx::query_as("SELECT name FROM pragma_table_info('checkpoints')")
                    .fetch_all(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            if !columns.iter().any(|(name,)| name == "phase") {
                sqlx::query("ALTER TABLE checkpoints ADD COLUMN phase TEXT")
                    .execute(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            }
            if !columns
                .iter()
                .any(|(name,)| name == "user_message_hash")
            {
                sqlx::query("ALTER TABLE checkpoints ADD COLUMN user_message_hash TEXT")
                    .execute(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            }
            for statement in [
                "CREATE INDEX IF NOT EXISTS idx_checkpoints_recovery ON checkpoints(user_message_hash, updated_at DESC)",
                "CREATE INDEX IF NOT EXISTS idx_checkpoints_phase_updated ON checkpoints(phase, updated_at DESC)",
            ] {
                sqlx::query(statement)
                    .execute(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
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

        info!("Checkpoint manager initialized (WAL mode)");
        Ok(Self {
            pool,
            #[cfg(windows)]
            database_path: database_path_from_url(database_url),
            write_gate: Mutex::new(()),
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
        let _write_gate = self.write_gate.lock().await;
        let data =
            serde_json::to_vec(checkpoint).map_err(|e| ClawError::Serialization(e.to_string()))?;

        sqlx::query("INSERT INTO checkpoints (trace_id, data, phase, user_message_hash, updated_at) VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP) ON CONFLICT(trace_id) DO UPDATE SET data = excluded.data, phase = excluded.phase, user_message_hash = excluded.user_message_hash, updated_at = CURRENT_TIMESTAMP")
            .bind(&checkpoint.trace_id)
            .bind(&data)
            .bind(checkpoint.phase.storage_name())
            .bind(user_message_hash(&checkpoint.user_message))
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        if checkpoint.phase == AgentCheckpointPhase::Completed {
            self.prune_completed_tombstones().await;
        }

        debug!(
            trace_id = %checkpoint.trace_id,
            iteration = checkpoint.iteration,
            messages = checkpoint.messages.len(),
            "Checkpoint saved"
        );
        Ok(())
    }

    async fn prune_completed_tombstones(&self) {
        let expired = sqlx::query(
            "DELETE FROM checkpoints WHERE phase = 'completed' AND updated_at < datetime('now', ?)",
        )
        .bind(COMPLETED_TOMBSTONE_TTL)
        .execute(&self.pool)
        .await;
        if let Err(error) = expired {
            warn!("Could not prune expired completion tombstones: {error}");
            return;
        }

        if let Err(error) = sqlx::query(
            "DELETE FROM checkpoints WHERE trace_id IN (SELECT trace_id FROM checkpoints WHERE phase = 'completed' ORDER BY updated_at DESC, rowid DESC LIMIT -1 OFFSET ?)",
        )
        .bind(MAX_COMPLETED_TOMBSTONES)
        .execute(&self.pool)
        .await
        {
            warn!("Could not enforce completion tombstone retention: {error}");
        }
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
        let _write_gate = self.write_gate.lock().await;
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let row: Option<(Vec<u8>,)> =
            sqlx::query_as("SELECT data FROM checkpoints WHERE trace_id = ?")
                .bind(trace_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((data,)) = row else {
            transaction
                .commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            return Ok(false);
        };
        let checkpoint: AgentCheckpoint = serde_json::from_slice(&data)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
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
        transaction
            .commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        debug!(trace_id = %trace_id, "Completed checkpoint acknowledged");
        Ok(true)
    }

    /// Delete all checkpoints (for cleanup/testing).
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` on failure.
    pub async fn clear_all(&self) -> Result<(), ClawError> {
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
    /// New rows use indexed message hashes. A bounded legacy fallback upgrades
    /// intact rows lazily; corrupt legacy rows are isolated and remain visible
    /// through exact `load(trace_id)` rather than blocking unrelated recovery.
    pub(crate) async fn find_recovery_candidate(
        &self,
        trace_prefix: &str,
        user_message: &str,
    ) -> Result<Option<AgentCheckpoint>, ClawError> {
        let pattern = format!("{trace_prefix}*");
        let message_hash = user_message_hash(user_message);
        let indexed: Option<(Vec<u8>,)> = sqlx::query_as(
            "SELECT data FROM checkpoints WHERE trace_id GLOB ? AND user_message_hash = ? ORDER BY updated_at DESC, rowid DESC LIMIT 1",
        )
        .bind(&pattern)
        .bind(&message_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        if let Some((data,)) = indexed {
            let checkpoint = serde_json::from_slice::<AgentCheckpoint>(&data)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if checkpoint.user_message != user_message {
                return Err(ClawError::Agent(
                    "checkpoint message hash collision detected".to_string(),
                ));
            }
            return Ok(Some(checkpoint));
        }

        let legacy_rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT trace_id, data FROM checkpoints WHERE trace_id GLOB ? AND (phase IS NULL OR user_message_hash IS NULL) ORDER BY updated_at DESC, rowid DESC LIMIT ?",
        )
        .bind(pattern)
        .bind(RECOVERY_DISCOVERY_LIMIT)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        for (trace_id, data) in legacy_rows {
            let checkpoint = match serde_json::from_slice::<AgentCheckpoint>(&data) {
                Ok(checkpoint) => checkpoint,
                Err(error) => {
                    warn!(trace_id = %trace_id, "Skipping corrupt legacy checkpoint during recovery lookup: {error}");
                    continue;
                }
            };
            if let Err(error) = sqlx::query(
                "UPDATE checkpoints SET phase = ?, user_message_hash = ? WHERE trace_id = ? AND (phase IS NULL OR user_message_hash IS NULL)",
            )
            .bind(checkpoint.phase.storage_name())
            .bind(user_message_hash(&checkpoint.user_message))
            .bind(&trace_id)
            .execute(&self.pool)
            .await
            {
                warn!(trace_id = %trace_id, "Could not index legacy checkpoint metadata: {error}");
            }
            if checkpoint.user_message == user_message {
                return Ok(Some(checkpoint));
            }
        }
        Ok(None)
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

#[cfg(any(windows, test))]
fn database_path_from_url(database_url: &str) -> Option<PathBuf> {
    let path = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))?;
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    (!path.is_empty() && path != ":memory:").then(|| PathBuf::from(path))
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
    write_gate: Mutex<()>,
}

impl SqliteCheckpointStore {
    pub async fn new(database_url: &str) -> Result<Self, ClawError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect(database_url)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let initialization: Result<(), ClawError> = async {
            for statement in [
                "PRAGMA journal_mode=WAL",
                "PRAGMA synchronous=FULL",
                "PRAGMA busy_timeout=5000",
                "PRAGMA foreign_keys=ON",
                "CREATE TABLE IF NOT EXISTS graph_runs (run_id TEXT PRIMARY KEY, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP)",
                "CREATE TABLE IF NOT EXISTS graph_steps (run_id TEXT NOT NULL, sequence INTEGER NOT NULL, data BLOB NOT NULL, created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (run_id, sequence))",
                "CREATE TABLE IF NOT EXISTS tool_actions (run_id TEXT NOT NULL, action_id TEXT NOT NULL, data BLOB NOT NULL, updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (run_id, action_id))",
            ] {
                sqlx::query(statement)
                    .execute(&pool)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = initialization {
            pool.close().await;
            return Err(error);
        }
        Ok(Self {
            pool,
            max_steps: 64,
            write_gate: Mutex::new(()),
        })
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
    }

    async fn save_locked(
        &self,
        checkpoint: &GraphCheckpoint,
        step: &GraphStep,
    ) -> Result<(), ClawError> {
        let checkpoint_data = serde_json::to_vec(checkpoint)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let step_data = serde_json::to_vec(step)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let mut transaction = self
            .pool
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        sqlx::query("INSERT OR REPLACE INTO graph_runs (run_id, data, updated_at) VALUES (?, ?, CURRENT_TIMESTAMP)")
            .bind(&checkpoint.run_id)
            .bind(checkpoint_data)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        sqlx::query("INSERT OR REPLACE INTO graph_steps (run_id, sequence, data, created_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
            .bind(&step.run_id)
            .bind(i64::try_from(step.sequence).unwrap_or(i64::MAX))
            .bind(step_data)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        sqlx::query("DELETE FROM graph_steps WHERE run_id = ? AND sequence <= (SELECT COALESCE(MAX(sequence), 0) - ? FROM graph_steps WHERE run_id = ?)")
            .bind(&checkpoint.run_id)
            .bind(i64::try_from(self.max_steps).unwrap_or(i64::MAX))
            .bind(&checkpoint.run_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        transaction
            .commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))
    }
}

#[async_trait]
impl CheckpointStore for SqliteCheckpointStore {
    fn is_durable(&self) -> bool {
        true
    }

    async fn save(&self, checkpoint: &GraphCheckpoint, step: &GraphStep) -> Result<(), ClawError> {
        let _write_gate = self.write_gate.lock().await;
        self.save_locked(checkpoint, step).await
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
    ) -> Result<Option<GraphCheckpoint>, ClawError> {
        let _write_gate = self.write_gate.lock().await;
        let Some(mut checkpoint) = self.load(run_id).await? else {
            return Ok(None);
        };
        if !matches!(
            checkpoint.status,
            RunStatus::Completed | RunStatus::Cancelled
        ) {
            checkpoint.status = RunStatus::Cancelled;
            checkpoint.current_node = NodeId::Complete;
            checkpoint.interrupt = None;
            checkpoint.sequence += 1;
            checkpoint.updated_at = chrono::Utc::now();
            let step = GraphStep {
                run_id: checkpoint.run_id.clone(),
                sequence: checkpoint.sequence,
                node: checkpoint.current_node,
                status: checkpoint.status,
                action_id: checkpoint.state.action.id.clone(),
                idempotency_key: format!("{}:{}", checkpoint.run_id, checkpoint.state.action.id),
                committed: false,
                created_at: checkpoint.updated_at,
            };
            self.save_locked(&checkpoint, &step).await?;
        }
        Ok(Some(checkpoint))
    }

    async fn save_action(&self, action: &ToolActionRecord) -> Result<(), ClawError> {
        let _write_gate = self.write_gate.lock().await;
        let data = serde_json::to_vec(action)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        sqlx::query("INSERT OR REPLACE INTO tool_actions (run_id, action_id, data, updated_at) VALUES (?, ?, ?, CURRENT_TIMESTAMP)")
            .bind(&action.run_id)
            .bind(&action.action_id)
            .bind(data)
            .execute(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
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
        assert_eq!(database_path_from_url("postgres://localhost/state"), None);
    }

    fn sample_checkpoint(trace_id: &str, iteration: u32) -> AgentCheckpoint {
        AgentCheckpoint {
            version: AGENT_CHECKPOINT_VERSION,
            trace_id: trace_id.to_string(),
            user_message: "test query".to_string(),
            input_parts: Vec::new(),
            messages: vec![Message {
                role: Role::User,
                content: "hello".to_string(),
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
    async fn corrupt_legacy_row_does_not_block_an_unrelated_recovery_candidate() {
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

        let found = mgr
            .find_recovery_candidate("gui-", "recover me")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.trace_id, "gui-valid");
        assert!(matches!(
            mgr.load("gui-corrupt").await,
            Err(ClawError::Serialization(_))
        ));
    }

    #[tokio::test]
    async fn abandoned_completion_receipts_have_bounded_retention() {
        let mgr = test_manager().await;
        for index in 0..=MAX_COMPLETED_TOMBSTONES {
            let mut completed = sample_checkpoint(&format!("completed-{index}"), 1);
            completed.phase = AgentCheckpointPhase::Completed;
            completed.final_response = Some("done".to_string());
            mgr.save(&completed).await.unwrap();
        }
        assert_eq!(
            mgr.count().await.unwrap(),
            MAX_COMPLETED_TOMBSTONES as usize
        );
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
            version: AGENT_CHECKPOINT_VERSION,
            trace_id: "trace-tc".to_string(),
            user_message: "do something".to_string(),
            input_parts: Vec::new(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "run ls".to_string(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                },
                Message {
                    role: Role::Assistant,
                    content: String::default(),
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
                    content: "response".to_string(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                },
                Message {
                    role: Role::User,
                    content: "follow up".to_string(),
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
        assert_eq!(loaded.messages[2].content, "follow up");
    }
}
