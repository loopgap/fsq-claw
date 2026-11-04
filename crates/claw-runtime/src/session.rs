//! Session management - create, switch, save, and restore conversation sessions

use crate::AgentToolProfile;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::sync::{Arc, Mutex as StdMutex};

use claw_api::{
    ActionSummary, ClawError, ContentPart, EccCorrection, EccCycleProjection, EccReviewDecision,
    EccReviewStatus, EccSignal, EccStage, GovernanceDecision, GovernanceDomain, GovernanceProposal,
    GovernanceStatus, Message, RunLifecycleState, RuntimeEvent, RuntimeEventKind, ecc_verdict,
    ecc_verdict_source,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    Connection, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use tokio::sync::Mutex;
#[cfg(test)]
use tokio::sync::Notify;

type SessionSummaryRow = (
    String,
    String,
    String,
    String,
    i32,
    i32,
    String,
    Option<String>,
);

/// Compact marker stored in an acknowledged request tombstone.  Keeping only
/// a digest preserves idempotency conflict detection without retaining the
/// potentially multi-megabyte user message or multimodal input forever.
const ACK_TOMBSTONE_PREFIX: &str = "[claw:ack-tombstone:v1]:";

fn acknowledged_payload_digest(value: &str) -> Option<&str> {
    let digest = value.strip_prefix(ACK_TOMBSTONE_PREFIX)?;
    (digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')))
    .then_some(digest)
}
type SessionRow = (
    String,
    String,
    String,
    String,
    String,
    i32,
    String,
    i32,
    Option<String>,
);
type RuntimeCompactionRow = (String, String, String, String, Option<String>);
#[derive(Debug)]
struct RequestRow {
    namespace: String,
    thread_id: String,
    request_id: String,
    user_message: String,
    input_parts: String,
    trace_id: String,
    snapshot_fingerprint: String,
    agent_id: String,
    tool_profile: String,
    run_id: String,
    state: String,
    lifecycle_state: String,
    last_sequence: i64,
    ack_required: i32,
    recovery_action: Option<String>,
    messages: String,
    created_at: String,
    updated_at: String,
}

#[derive(Debug)]
struct EccCycleRow {
    cycle_id: String,
    run_id: String,
    request_id: String,
    snapshot_fingerprint: String,
    stage: String,
    score: i64,
    signals: String,
    corrections: String,
    candidate_reference: Option<String>,
    audit_reference: Option<String>,
    review_status: String,
    observed_at: String,
    corrected_at: Option<String>,
    verified_at: Option<String>,
    closed_at: Option<String>,
    updated_at: String,
    verdict: Option<String>,
    verdict_source: Option<String>,
    verdict_provenance: Option<String>,
}

#[derive(Debug)]
struct GovernanceProposalRow {
    proposal_id: String,
    domain: String,
    target: String,
    summary: String,
    before_fingerprint: String,
    after_fingerprint: String,
    requested_by: String,
    status: String,
    reviewer_id: Option<String>,
    audit_reference: Option<String>,
    created_at: String,
    decided_at: Option<String>,
    applied_at: Option<String>,
}

impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for GovernanceProposalRow {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            proposal_id: row.try_get("proposal_id")?,
            domain: row.try_get("domain")?,
            target: row.try_get("target")?,
            summary: row.try_get("summary")?,
            before_fingerprint: row.try_get("before_fingerprint")?,
            after_fingerprint: row.try_get("after_fingerprint")?,
            requested_by: row.try_get("requested_by")?,
            status: row.try_get("status")?,
            reviewer_id: row.try_get("reviewer_id")?,
            audit_reference: row.try_get("audit_reference")?,
            created_at: row.try_get("created_at")?,
            decided_at: row.try_get("decided_at")?,
            applied_at: row.try_get("applied_at")?,
        })
    }
}

impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for EccCycleRow {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            cycle_id: row.try_get("cycle_id")?,
            run_id: row.try_get("run_id")?,
            request_id: row.try_get("request_id")?,
            snapshot_fingerprint: row.try_get("snapshot_fingerprint")?,
            stage: row.try_get("stage")?,
            score: row.try_get("score")?,
            signals: row.try_get("signals")?,
            corrections: row.try_get("corrections")?,
            candidate_reference: row.try_get("candidate_reference")?,
            audit_reference: row.try_get("audit_reference")?,
            review_status: row.try_get("review_status")?,
            observed_at: row.try_get("observed_at")?,
            corrected_at: row.try_get("corrected_at")?,
            verified_at: row.try_get("verified_at")?,
            closed_at: row.try_get("closed_at")?,
            updated_at: row.try_get("updated_at")?,
            verdict: row.try_get("verdict")?,
            verdict_source: row.try_get("verdict_source")?,
            verdict_provenance: row.try_get("verdict_provenance")?,
        })
    }
}

impl<'r> sqlx::FromRow<'r, sqlx::sqlite::SqliteRow> for RequestRow {
    fn from_row(row: &'r sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            namespace: row.try_get("namespace")?,
            thread_id: row.try_get("thread_id")?,
            request_id: row.try_get("request_id")?,
            user_message: row.try_get("user_message")?,
            input_parts: row.try_get("input_parts")?,
            trace_id: row.try_get("trace_id")?,
            snapshot_fingerprint: row.try_get("snapshot_fingerprint")?,
            agent_id: row.try_get("agent_id")?,
            tool_profile: row.try_get("tool_profile")?,
            run_id: row.try_get("run_id")?,
            state: row.try_get("state")?,
            lifecycle_state: row.try_get("lifecycle_state")?,
            last_sequence: row.try_get("last_sequence")?,
            ack_required: row.try_get("ack_required")?,
            recovery_action: row.try_get("recovery_action")?,
            messages: row.try_get("messages")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}
type AgentRow = (String, String, String, String, i32, String, String, String);

/// A conversation session
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// Unique session identifier (UUID v4)
    pub id: String,
    /// Human-readable session name
    pub name: String,
    /// ISO 8601 creation timestamp
    pub created_at: String,
    /// ISO 8601 last update timestamp
    pub updated_at: String,
    /// Conversation messages
    pub messages: Vec<Message>,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub archived: bool,
    pub agent_id: Option<String>,
}

/// Summary of a session (without messages, for listing)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: usize,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub agent_id: Option<String>,
}

/// Durable state of one presentation request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Accepted,
    InProgress,
    Completed,
    Cancelled,
    RecoveryRequired,
    Failed,
}

impl RequestState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::RecoveryRequired => "recovery_required",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Result<Self, ClawError> {
        match value {
            "accepted" => Ok(Self::Accepted),
            "in_progress" => Ok(Self::InProgress),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            "recovery_required" => Ok(Self::RecoveryRequired),
            "failed" => Ok(Self::Failed),
            other => Err(ClawError::Serialization(format!(
                "unknown durable request state '{other}'"
            ))),
        }
    }

    #[must_use]
    pub fn as_str_for_display(&self) -> &'static str {
        self.as_str()
    }
}

/// Durable request ledger row. The response is retained to make duplicate
/// requests replayable without calling the provider again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RequestRecord {
    pub namespace: String,
    pub thread_id: String,
    pub request_id: String,
    pub user_message: String,
    pub input_parts: Vec<ContentPart>,
    pub trace_id: String,
    pub snapshot_fingerprint: String,
    pub agent_id: String,
    pub tool_profile: AgentToolProfile,
    pub run_id: String,
    pub state: RequestState,
    pub lifecycle_state: RunLifecycleState,
    pub last_sequence: u64,
    pub ack_required: bool,
    pub recovery_action: Option<ActionSummary>,
    pub messages: Vec<Message>,
    pub created_at: String,
    pub updated_at: String,
    pub ecc: Option<EccCycleProjection>,
}

/// Check whether a new command is an idempotent replay of a durable request.
/// Acknowledged tombstones retain only the digest marker, while pre-ACK rows
/// continue to compare their exact payload for backward compatibility.
pub(crate) fn request_payload_matches(
    record: &RequestRecord,
    user_message: &str,
    input_parts: &[ContentPart],
) -> bool {
    if let Some(digest) = acknowledged_payload_digest(&record.user_message) {
        digest == request_input_digest(user_message, input_parts) && record.input_parts.is_empty()
    } else {
        record.user_message == user_message && record.input_parts == input_parts
    }
}

/// Fields that are advanced together after a runtime event is durably emitted.
#[derive(Clone, Copy)]
pub struct RequestLifecycleUpdate<'a> {
    pub namespace: &'a str,
    pub thread_id: &'a str,
    pub request_id: &'a str,
    pub lifecycle_state: RunLifecycleState,
    pub sequence: u64,
    pub messages: &'a [Message],
    pub ack_required: bool,
    pub recovery_action: Option<&'a ActionSummary>,
}

/// Transaction payload for one ordered runtime event and its projections.
pub struct RuntimeEventPersistence<'a> {
    pub event: &'a RuntimeEvent,
    pub messages: &'a [Message],
    pub recovery_action: Option<&'a ActionSummary>,
    pub ack_required: bool,
    pub ecc: Option<&'a EccCycleProjection>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RequestStart {
    Created(RequestRecord),
    Existing(RequestRecord),
}

/// A bounded, test-only fault script for exercising lifecycle compensation.
///
/// The hook is deliberately compiled out of production builds. It pauses or
/// fails before a durable SQL operation starts, so aborting a test task never
/// cancels an in-flight SQLite transaction.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LifecycleWriteFault {
    BlockBeforeSql,
    FailBeforeSql,
}

#[cfg(test)]
#[derive(Default)]
struct LifecycleWriteFaultState {
    script: VecDeque<LifecycleWriteFault>,
    blocked: bool,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct LifecycleWriteFaultHandle {
    state: Arc<StdMutex<LifecycleWriteFaultState>>,
    reached: Arc<Notify>,
    release: Arc<Notify>,
}

#[cfg(test)]
impl LifecycleWriteFaultHandle {
    const MAX_SCRIPT_STEPS: usize = 4;

    fn new() -> Self {
        Self {
            state: Arc::new(StdMutex::new(LifecycleWriteFaultState::default())),
            reached: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, LifecycleWriteFaultState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(crate) fn arm(&self, faults: &[LifecycleWriteFault]) -> Result<(), ClawError> {
        if faults.len() > Self::MAX_SCRIPT_STEPS {
            return Err(ClawError::Config(format!(
                "lifecycle fault script exceeds {} steps",
                Self::MAX_SCRIPT_STEPS
            )));
        }
        {
            let mut state = self.state();
            state.script.clear();
            state.script.extend(faults.iter().copied());
            state.blocked = false;
        }
        self.release.notify_waiters();
        Ok(())
    }

    pub(crate) fn clear(&self) {
        {
            let mut state = self.state();
            state.script.clear();
            state.blocked = false;
        }
        self.release.notify_waiters();
    }

    pub(crate) fn release(&self) {
        {
            let mut state = self.state();
            state.blocked = false;
        }
        self.release.notify_waiters();
    }

    pub(crate) async fn wait_until_blocked(&self) {
        loop {
            if self.state().blocked {
                return;
            }
            let notified = self.reached.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.state().blocked {
                return;
            }
            notified.await;
        }
    }

    async fn before_sql(&self) -> Result<(), ClawError> {
        let fault = self.state().script.pop_front();
        match fault {
            None => Ok(()),
            Some(LifecycleWriteFault::FailBeforeSql) => Err(ClawError::Database(
                "test-injected lifecycle write failure".to_string(),
            )),
            Some(LifecycleWriteFault::BlockBeforeSql) => {
                {
                    let mut state = self.state();
                    state.blocked = true;
                }
                self.reached.notify_waiters();
                loop {
                    if !self.state().blocked {
                        return Ok(());
                    }
                    let notified = self.release.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if !self.state().blocked {
                        return Ok(());
                    }
                    notified.await;
                }
            }
        }
    }
}

/// Stable identity fields used to claim one durable request before execution.
pub struct RequestIdentity<'a> {
    pub namespace: &'a str,
    pub thread_id: &'a str,
    pub request_id: &'a str,
    pub trace_id: &'a str,
    pub snapshot_fingerprint: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersistedAgent {
    pub id: String,
    pub name: String,
    pub status: String,
    pub model: String,
    pub archived: bool,
    pub created_at: String,
    pub updated_at: String,
    pub tool_profile: AgentToolProfile,
}

/// Session manager with `SQLite` persistence
pub struct SessionManager {
    pool: SqlitePool,
    /// SQLite has one writer; serialize every durable write/read-modify-write
    /// operation while leaving independent reads concurrent.
    runtime_write_gate: Mutex<()>,
    #[cfg(test)]
    lifecycle_write_faults: Arc<LifecycleWriteFaultHandle>,
}

impl SessionManager {
    /// Create a new `SessionManager` and initialize the database schema
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the database connection or schema initialization fails.
    pub async fn new(database_url: &str) -> Result<Self, ClawError> {
        let options = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| ClawError::Database(e.to_string()))?
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        Self::initialize(pool).await
    }

    /// Open a file-backed session store without encoding a platform path as a
    /// URL. This is required for Windows drive letters and spaces.
    pub async fn open(database_path: &Path) -> Result<Self, ClawError> {
        let options = SqliteConnectOptions::new()
            .filename(database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        Self::initialize(pool).await
    }

    async fn initialize(pool: SqlitePool) -> Result<Self, ClawError> {
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                messages TEXT NOT NULL DEFAULT '[]',
                pinned INTEGER NOT NULL DEFAULT 0,
                tags TEXT NOT NULL DEFAULT '[]',
                archived INTEGER NOT NULL DEFAULT 0,
                agent_id TEXT
            )
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        for (column, definition) in [
            ("pinned", "INTEGER NOT NULL DEFAULT 0"),
            ("tags", "TEXT NOT NULL DEFAULT '[]'"),
            ("archived", "INTEGER NOT NULL DEFAULT 0"),
            ("agent_id", "TEXT"),
        ] {
            let (count,): (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = ?")
                    .bind(column)
                    .fetch_one(&pool)
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
            if count == 0 {
                sqlx::query(&format!(
                    "ALTER TABLE sessions ADD COLUMN {column} {definition}"
                ))
                .execute(&pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
            }
        }

        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS runtime_requests (
                namespace TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                user_message TEXT NOT NULL,
                input_parts TEXT NOT NULL DEFAULT '[]',
                trace_id TEXT NOT NULL,
                snapshot_fingerprint TEXT NOT NULL,
                agent_id TEXT NOT NULL DEFAULT 'default-agent',
                tool_profile TEXT NOT NULL DEFAULT '{}',
                run_id TEXT NOT NULL DEFAULT '',
                state TEXT NOT NULL,
                lifecycle_state TEXT NOT NULL DEFAULT 'accepted',
                last_sequence INTEGER NOT NULL DEFAULT 0,
                ack_required INTEGER NOT NULL DEFAULT 0,
                recovery_action TEXT,
                messages TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (namespace, thread_id, request_id)
            )
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        for (column, definition) in [
            ("input_parts", "TEXT NOT NULL DEFAULT '[]'"),
            ("agent_id", "TEXT NOT NULL DEFAULT 'default-agent'"),
            ("tool_profile", "TEXT NOT NULL DEFAULT '{}'"),
            ("run_id", "TEXT NOT NULL DEFAULT ''"),
            ("lifecycle_state", "TEXT NOT NULL DEFAULT 'accepted'"),
            ("last_sequence", "INTEGER NOT NULL DEFAULT 0"),
            ("ack_required", "INTEGER NOT NULL DEFAULT 0"),
            ("recovery_action", "TEXT"),
        ] {
            let (count,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM pragma_table_info('runtime_requests') WHERE name = ?",
            )
            .bind(column)
            .fetch_one(&pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            if count == 0 {
                sqlx::query(&format!(
                    "ALTER TABLE runtime_requests ADD COLUMN {column} {definition}"
                ))
                .execute(&pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
            }
        }

        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS runtime_events (
                namespace TEXT NOT NULL,
                thread_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                sequence INTEGER NOT NULL,
                event TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (namespace, thread_id, request_id, sequence)
            )
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        // Keep admission, retention and projection scans indexed without
        // introducing another copy of the runtime ledger.
        for statement in [
            "CREATE INDEX IF NOT EXISTS idx_runtime_requests_lifecycle_updated ON runtime_requests(namespace, lifecycle_state, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_runtime_requests_updated ON runtime_requests(namespace, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_runtime_events_request ON runtime_events(namespace, thread_id, request_id)",
        ] {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
        }

        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS agents (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                status TEXT NOT NULL,
                model TEXT NOT NULL,
                archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                tool_profile TEXT NOT NULL DEFAULT '{}'
            )
            ",
        )
        .execute(&pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM pragma_table_info('agents') WHERE name = 'tool_profile'",
        )
        .fetch_one(&pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if count == 0 {
            sqlx::query("ALTER TABLE agents ADD COLUMN tool_profile TEXT NOT NULL DEFAULT '{}'")
                .execute(&pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
        }

        // ECC is a metadata-only durable projection. Keep its migration in a
        // transaction so a partially-created table cannot be observed by a
        // concurrent runtime opener.
        let mut migration = pool
            .begin()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS ecc_cycles (
                namespace TEXT NOT NULL,
                cycle_id TEXT NOT NULL,
                run_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                snapshot_fingerprint TEXT NOT NULL,
                stage TEXT NOT NULL,
                score INTEGER NOT NULL,
                signals TEXT NOT NULL,
                corrections TEXT NOT NULL,
                candidate_reference TEXT,
                audit_reference TEXT,
                review_status TEXT NOT NULL DEFAULT 'not_required',
                observed_at TEXT NOT NULL,
                corrected_at TEXT,
                verified_at TEXT,
                closed_at TEXT,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (namespace, run_id, request_id),
                UNIQUE (namespace, cycle_id)
            )
            ",
        )
        .execute(&mut *migration)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        migration
            .commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_ecc_cycles_review_updated ON ecc_cycles(namespace, review_status, updated_at)",
        )
        .execute(&pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        // Environment verdict columns. Guarded ALTERs keep an existing
        // database readable without a migration framework: a NULL verdict is
        // the honest value for every historical row, because no cycle before
        // this change recorded environment evidence at all.
        for (column, definition) in [
            ("verdict", "TEXT"),
            ("verdict_source", "TEXT"),
            ("verdict_provenance", "TEXT"),
        ] {
            let (count,): (i64,) = sqlx::query_as(&format!(
                "SELECT COUNT(*) FROM pragma_table_info('ecc_cycles') WHERE name = '{column}'"
            ))
            .fetch_one(&pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            if count == 0 {
                sqlx::query(&format!(
                    "ALTER TABLE ecc_cycles ADD COLUMN {column} {definition}"
                ))
                .execute(&pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
            }
        }

        let mut governance_migration = pool
            .begin()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS governance_changes (
                namespace TEXT NOT NULL,
                proposal_id TEXT NOT NULL,
                domain TEXT NOT NULL,
                target TEXT NOT NULL,
                summary TEXT NOT NULL,
                before_fingerprint TEXT NOT NULL,
                after_fingerprint TEXT NOT NULL,
                requested_by TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'proposed',
                reviewer_id TEXT,
                audit_reference TEXT,
                created_at TEXT NOT NULL,
                decided_at TEXT,
                applied_at TEXT,
                PRIMARY KEY (namespace, proposal_id)
            )
            ",
        )
        .execute(&mut *governance_migration)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        governance_migration
            .commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        Ok(Self {
            pool,
            runtime_write_gate: Mutex::new(()),
            #[cfg(test)]
            lifecycle_write_faults: Arc::new(LifecycleWriteFaultHandle::new()),
        })
    }

    /// Return the test-only lifecycle write fault controller.
    #[cfg(test)]
    pub(crate) fn test_lifecycle_write_faults(&self) -> LifecycleWriteFaultHandle {
        self.lifecycle_write_faults.as_ref().clone()
    }

    /// Create a new session with the given name
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the database insert fails.
    pub async fn create(&self, name: &str) -> Result<Session, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let messages_json = serde_json::to_string(&Vec::<Message>::new())
            .map_err(|e| ClawError::Serialization(e.to_string()))?;

        sqlx::query("INSERT INTO sessions (id, name, created_at, updated_at, messages, pinned, tags, archived, agent_id) VALUES (?, ?, ?, ?, ?, 0, '[]', 0, NULL)")
            .bind(&id)
            .bind(name)
            .bind(&now)
            .bind(&now)
            .bind(&messages_json)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        Ok(Session {
            id,
            name: name.to_string(),
            created_at: now.clone(),
            updated_at: now,
            messages: Vec::new(),
            pinned: false,
            tags: Vec::new(),
            archived: false,
            agent_id: None,
        })
    }

    /// Ensure a stable host-owned thread exists without replacing any durable
    /// messages. CLI/TUI use this for their long-lived session identity.
    pub async fn ensure_session(&self, id: &str, name: &str) -> Result<Session, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        if let Some(session) = self.get(id).await? {
            return Ok(session);
        }
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT OR IGNORE INTO sessions (id, name, created_at, updated_at, messages, pinned, tags, archived, agent_id) VALUES (?, ?, ?, ?, '[]', 0, '[]', 0, NULL)")
            .bind(id)
            .bind(name)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        self.get(id)
            .await?
            .ok_or_else(|| ClawError::NotFound(id.to_string()))
    }

    pub async fn ensure_agent(
        &self,
        id: &str,
        name: &str,
        model: &str,
    ) -> Result<PersistedAgent, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT OR IGNORE INTO agents (id, name, status, model, archived, created_at, updated_at, tool_profile) VALUES (?, ?, 'running', ?, 0, ?, ?, ?)")
            .bind(id)
            .bind(name)
            .bind(model)
            .bind(&now)
            .bind(&now)
            .bind(serde_json::to_string(&AgentToolProfile::all()).map_err(|e| ClawError::Serialization(e.to_string()))?)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        self.get_agent(id)
            .await?
            .ok_or_else(|| ClawError::NotFound(id.to_string()))
    }

    pub async fn create_agent(
        &self,
        id: &str,
        name: &str,
        model: &str,
    ) -> Result<PersistedAgent, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let now = chrono::Utc::now().to_rfc3339();
        let result = sqlx::query("INSERT INTO agents (id, name, status, model, archived, created_at, updated_at, tool_profile) VALUES (?, ?, 'running', ?, 0, ?, ?, ?)")
            .bind(id)
            .bind(name)
            .bind(model)
            .bind(&now)
            .bind(&now)
            .bind(serde_json::to_string(&AgentToolProfile::all()).map_err(|e| ClawError::Serialization(e.to_string()))?)
            .execute(&self.pool)
            .await;
        match result {
            Ok(_) => self
                .get_agent(id)
                .await?
                .ok_or_else(|| ClawError::NotFound(id.to_string())),
            Err(error) if error.to_string().contains("UNIQUE") => {
                Err(ClawError::Config(format!("agent '{id}' already exists")))
            }
            Err(error) => Err(ClawError::Database(error.to_string())),
        }
    }

    pub async fn list_agents(&self) -> Result<Vec<PersistedAgent>, ClawError> {
        let rows: Vec<AgentRow> = sqlx::query_as(
            "SELECT id, name, status, model, archived, created_at, updated_at, tool_profile FROM agents ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(rows
            .into_iter()
            .map(
                |(id, name, status, model, archived, created_at, updated_at, tool_profile)| {
                    PersistedAgent {
                        id,
                        name,
                        status,
                        model,
                        archived: archived != 0,
                        created_at,
                        updated_at,
                        tool_profile: parse_agent_tool_profile(&tool_profile),
                    }
                },
            )
            .collect())
    }

    pub async fn get_agent(&self, id: &str) -> Result<Option<PersistedAgent>, ClawError> {
        let row: Option<AgentRow> = sqlx::query_as(
            "SELECT id, name, status, model, archived, created_at, updated_at, tool_profile FROM agents WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(row.map(
            |(id, name, status, model, archived, created_at, updated_at, tool_profile)| {
                PersistedAgent {
                    id,
                    name,
                    status,
                    model,
                    archived: archived != 0,
                    created_at,
                    updated_at,
                    tool_profile: parse_agent_tool_profile(&tool_profile),
                }
            },
        ))
    }

    pub async fn update_agent_tool_profile(
        &self,
        id: &str,
        profile: &AgentToolProfile,
    ) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let serialized = serde_json::to_string(profile)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let result = sqlx::query(
            "UPDATE agents SET tool_profile = ?, updated_at = ? WHERE id = ? AND archived = 0",
        )
        .bind(serialized)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    pub async fn update_agent_status(
        &self,
        id: &str,
        status: &str,
        archived: bool,
    ) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let result =
            sqlx::query("UPDATE agents SET status = ?, archived = ?, updated_at = ? WHERE id = ?")
                .bind(status)
                .bind(if archived { 1 } else { 0 })
                .bind(chrono::Utc::now().to_rfc3339())
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    /// List all sessions (summaries without messages)
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the database query fails.
    pub async fn list(&self) -> Result<Vec<SessionSummary>, ClawError> {
        let rows: Vec<SessionSummaryRow> =
            sqlx::query_as("SELECT id, name, created_at, updated_at, json_array_length(messages), pinned, tags, agent_id FROM sessions WHERE archived = 0 ORDER BY updated_at DESC")
                .fetch_all(&self.pool)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;

        Ok(rows
            .into_iter()
            .map(
                |(id, name, created_at, updated_at, message_count, pinned, tags, agent_id)| {
                    SessionSummary {
                        id,
                        name,
                        created_at,
                        updated_at,
                        message_count: usize::try_from(message_count).unwrap_or(0),
                        pinned: pinned != 0,
                        tags: serde_json::from_str(&tags).unwrap_or_default(),
                        agent_id,
                    }
                },
            )
            .collect())
    }

    /// Get a session by ID (with messages)
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the database query or deserialization fails.
    pub async fn get(&self, id: &str) -> Result<Option<Session>, ClawError> {
        let row: Option<SessionRow> = sqlx::query_as(
            "SELECT id, name, created_at, updated_at, messages, pinned, tags, archived, agent_id FROM sessions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        match row {
            Some((
                id,
                name,
                created_at,
                updated_at,
                messages_json,
                pinned,
                tags,
                archived,
                agent_id,
            )) => {
                let messages: Vec<Message> = serde_json::from_str(&messages_json)
                    .map_err(|e| ClawError::Serialization(e.to_string()))?;
                Ok(Some(Session {
                    id,
                    name,
                    created_at,
                    updated_at,
                    messages,
                    pinned: pinned != 0,
                    tags: serde_json::from_str(&tags).unwrap_or_default(),
                    archived: archived != 0,
                    agent_id,
                }))
            }
            None => Ok(None),
        }
    }

    /// Update a session's name
    ///
    /// # Errors
    ///
    /// Returns `ClawError::NotFound` if the session does not exist,
    /// or `ClawError::Database` if the update fails.
    pub async fn update_name(&self, id: &str, name: &str) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let now = chrono::Utc::now().to_rfc3339();
        let result = sqlx::query("UPDATE sessions SET name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    /// Save (replace) messages for a session
    ///
    /// # Errors
    ///
    /// Returns `ClawError::NotFound` if the session does not exist,
    /// or `ClawError::Serialization`/`ClawError::Database` on failure.
    pub async fn save_messages(&self, id: &str, messages: &[Message]) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let now = chrono::Utc::now().to_rfc3339();
        let messages_json =
            serde_json::to_string(messages).map_err(|e| ClawError::Serialization(e.to_string()))?;

        let result = sqlx::query("UPDATE sessions SET messages = ?, updated_at = ? WHERE id = ?")
            .bind(&messages_json)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    /// Persist the default Agent selected for a thread. A null value keeps the
    /// legacy/default routing behaviour without inventing a presentation fact.
    pub async fn set_agent_id(&self, id: &str, agent_id: Option<&str>) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let result = sqlx::query("UPDATE sessions SET agent_id = ?, updated_at = ? WHERE id = ?")
            .bind(agent_id)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    /// Start or replay an idempotent request before any provider call.
    pub async fn begin_request(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
    ) -> Result<RequestStart, ClawError> {
        self.begin_request_with_agent(identity, user_message, "default-agent", "legacy-run")
            .await
    }

    /// Start or replay a request while recording the effective Agent and run
    /// identity before any provider or tool call occurs.
    pub async fn begin_request_with_agent(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
    ) -> Result<RequestStart, ClawError> {
        self.begin_request_with_agent_and_profile(
            identity,
            user_message,
            agent_id,
            run_id,
            &AgentToolProfile::all(),
        )
        .await
    }

    /// Start or replay a request while persisting the exact Agent tool
    /// projection used by the run.  A restart therefore cannot silently
    /// resume an old run with a newly changed tool profile.
    pub async fn begin_request_with_agent_and_profile(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
    ) -> Result<RequestStart, ClawError> {
        self.begin_request_with_agent_and_profile_and_input(
            identity,
            user_message,
            agent_id,
            run_id,
            tool_profile,
            &[],
        )
        .await
    }

    /// Start or replay a request while persisting its exact request-scoped
    /// multimodal input. A collision with the same identity but different
    /// parts is rejected before any provider call.
    #[allow(clippy::too_many_arguments)]
    pub async fn begin_request_with_agent_and_profile_and_input(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
    ) -> Result<RequestStart, ClawError> {
        self.begin_request_with_agent_and_profile_and_input_bounded(
            identity,
            user_message,
            agent_id,
            run_id,
            tool_profile,
            input_parts,
            None,
        )
        .await
    }

    /// Claim a request while atomically enforcing the non-terminal durable
    /// backlog limit under the same SQLite write gate as the INSERT.
    #[allow(clippy::too_many_arguments)]
    pub async fn begin_request_with_agent_and_profile_and_input_bounded(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        outstanding_limit: Option<usize>,
    ) -> Result<RequestStart, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let RequestIdentity {
            namespace,
            thread_id,
            request_id,
            trace_id,
            snapshot_fingerprint,
        } = identity;
        for (name, value) in [
            ("namespace", namespace),
            ("thread_id", thread_id),
            ("request_id", request_id),
            ("user_message", user_message),
            ("trace_id", trace_id),
            ("snapshot_fingerprint", snapshot_fingerprint),
            ("agent_id", agent_id),
            ("run_id", run_id),
        ] {
            if value.trim().is_empty() {
                return Err(ClawError::Config(format!("{name} must not be empty")));
            }
        }
        if input_parts.len() > claw_api::MAX_MULTIMODAL_PARTS {
            return Err(ClawError::Config(format!(
                "multimodal input contains too many parts (maximum {})",
                claw_api::MAX_MULTIMODAL_PARTS
            )));
        }
        for part in input_parts {
            part.validate().map_err(ClawError::Config)?;
        }
        // A local mutex cannot serialize claims made by another process.  Take
        // SQLite's writer lock before replay, capacity admission, and insert so
        // the count cannot become stale between the check and the claim.
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        let mut transaction = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        // Replay is always resolved before capacity admission.  This keeps a
        // duplicate request idempotent even when the durable outstanding
        // backlog is full, and avoids manufacturing a Busy result for an
        // already-claimed request.
        let existing: Option<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if let Some(existing) = existing {
            let record = request_from_row(existing)?;
            if !request_payload_matches(&record, user_message, input_parts) {
                return Err(ClawError::IdempotencyConflict {
                    thread_id: thread_id.to_string(),
                    request_id: request_id.to_string(),
                });
            }
            transaction
                .commit()
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
            return Ok(RequestStart::Existing(record));
        }

        if let Some(limit) = outstanding_limit {
            let (outstanding,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM runtime_requests WHERE namespace = ? AND lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed')",
            )
            .bind(namespace)
            .fetch_one(&mut *transaction)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            if usize::try_from(outstanding).unwrap_or(usize::MAX) >= limit {
                let error = ClawError::Busy {
                    scope: "runtime_outstanding".to_string(),
                    limit,
                    active: usize::try_from(outstanding).unwrap_or(usize::MAX),
                };
                transaction
                    .rollback()
                    .await
                    .map_err(|e| ClawError::Database(e.to_string()))?;
                return Err(error);
            }
        }
        let now = chrono::Utc::now().to_rfc3339();
        let tool_profile_json = serde_json::to_string(tool_profile)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let input_parts_json = serde_json::to_string(input_parts)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        // INSERT OR IGNORE closes the SELECT-then-INSERT race when two UI
        // retries arrive concurrently. Exactly one caller creates the row;
        // the other reads the durable row and follows the replay path.
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO runtime_requests (namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'accepted', 'accepted', 0, 0, NULL, '[]', ?, ?)",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .bind(user_message)
        .bind(&input_parts_json)
        .bind(trace_id)
        .bind(snapshot_fingerprint)
        .bind(agent_id)
        .bind(&tool_profile_json)
        .bind(run_id)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if inserted.rows_affected() == 1 {
            let record = RequestRecord {
                namespace: namespace.to_string(),
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
                user_message: user_message.to_string(),
                input_parts: input_parts.to_vec(),
                trace_id: trace_id.to_string(),
                snapshot_fingerprint: snapshot_fingerprint.to_string(),
                agent_id: agent_id.to_string(),
                tool_profile: tool_profile.clone(),
                run_id: run_id.to_string(),
                state: RequestState::Accepted,
                lifecycle_state: RunLifecycleState::Accepted,
                last_sequence: 0,
                ack_required: false,
                recovery_action: None,
                messages: Vec::new(),
                created_at: now.clone(),
                updated_at: now,
                ecc: None,
            };
            transaction
                .commit()
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
            return Ok(RequestStart::Created(record));
        }

        // INSERT OR IGNORE can still observe a row created by another process
        // between the replay SELECT and this transaction.  Read it back and
        // apply the same conflict check instead of returning a second claim.
        let existing: RequestRow = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let record = request_from_row(existing)?;
        if !request_payload_matches(&record, user_message, input_parts) {
            return Err(ClawError::IdempotencyConflict {
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
            });
        }
        transaction
            .commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(RequestStart::Existing(record))
    }

    /// Update the request ledger only after the corresponding durable action
    /// or final message has been persisted.
    pub async fn update_request(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        state: RequestState,
        messages: &[Message],
    ) -> Result<RequestRecord, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let messages_json =
            serde_json::to_string(messages).map_err(|e| ClawError::Serialization(e.to_string()))?;
        let now = chrono::Utc::now().to_rfc3339();
        let result = sqlx::query(
            "UPDATE runtime_requests SET state = ?, lifecycle_state = ?, ack_required = ?, messages = ?, updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(state.as_str())
        .bind(lifecycle_state_name(request_state_lifecycle(&state)))
        .bind(if matches!(state, RequestState::Completed) { 1 } else { 0 })
        .bind(messages_json)
        .bind(&now)
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(format!(
                "request {namespace}/{thread_id}/{request_id}"
            )));
        }
        self.get_request(namespace, thread_id, request_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(request_id.to_string()))
    }

    /// Compensate a durable claim when execution setup fails or a worker exits
    /// abnormally. This is intentionally terminal for non-recovery lifecycle
    /// states so no orphaned accepted/running request remains after a spawn or
    /// panic boundary.
    pub async fn mark_request_failed(
        &self,
        namespace: &str,
        request: &claw_api::CommandRequest,
        reason: &str,
    ) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let result = sqlx::query(
            "UPDATE runtime_requests SET state = 'failed', lifecycle_state = 'failed', updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND lifecycle_state IN ('accepted', 'running', 'cancelling')",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(namespace)
        .bind(&request.thread_id)
        .bind(&request.request_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(format!("{reason}: {e}")))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(format!(
                "request {namespace}/{}/{}",
                request.thread_id, request.request_id
            )));
        }
        Ok(())
    }

    /// Advance a request projection after its durable work has been recorded.
    pub async fn update_request_lifecycle(
        &self,
        update: RequestLifecycleUpdate<'_>,
    ) -> Result<RequestRecord, ClawError> {
        #[cfg(test)]
        self.lifecycle_write_faults.before_sql().await?;
        let _write_gate = self.runtime_write_gate.lock().await;
        let messages_json = serde_json::to_string(update.messages)
            .map_err(|e| ClawError::Serialization(e.to_string()))?;
        let recovery_json = update
            .recovery_action
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| ClawError::Serialization(e.to_string()))?;
        let state = request_state_for_lifecycle(update.lifecycle_state);
        let lifecycle_name = lifecycle_state_name(update.lifecycle_state);
        let sequence = i64::try_from(update.sequence).unwrap_or(i64::MAX);
        let result = sqlx::query(
            "UPDATE runtime_requests SET state = ?, lifecycle_state = ?, last_sequence = ?, ack_required = ?, recovery_action = ?, messages = ?, updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND (last_sequence < ? OR (last_sequence = ? AND (lifecycle_state = ? OR (lifecycle_state = 'completed_pending_ack' AND ? = 'completed') OR (lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') AND ? IN ('cancelled', 'failed', 'recovery_required'))))) AND (lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') OR lifecycle_state = ? OR (lifecycle_state = 'completed_pending_ack' AND ? = 'completed'))",
        )
        .bind(state.as_str())
        .bind(lifecycle_name)
        .bind(sequence)
        .bind(if update.ack_required { 1 } else { 0 })
        .bind(recovery_json)
        .bind(messages_json)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(update.namespace)
        .bind(update.thread_id)
        .bind(update.request_id)
        .bind(sequence)
        .bind(sequence)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            let existing = self
                .get_request(update.namespace, update.thread_id, update.request_id)
                .await?;
            return match existing {
                Some(record) => Err(ClawError::Execution(format!(
                    "stale lifecycle update for request {}/{}/{} (durable sequence {}, requested {})",
                    update.namespace,
                    update.thread_id,
                    update.request_id,
                    record.last_sequence,
                    update.sequence
                ))),
                None => Err(ClawError::NotFound(format!(
                    "request {}/{}/{}",
                    update.namespace, update.thread_id, update.request_id
                ))),
            };
        }
        self.get_request(update.namespace, update.thread_id, update.request_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(update.request_id.to_string()))
    }

    /// Persist one ordered runtime event. Retries with the same sequence are
    /// idempotent and never create duplicate presentation events.
    pub async fn append_runtime_event(
        &self,
        namespace: &str,
        event: &RuntimeEvent,
    ) -> Result<(), ClawError> {
        // Token deltas are volatile presentation data.  Keep this legacy
        // helper aligned with the canonical facade path so a compatibility
        // caller cannot accidentally turn every streamed chunk into SQLite
        // history.
        if matches!(&event.kind, RuntimeEventKind::Token { .. }) {
            return Ok(());
        }
        let _write_gate = self.runtime_write_gate.lock().await;
        let payload =
            serde_json::to_string(event).map_err(|e| ClawError::Serialization(e.to_string()))?;
        sqlx::query(
            "INSERT OR IGNORE INTO runtime_events (namespace, thread_id, request_id, sequence, event, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(namespace)
        .bind(&event.thread_id)
        .bind(&event.request_id)
        .bind(i64::try_from(event.sequence).unwrap_or(i64::MAX))
        .bind(payload)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(())
    }

    /// Atomically persist an ordered runtime event, its request projection, and
    /// an optional ECC cycle before the event can be published to subscribers.
    /// Replaying the same sequence is idempotent and never moves the request
    /// cursor backwards.
    pub async fn persist_runtime_event(
        &self,
        namespace: &str,
        persistence: RuntimeEventPersistence<'_>,
    ) -> Result<(), ClawError> {
        if matches!(&persistence.event.kind, RuntimeEventKind::Token { .. }) {
            return Ok(());
        }
        #[cfg(test)]
        self.lifecycle_write_faults.before_sql().await?;
        let _write_gate = self.runtime_write_gate.lock().await;
        let event = persistence.event;
        let messages = persistence.messages;
        let recovery_action = persistence.recovery_action;
        let ack_required = persistence.ack_required;
        let ecc = persistence.ecc;
        let event_lifecycle_name = lifecycle_state_name(event.state);
        let payload =
            serde_json::to_string(event).map_err(|e| ClawError::Serialization(e.to_string()))?;
        let messages_json =
            serde_json::to_string(messages).map_err(|e| ClawError::Serialization(e.to_string()))?;
        let recovery_json = recovery_action
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| ClawError::Serialization(e.to_string()))?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        // ECC candidates are bounded independently from runtime requests. A
        // full review backlog must not turn an otherwise valid lifecycle
        // event into a run-level RecoveryRequired state: the event and request
        // projection remain durable, while this new candidate is explicitly
        // dropped from the ECC table and can be retried after review backlog
        // drains. Existing rows are always allowed so a later lifecycle event
        // can update its metadata without growing the pending set.
        let persist_ecc = if let Some(cycle) = ecc {
            if cycle.candidate_reference.is_some()
                && cycle.review_status == EccReviewStatus::Pending
            {
                let (pending,): (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM ecc_cycles WHERE namespace = ? AND review_status = 'pending' AND candidate_reference IS NOT NULL",
                )
                .bind(namespace)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
                let existing: Option<(i64,)> = sqlx::query_as(
                    "SELECT 1 FROM ecc_cycles WHERE namespace = ? AND run_id = ? AND request_id = ? LIMIT 1",
                )
                .bind(namespace)
                .bind(&cycle.run_id)
                .bind(&cycle.request_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| ClawError::Database(e.to_string()))?;
                let allowed = pending < 256 || existing.is_some();
                if !allowed {
                    tracing::warn!(
                        namespace,
                        run_id = %cycle.run_id,
                        pending,
                        limit = 256,
                        "ECC review backlog is full; lifecycle event will be committed without a new learning candidate"
                    );
                }
                allowed
            } else {
                true
            }
        } else {
            false
        };
        sqlx::query(
            "INSERT OR IGNORE INTO runtime_events (namespace, thread_id, request_id, sequence, event, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(namespace)
        .bind(&event.thread_id)
        .bind(&event.request_id)
        .bind(i64::try_from(event.sequence).unwrap_or(i64::MAX))
        .bind(payload)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        let request_update = sqlx::query(
            "UPDATE runtime_requests SET state = ?, lifecycle_state = ?, last_sequence = ?, ack_required = ?, recovery_action = ?, messages = ?, updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND last_sequence < ? AND (lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') OR lifecycle_state = ? OR (lifecycle_state = 'completed_pending_ack' AND ? = 'completed'))",
        )
        .bind(request_state_for_lifecycle(event.state).as_str())
        .bind(lifecycle_state_name(event.state))
        .bind(i64::try_from(event.sequence).unwrap_or(i64::MAX))
        .bind(if ack_required { 1 } else { 0 })
        .bind(recovery_json)
        .bind(messages_json)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(namespace)
        .bind(&event.thread_id)
        .bind(&event.request_id)
        .bind(i64::try_from(event.sequence).unwrap_or(i64::MAX))
        .bind(event_lifecycle_name)
        .bind(event_lifecycle_name)
        .execute(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        if request_update.rows_affected() == 0 {
            // Same fail-closed contract as `update_request_lifecycle`: the
            // cursor guard refused this write, so the caller must not advance its
            // in-memory projection to a sequence the ledger never stored.
            // Returning here also drops the transaction, which rolls back the
            // event row above so `runtime_events` cannot keep an unmarked gap.
            return Err(ClawError::Execution(format!(
                "stale runtime event for request {}/{}/{} at sequence {}",
                namespace, event.thread_id, event.request_id, event.sequence
            )));
        }

        if persist_ecc && let Some(cycle) = ecc {
            upsert_ecc_cycle_tx(&mut tx, namespace, cycle).await?;
        }

        tx.commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))
    }

    /// Persist or idempotently update one metadata-only ECC cycle.
    pub async fn upsert_ecc_cycle(
        &self,
        namespace: &str,
        cycle: &EccCycleProjection,
    ) -> Result<EccCycleProjection, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        if cycle.candidate_reference.is_some() && cycle.review_status == EccReviewStatus::Pending {
            let (pending,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM ecc_cycles WHERE namespace = ? AND review_status = 'pending' AND candidate_reference IS NOT NULL",
            )
            .bind(namespace)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            let existing: Option<(i64,)> = sqlx::query_as(
                "SELECT 1 FROM ecc_cycles WHERE namespace = ? AND run_id = ? AND request_id = ? LIMIT 1",
            )
            .bind(namespace)
            .bind(&cycle.run_id)
            .bind(&cycle.request_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            if pending >= 256 && existing.is_none() {
                return Err(ClawError::ResourceLimit(
                    "ECC review backlog is full (256 pending candidates)".to_string(),
                ));
            }
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        upsert_ecc_cycle_tx(&mut tx, namespace, cycle).await?;
        tx.commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        self.get_ecc_cycle(namespace, &cycle.run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(cycle.cycle_id.clone()))
    }

    pub async fn get_ecc_cycle(
        &self,
        namespace: &str,
        run_id: &str,
    ) -> Result<Option<EccCycleProjection>, ClawError> {
        let row: Option<EccCycleRow> = sqlx::query_as(&format!(
            "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? AND run_id = ?"
        ))
        .bind(namespace)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        row.map(ecc_cycle_from_row).transpose()
    }

    pub async fn list_ecc_cycles(
        &self,
        namespace: &str,
    ) -> Result<Vec<EccCycleProjection>, ClawError> {
        let rows: Vec<EccCycleRow> = sqlx::query_as(&format!(
            "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? ORDER BY updated_at DESC LIMIT 10256"
        ))
        .bind(namespace)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        rows.into_iter().map(ecc_cycle_from_row).collect()
    }

    /// Apply a human review decision without activating any prompt, provider,
    /// tool, policy, or source-code change.
    pub async fn review_ecc_cycle(
        &self,
        namespace: &str,
        cycle_id: &str,
        decision: EccReviewDecision,
    ) -> Result<EccCycleProjection, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let existing: EccCycleRow = sqlx::query_as(&format!(
            "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? AND cycle_id = ?"
        ))
        .bind(namespace)
        .bind(cycle_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?
        .ok_or_else(|| ClawError::NotFound(cycle_id.to_string()))?;
        let current = ecc_cycle_from_row(existing)?;
        if current.candidate_reference.is_none() {
            return Err(ClawError::Config(
                "ECC cycle has no reviewable learning candidate".to_string(),
            ));
        }
        let desired = match decision {
            EccReviewDecision::Approve => EccReviewStatus::Approved,
            EccReviewDecision::Reject => EccReviewStatus::Rejected,
        };
        // The RPent publish gate. Approval is refused before the ledger moves,
        // so `review_status` can never claim an approval the runtime will not
        // honour. A human can always reject: rejection needs no environment
        // evidence, and refusing it would strand the row as pending forever.
        if desired == EccReviewStatus::Approved
            && !matches!(
                current.verdict.as_deref(),
                Some(ecc_verdict::ENV_SUCCESS) | Some(ecc_verdict::OPERATOR_SUCCESS)
            )
        {
            return Err(ClawError::PermissionDenied(format!(
                "ECC publish requires an environment-confirmed verdict (cycle {cycle_id} has {:?})",
                current.verdict.as_deref()
            )));
        }
        if matches!(
            current.review_status,
            EccReviewStatus::Approved | EccReviewStatus::Rejected
        ) {
            if current.review_status != desired {
                return Err(ClawError::IdempotencyConflict {
                    thread_id: current.run_id,
                    request_id: cycle_id.to_string(),
                });
            }
            return Ok(current);
        }
        let audit_reference = Some(format!("ecc-review:{cycle_id}"));
        sqlx::query(
            "UPDATE ecc_cycles SET review_status = ?, audit_reference = ?, updated_at = ? WHERE namespace = ? AND cycle_id = ? AND review_status = 'pending'",
        )
        .bind(ecc_review_status_name(desired))
        .bind(&audit_reference)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(namespace)
        .bind(cycle_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        self.get_ecc_cycle(namespace, &current.run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(cycle_id.to_string()))
    }

    /// Record an operator's adjudication of an unobservable side effect.
    ///
    /// This is the only way an `operator_*` verdict can ever be written; it is
    /// never derived automatically. The decision is bound to the exact
    /// `(run_id, action_id)` the operator saw, so it cannot be reused as a
    /// general claim that the same approach works again.
    ///
    /// `ActionSummary` supplies that identity. It comes from the runtime's own
    /// pending-action projection, which is already the value a human acted on.
    pub async fn adjudicate_ecc_cycle(
        &self,
        namespace: &str,
        cycle_id: &str,
        action: &ActionSummary,
        succeeded: bool,
    ) -> Result<EccCycleProjection, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let action_id = action.action_id.trim();
        if action_id.is_empty() || action.tool_name.trim().is_empty() {
            return Err(ClawError::Config(
                "operator adjudication requires a non-empty action_id and tool_name".to_string(),
            ));
        }
        let existing: EccCycleRow = sqlx::query_as(&format!(
            "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? AND cycle_id = ?"
        ))
        .bind(namespace)
        .bind(cycle_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?
        .ok_or_else(|| ClawError::NotFound(cycle_id.to_string()))?;
        let current = ecc_cycle_from_row(existing)?;
        // Operator adjudication covers exactly one case: the environment could
        // not decide. Once a verdict exists the two sources are mutually
        // exclusive, so an environment result is never silently overwritten and
        // a decision is never silently rewritten.
        if current.verdict.is_some() {
            return Err(ClawError::PermissionDenied(format!(
                "ECC cycle {cycle_id} already carries verdict {:?}; operator adjudication applies only to an undecided cycle",
                current.verdict.as_deref()
            )));
        }
        // The evidence names the exact action adjudicated. An empty action_id
        // would make the verdict unreferenceable, which is why it is refused
        // above rather than stored as a vague success.
        let evidence = serde_json::json!([{
            "run_id": action.run_id,
            "action_id": action_id,
            "tool_name": action.tool_name,
            "ack_stage": serde_json::Value::Null,
            "reviewer": action.reason,
        }])
        .to_string();
        sqlx::query(
            "UPDATE ecc_cycles SET verdict = ?, verdict_source = ?, verdict_provenance = ?, updated_at = ? WHERE namespace = ? AND cycle_id = ?",
        )
        .bind(if succeeded {
            ecc_verdict::OPERATOR_SUCCESS
        } else {
            ecc_verdict::OPERATOR_FAILURE
        })
        .bind(ecc_verdict_source::OPERATOR)
        .bind(evidence)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(namespace)
        .bind(cycle_id)
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        self.get_ecc_cycle(namespace, &current.run_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(cycle_id.to_string()))
    }

    /// Persist one metadata-only governance proposal.
    pub async fn create_governance_proposal(
        &self,
        namespace: &str,
        proposal: &GovernanceProposal,
    ) -> Result<GovernanceProposal, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        sqlx::query(
            "INSERT INTO governance_changes (namespace, proposal_id, domain, target, summary, before_fingerprint, after_fingerprint, requested_by, status, reviewer_id, audit_reference, created_at, decided_at, applied_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(namespace)
        .bind(&proposal.proposal_id)
        .bind(governance_domain_name(proposal.domain))
        .bind(&proposal.target)
        .bind(&proposal.summary)
        .bind(&proposal.before_fingerprint)
        .bind(&proposal.after_fingerprint)
        .bind(&proposal.requested_by)
        .bind(governance_status_name(proposal.status))
        .bind(&proposal.reviewer_id)
        .bind(&proposal.audit_reference)
        .bind(&proposal.created_at)
        .bind(&proposal.decided_at)
        .bind(&proposal.applied_at)
        .execute(&self.pool)
        .await
        .map_err(|error| {
            if error.to_string().contains("UNIQUE") {
                ClawError::IdempotencyConflict {
                    thread_id: namespace.to_string(),
                    request_id: proposal.proposal_id.clone(),
                }
            } else {
                ClawError::Database(error.to_string())
            }
        })?;
        self.get_governance_proposal(namespace, &proposal.proposal_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(proposal.proposal_id.clone()))
    }

    pub async fn get_governance_proposal(
        &self,
        namespace: &str,
        proposal_id: &str,
    ) -> Result<Option<GovernanceProposal>, ClawError> {
        let row: Option<GovernanceProposalRow> = sqlx::query_as(
            "SELECT proposal_id, domain, target, summary, before_fingerprint, after_fingerprint, requested_by, status, reviewer_id, audit_reference, created_at, decided_at, applied_at FROM governance_changes WHERE namespace = ? AND proposal_id = ?",
        )
        .bind(namespace)
        .bind(proposal_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        row.map(governance_proposal_from_row).transpose()
    }

    pub async fn list_governance_proposals(
        &self,
        namespace: &str,
    ) -> Result<Vec<GovernanceProposal>, ClawError> {
        let rows: Vec<GovernanceProposalRow> = sqlx::query_as(
            "SELECT proposal_id, domain, target, summary, before_fingerprint, after_fingerprint, requested_by, status, reviewer_id, audit_reference, created_at, decided_at, applied_at FROM governance_changes WHERE namespace = ? ORDER BY created_at DESC",
        )
        .bind(namespace)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        rows.into_iter().map(governance_proposal_from_row).collect()
    }

    pub async fn review_governance_proposal(
        &self,
        namespace: &str,
        proposal_id: &str,
        decision: GovernanceDecision,
        reviewer_id: &str,
    ) -> Result<GovernanceProposal, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        if reviewer_id.trim().is_empty() || reviewer_id.len() > 128 {
            return Err(ClawError::Config(
                "reviewer_id must contain 1-128 bytes".to_string(),
            ));
        }
        let current = self
            .get_governance_proposal(namespace, proposal_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(proposal_id.to_string()))?;
        let desired = match decision {
            GovernanceDecision::Approve => GovernanceStatus::Approved,
            GovernanceDecision::Reject => GovernanceStatus::Rejected,
        };
        if matches!(
            current.status,
            GovernanceStatus::Approved | GovernanceStatus::Rejected | GovernanceStatus::Applied
        ) {
            let same = current.status == desired
                || (current.status == GovernanceStatus::Applied
                    && desired == GovernanceStatus::Approved);
            if same {
                return Ok(current);
            }
            return Err(ClawError::IdempotencyConflict {
                thread_id: namespace.to_string(),
                request_id: proposal_id.to_string(),
            });
        }
        if current.status != GovernanceStatus::Proposed {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: format!("status is {:?}", current.status),
            });
        }
        let now = chrono::Utc::now().to_rfc3339();
        let audit_reference = format!("governance-review:{proposal_id}");
        sqlx::query(
            "UPDATE governance_changes SET status = ?, reviewer_id = ?, audit_reference = ?, decided_at = ? WHERE namespace = ? AND proposal_id = ? AND status = 'proposed'",
        )
        .bind(governance_status_name(desired))
        .bind(reviewer_id.trim())
        .bind(&audit_reference)
        .bind(&now)
        .bind(namespace)
        .bind(proposal_id)
        .execute(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        self.get_governance_proposal(namespace, proposal_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(proposal_id.to_string()))
    }

    pub async fn mark_governance_applied(
        &self,
        namespace: &str,
        proposal_id: &str,
        after_fingerprint: &str,
    ) -> Result<GovernanceProposal, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let current = self
            .get_governance_proposal(namespace, proposal_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(proposal_id.to_string()))?;
        if current.status == GovernanceStatus::Applied {
            if current.after_fingerprint == after_fingerprint {
                return Ok(current);
            }
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "already applied with a different fingerprint".to_string(),
            });
        }
        if current.status != GovernanceStatus::Approved {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "proposal is not approved".to_string(),
            });
        }
        if current.after_fingerprint != after_fingerprint {
            return Err(ClawError::GovernanceStale {
                proposal_id: proposal_id.to_string(),
                reason: "candidate fingerprint does not match".to_string(),
            });
        }
        let now = chrono::Utc::now().to_rfc3339();
        let audit_reference = format!("governance-apply:{proposal_id}");
        sqlx::query(
            "UPDATE governance_changes SET status = 'applied', audit_reference = ?, applied_at = ? WHERE namespace = ? AND proposal_id = ? AND status = 'approved'",
        )
        .bind(&audit_reference)
        .bind(&now)
        .bind(namespace)
        .bind(proposal_id)
        .execute(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        self.get_governance_proposal(namespace, proposal_id)
            .await?
            .ok_or_else(|| ClawError::NotFound(proposal_id.to_string()))
    }

    /// Load events after a sequence for reconnect and gap compensation.
    pub async fn runtime_events_since(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        after_sequence: u64,
    ) -> Result<Vec<RuntimeEvent>, ClawError> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT event FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ? AND sequence > ? ORDER BY sequence ASC",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .bind(i64::try_from(after_sequence).unwrap_or(i64::MAX))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        rows.into_iter()
            .map(|(payload,)| {
                serde_json::from_str(&payload).map_err(|e| ClawError::Serialization(e.to_string()))
            })
            .collect()
    }

    pub async fn get_request(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
    ) -> Result<Option<RequestRecord>, ClawError> {
        let row: Option<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut record = request_from_row(row)?;
        record.ecc = self.get_ecc_cycle(namespace, &record.run_id).await?;
        Ok(Some(record))
    }

    /// Find a durable request by its stable run identity for reconnects after
    /// the presentation process has restarted.
    pub async fn get_request_by_run(
        &self,
        namespace: &str,
        run_id: &str,
    ) -> Result<Option<RequestRecord>, ClawError> {
        let row: Option<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at FROM runtime_requests WHERE namespace = ? AND run_id = ?",
        )
        .bind(namespace)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut record = request_from_row(row)?;
        record.ecc = self.get_ecc_cycle(namespace, &record.run_id).await?;
        Ok(Some(record))
    }

    /// List durable requests that have not reached a terminal lifecycle state.
    pub async fn list_active_requests(
        &self,
        namespace: &str,
    ) -> Result<Vec<RequestRecord>, ClawError> {
        let rows: Vec<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at FROM runtime_requests WHERE namespace = ? AND lifecycle_state NOT IN ('cancelled', 'completed', 'failed') ORDER BY updated_at DESC",
        )
        .bind(namespace)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let mut record = request_from_row(row)?;
            record.ecc = self.get_ecc_cycle(namespace, &record.run_id).await?;
            records.push(record);
        }
        Ok(records)
    }

    /// Count non-terminal requests without materializing their messages. This
    /// is the durable outstanding admission guard and therefore runs before a
    /// new ledger row is claimed.
    pub async fn count_outstanding_requests(&self, namespace: &str) -> Result<usize, ClawError> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM runtime_requests WHERE namespace = ? AND lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed')",
        )
        .bind(namespace)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Remove all presentation event details after ACK while retaining the
    /// request row (including its last sequence) as an idempotency tombstone.
    pub async fn delete_runtime_event_details(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
    ) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        // Read the original request payload while it is still available so
        // the tombstone can retain only a bounded digest for conflict checks.
        let original: Option<RuntimeCompactionRow> = sqlx::query_as(
            "SELECT user_message, input_parts, tool_profile, messages, recovery_action FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let tombstone = original
            .map(
                |(
                    user_message,
                    input_parts_json,
                    tool_profile_json,
                    messages_json,
                    recovery_action,
                )| {
                    let input_parts = serde_json::from_str::<Vec<ContentPart>>(&input_parts_json)
                        .unwrap_or_default();
                    // Recognize an existing tombstone by its entire compact row
                    // shape, not by a user-controlled text prefix alone. This
                    // makes repeated ACK cleanup idempotent without allowing an
                    // exact prefix-plus-digest user message to collide.
                    let already_compacted = input_parts.is_empty()
                        && tool_profile_json == "{}"
                        && messages_json == "[]"
                        && recovery_action.is_none()
                        && acknowledged_payload_digest(&user_message).is_some();
                    if already_compacted {
                        user_message
                    } else {
                        format!(
                            "{ACK_TOMBSTONE_PREFIX}{}",
                            request_input_digest(&user_message, &input_parts)
                        )
                    }
                },
            )
            .unwrap_or_else(|| format!("{ACK_TOMBSTONE_PREFIX}{}", request_input_digest("", &[])));

        // The request row remains the compact idempotency/replay tombstone.
        // Runtime events are presentation details and must not duplicate the
        // complete response after ACK.
        sqlx::query(
            "DELETE FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        // Keep the request row as a compact idempotency tombstone.  The full
        // assistant transcript is already projected into the owning session;
        // retaining it here would create an unbounded second history copy.
        sqlx::query(
            "UPDATE runtime_requests SET user_message = ?, input_parts = '[]', tool_profile = '{}', messages = '[]', recovery_action = NULL WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(tombstone)
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(())
    }

    /// Apply terminal TTL and quantity limits. Non-terminal operator backlog
    /// is never selected for deletion.
    pub async fn maintain_runtime_retention(
        &self,
        namespace: &str,
        retention_days: u32,
        max_terminal_requests: usize,
    ) -> Result<usize, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let cutoff =
            (chrono::Utc::now() - chrono::Duration::days(i64::from(retention_days))).to_rfc3339();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        let mut candidates: Vec<(String, String, String)> = sqlx::query_as(
            // An escalated cycle is the runtime's own signal that an operator still has to act,
            // so it protects its run row from retention regardless of whether a learning
            // candidate needed review (an escalated cycle's candidate_reference is None,
            // which yields not_required, so review_status alone would let it be aged out).
            "SELECT thread_id, request_id, run_id FROM runtime_requests WHERE namespace = ? AND lifecycle_state IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') AND updated_at < ? AND NOT EXISTS (SELECT 1 FROM ecc_cycles WHERE ecc_cycles.namespace = runtime_requests.namespace AND ecc_cycles.run_id = runtime_requests.run_id AND (ecc_cycles.review_status = 'pending' OR ecc_cycles.stage = 'escalated'))",
        )
        .bind(namespace)
        .bind(&cutoff)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let offset = i64::try_from(max_terminal_requests).unwrap_or(i64::MAX);
        let excess: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT thread_id, request_id, run_id FROM runtime_requests WHERE namespace = ? AND lifecycle_state IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') AND NOT EXISTS (SELECT 1 FROM ecc_cycles WHERE ecc_cycles.namespace = runtime_requests.namespace AND ecc_cycles.run_id = runtime_requests.run_id AND (ecc_cycles.review_status = 'pending' OR ecc_cycles.stage = 'escalated')) ORDER BY updated_at DESC LIMIT -1 OFFSET ?",
        )
        .bind(namespace)
        .bind(offset)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        candidates.extend(excess);
        candidates.sort();
        candidates.dedup();
        for (thread_id, request_id, run_id) in &candidates {
            sqlx::query(
                "DELETE FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ?",
            )
            .bind(namespace)
            .bind(thread_id)
            .bind(request_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            sqlx::query(
                "DELETE FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND lifecycle_state IN ('cancelled', 'completed_pending_ack', 'completed', 'failed')",
            )
            .bind(namespace)
            .bind(thread_id)
            .bind(request_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
            sqlx::query(
                // Retention must not age out a cycle an operator still has to act on.
                // The escalated exclusion is enforced upstream by the candidate and
                // excess queries, which share this transaction's (namespace, run_id)
                // key: a run carrying an escalated cycle never becomes a deletion
                // candidate, so this loop never reaches one. Do not re-add a stage
                // predicate here believing it is what protects escalated -- a mutation
                // deleting only that predicate leaves every test green.
                "DELETE FROM ecc_cycles WHERE namespace = ? AND run_id = ? AND review_status IN ('approved', 'rejected', 'not_required')",
            )
            .bind(namespace)
            .bind(run_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        }
        tx.commit()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(candidates.len())
    }

    /// Toggle the durable pinned flag for a session.
    pub async fn toggle_pin(&self, id: &str) -> Result<bool, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let result = sqlx::query(
            "UPDATE sessions SET pinned = CASE pinned WHEN 0 THEN 1 ELSE 0 END, updated_at = ? WHERE id = ? AND archived = 0",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        let (pinned,): (i32,) = sqlx::query_as("SELECT pinned FROM sessions WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(pinned != 0)
    }

    /// Add a normalized tag to a durable session.
    pub async fn add_tag(&self, id: &str, tag: &str) -> Result<Vec<String>, ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let tag = tag.trim();
        if tag.is_empty() || tag.len() > 64 {
            return Err(ClawError::Config(
                "session tag must contain 1-64 bytes".to_string(),
            ));
        }
        let session = self
            .get(id)
            .await?
            .ok_or_else(|| ClawError::NotFound(id.to_string()))?;
        let mut tags = session.tags;
        if !tags.iter().any(|existing| existing == tag) {
            tags.push(tag.to_string());
        }
        let tags_json =
            serde_json::to_string(&tags).map_err(|e| ClawError::Serialization(e.to_string()))?;
        sqlx::query("UPDATE sessions SET tags = ?, updated_at = ? WHERE id = ? AND archived = 0")
            .bind(tags_json)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        Ok(tags)
    }

    /// Archive a session without destroying its durable conversation history.
    pub async fn archive(&self, id: &str) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let result = sqlx::query("UPDATE sessions SET archived = 1, updated_at = ? WHERE id = ?")
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    /// Delete a session by ID
    ///
    /// # Errors
    ///
    /// Returns `ClawError::NotFound` if the session does not exist,
    /// or `ClawError::Database` if the delete fails.
    pub async fn delete(&self, id: &str) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let result = sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        if result.rows_affected() == 0 {
            return Err(ClawError::NotFound(id.to_string()));
        }
        Ok(())
    }

    /// Get the number of sessions
    ///
    /// # Errors
    ///
    /// Returns `ClawError::Database` if the count query fails.
    pub async fn count(&self) -> Result<usize, ClawError> {
        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sessions WHERE archived = 0")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        usize::try_from(row.0).map_err(|_| ClawError::Database("invalid count".to_string()))
    }

    /// Close the SQLite pool during an orderly runtime shutdown.
    pub async fn close(&self) {
        let _write_gate = self.runtime_write_gate.lock().await;
        self.pool.close().await;
    }
}

fn request_input_digest(user_message: &str, input_parts: &[ContentPart]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(user_message.as_bytes());
    hasher.update([0_u8]);
    // ContentPart validation happens before a request is claimed.  Serialization
    // is therefore infallible in practice; the empty JSON fallback keeps this
    // helper total without introducing a panic into the persistence path.
    let encoded = serde_json::to_vec(input_parts).unwrap_or_else(|_| b"[]".to_vec());
    hasher.update(encoded);
    let digest = hasher.finalize();
    format!("{digest:x}")
}

fn request_from_row(row: RequestRow) -> Result<RequestRecord, ClawError> {
    let RequestRow {
        namespace,
        thread_id,
        request_id,
        user_message,
        input_parts,
        trace_id,
        snapshot_fingerprint,
        agent_id,
        tool_profile,
        run_id,
        state,
        lifecycle_state,
        last_sequence,
        ack_required,
        recovery_action,
        messages,
        created_at,
        updated_at,
    } = row;
    let tool_profile = serde_json::from_str(&tool_profile)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    let input_parts = serde_json::from_str(&input_parts)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    Ok(RequestRecord {
        namespace,
        thread_id,
        request_id,
        user_message,
        input_parts,
        trace_id,
        snapshot_fingerprint,
        agent_id,
        tool_profile,
        run_id,
        state: RequestState::parse(&state)?,
        lifecycle_state: parse_lifecycle_state(&lifecycle_state)?,
        last_sequence: u64::try_from(last_sequence).unwrap_or(0),
        ack_required: ack_required != 0,
        recovery_action: recovery_action
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|error| ClawError::Serialization(error.to_string()))
            })
            .transpose()?,
        messages: serde_json::from_str(&messages)
            .map_err(|error| ClawError::Serialization(error.to_string()))?,
        created_at,
        updated_at,
        ecc: None,
    })
}

fn request_state_lifecycle(state: &RequestState) -> RunLifecycleState {
    match state {
        RequestState::Accepted => RunLifecycleState::Accepted,
        RequestState::InProgress => RunLifecycleState::Running,
        RequestState::Completed => RunLifecycleState::CompletedPendingAck,
        RequestState::Cancelled => RunLifecycleState::Cancelled,
        RequestState::RecoveryRequired => RunLifecycleState::RecoveryRequired,
        RequestState::Failed => RunLifecycleState::Failed,
    }
}

fn request_state_for_lifecycle(state: RunLifecycleState) -> RequestState {
    match state {
        RunLifecycleState::Accepted => RequestState::Accepted,
        RunLifecycleState::Running => RequestState::InProgress,
        RunLifecycleState::WaitingConfirmation => RequestState::InProgress,
        RunLifecycleState::RecoveryRequired => RequestState::RecoveryRequired,
        RunLifecycleState::Cancelling | RunLifecycleState::Cancelled => RequestState::Cancelled,
        RunLifecycleState::CompletedPendingAck | RunLifecycleState::Completed => {
            RequestState::Completed
        }
        RunLifecycleState::Failed => RequestState::Failed,
    }
}

fn lifecycle_state_name(state: RunLifecycleState) -> &'static str {
    match state {
        RunLifecycleState::Accepted => "accepted",
        RunLifecycleState::Running => "running",
        RunLifecycleState::WaitingConfirmation => "waiting_confirmation",
        RunLifecycleState::RecoveryRequired => "recovery_required",
        RunLifecycleState::Cancelling => "cancelling",
        RunLifecycleState::Cancelled => "cancelled",
        RunLifecycleState::CompletedPendingAck => "completed_pending_ack",
        RunLifecycleState::Completed => "completed",
        RunLifecycleState::Failed => "failed",
    }
}

fn parse_lifecycle_state(value: &str) -> Result<RunLifecycleState, ClawError> {
    match value {
        "accepted" => Ok(RunLifecycleState::Accepted),
        "running" => Ok(RunLifecycleState::Running),
        "waiting_confirmation" => Ok(RunLifecycleState::WaitingConfirmation),
        "recovery_required" => Ok(RunLifecycleState::RecoveryRequired),
        "cancelling" => Ok(RunLifecycleState::Cancelling),
        "cancelled" => Ok(RunLifecycleState::Cancelled),
        "completed_pending_ack" => Ok(RunLifecycleState::CompletedPendingAck),
        "completed" => Ok(RunLifecycleState::Completed),
        "failed" => Ok(RunLifecycleState::Failed),
        other => Err(ClawError::Serialization(format!(
            "unknown runtime lifecycle state '{other}'"
        ))),
    }
}

/// Every `ecc_cycles` column, in bind order. All five readers share this so a
/// new column cannot be silently dropped by one call site.
const ECC_CYCLE_COLUMNS: &str = "namespace, cycle_id, run_id, request_id, snapshot_fingerprint, stage, score, signals, corrections, candidate_reference, audit_reference, review_status, observed_at, corrected_at, verified_at, closed_at, updated_at, verdict, verdict_source, verdict_provenance";

async fn upsert_ecc_cycle_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    namespace: &str,
    cycle: &EccCycleProjection,
) -> Result<(), ClawError> {
    let signals = serde_json::to_string(&cycle.signals)
        .map_err(|e| ClawError::Serialization(e.to_string()))?;
    let corrections = serde_json::to_string(&cycle.corrections)
        .map_err(|e| ClawError::Serialization(e.to_string()))?;
    sqlx::query(&format!(
        "INSERT INTO ecc_cycles ({ECC_CYCLE_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(namespace, run_id, request_id) DO UPDATE SET cycle_id = excluded.cycle_id, snapshot_fingerprint = excluded.snapshot_fingerprint, stage = excluded.stage, score = excluded.score, signals = excluded.signals, corrections = excluded.corrections, candidate_reference = COALESCE(excluded.candidate_reference, ecc_cycles.candidate_reference), audit_reference = COALESCE(excluded.audit_reference, ecc_cycles.audit_reference), review_status = CASE WHEN ecc_cycles.review_status IN ('approved', 'rejected') THEN ecc_cycles.review_status ELSE excluded.review_status END, observed_at = ecc_cycles.observed_at, corrected_at = excluded.corrected_at, verified_at = excluded.verified_at, closed_at = excluded.closed_at, updated_at = excluded.updated_at, verdict = COALESCE(excluded.verdict, ecc_cycles.verdict), verdict_source = COALESCE(excluded.verdict_source, ecc_cycles.verdict_source), verdict_provenance = COALESCE(excluded.verdict_provenance, ecc_cycles.verdict_provenance)"
    ))
    .bind(namespace)
    .bind(&cycle.cycle_id)
    .bind(&cycle.run_id)
    .bind(&cycle.request_id)
    .bind(&cycle.snapshot_fingerprint)
    .bind(ecc_stage_name(cycle.stage))
    .bind(i64::from(cycle.score))
    .bind(signals)
    .bind(corrections)
    .bind(&cycle.candidate_reference)
    .bind(&cycle.audit_reference)
    .bind(ecc_review_status_name(cycle.review_status))
    .bind(&cycle.observed_at)
    .bind(&cycle.corrected_at)
    .bind(&cycle.verified_at)
    .bind(&cycle.closed_at)
    .bind(&cycle.updated_at)
    .bind(&cycle.verdict)
    .bind(&cycle.verdict_source)
    .bind(&cycle.verdict_provenance)
    .execute(&mut **tx)
    .await
    .map_err(|e| ClawError::Database(e.to_string()))?;
    Ok(())
}

/// Projection columns shared by every `ecc_cycles` reader.
const ECC_CYCLE_SELECT: &str = "cycle_id, run_id, request_id, snapshot_fingerprint, stage, score, signals, corrections, candidate_reference, audit_reference, review_status, observed_at, corrected_at, verified_at, closed_at, updated_at, verdict, verdict_source, verdict_provenance";

fn ecc_cycle_from_row(row: EccCycleRow) -> Result<EccCycleProjection, ClawError> {
    let score = u8::try_from(row.score)
        .map_err(|_| ClawError::Serialization("ECC score is outside u8 range".to_string()))?;
    let signals = serde_json::from_str::<Vec<EccSignal>>(&row.signals)
        .map_err(|e| ClawError::Serialization(e.to_string()))?;
    let corrections = serde_json::from_str::<Vec<EccCorrection>>(&row.corrections)
        .map_err(|e| ClawError::Serialization(e.to_string()))?;
    let stage = match row.stage.as_str() {
        "observed" => EccStage::Observed,
        "corrected" => EccStage::Corrected,
        "verified" => EccStage::Verified,
        "closed" => EccStage::Closed,
        "escalated" => EccStage::Escalated,
        other => {
            return Err(ClawError::Serialization(format!(
                "unknown ECC stage '{other}'"
            )));
        }
    };
    let review_status = match row.review_status.as_str() {
        "not_required" => EccReviewStatus::NotRequired,
        "pending" => EccReviewStatus::Pending,
        "approved" => EccReviewStatus::Approved,
        "rejected" => EccReviewStatus::Rejected,
        other => {
            return Err(ClawError::Serialization(format!(
                "unknown ECC review status '{other}'"
            )));
        }
    };
    Ok(EccCycleProjection {
        cycle_id: row.cycle_id,
        run_id: row.run_id,
        request_id: row.request_id,
        snapshot_fingerprint: row.snapshot_fingerprint,
        stage,
        score,
        signals,
        corrections,
        candidate_reference: row.candidate_reference,
        audit_reference: row.audit_reference,
        review_status,
        observed_at: row.observed_at,
        corrected_at: row.corrected_at,
        verified_at: row.verified_at,
        closed_at: row.closed_at,
        updated_at: row.updated_at,
        verdict: row.verdict,
        verdict_source: row.verdict_source,
        verdict_provenance: row.verdict_provenance,
    })
}

fn ecc_stage_name(stage: EccStage) -> &'static str {
    match stage {
        EccStage::Observed => "observed",
        EccStage::Corrected => "corrected",
        EccStage::Verified => "verified",
        EccStage::Closed => "closed",
        EccStage::Escalated => "escalated",
    }
}

fn ecc_review_status_name(status: EccReviewStatus) -> &'static str {
    match status {
        EccReviewStatus::NotRequired => "not_required",
        EccReviewStatus::Pending => "pending",
        EccReviewStatus::Approved => "approved",
        EccReviewStatus::Rejected => "rejected",
    }
}

fn governance_domain_name(domain: GovernanceDomain) -> &'static str {
    match domain {
        GovernanceDomain::Prompt => "prompt",
        GovernanceDomain::Model => "model",
        GovernanceDomain::Permission => "permission",
        GovernanceDomain::Plugin => "plugin",
        GovernanceDomain::Source => "source",
        GovernanceDomain::WorkspaceRule => "workspace_rule",
    }
}

fn governance_domain_parse(value: &str) -> Result<GovernanceDomain, ClawError> {
    match value {
        "prompt" => Ok(GovernanceDomain::Prompt),
        "model" => Ok(GovernanceDomain::Model),
        "permission" => Ok(GovernanceDomain::Permission),
        "plugin" => Ok(GovernanceDomain::Plugin),
        "source" => Ok(GovernanceDomain::Source),
        "workspace_rule" => Ok(GovernanceDomain::WorkspaceRule),
        other => Err(ClawError::Serialization(format!(
            "unknown governance domain '{other}'"
        ))),
    }
}

fn governance_status_name(status: GovernanceStatus) -> &'static str {
    match status {
        GovernanceStatus::Proposed => "proposed",
        GovernanceStatus::Approved => "approved",
        GovernanceStatus::Rejected => "rejected",
        GovernanceStatus::Applied => "applied",
        GovernanceStatus::Stale => "stale",
    }
}

fn governance_status_parse(value: &str) -> Result<GovernanceStatus, ClawError> {
    match value {
        "proposed" => Ok(GovernanceStatus::Proposed),
        "approved" => Ok(GovernanceStatus::Approved),
        "rejected" => Ok(GovernanceStatus::Rejected),
        "applied" => Ok(GovernanceStatus::Applied),
        "stale" => Ok(GovernanceStatus::Stale),
        other => Err(ClawError::Serialization(format!(
            "unknown governance status '{other}'"
        ))),
    }
}

fn governance_proposal_from_row(
    row: GovernanceProposalRow,
) -> Result<GovernanceProposal, ClawError> {
    Ok(GovernanceProposal {
        proposal_id: row.proposal_id,
        domain: governance_domain_parse(&row.domain)?,
        target: row.target,
        summary: row.summary,
        before_fingerprint: row.before_fingerprint,
        after_fingerprint: row.after_fingerprint,
        requested_by: row.requested_by,
        status: governance_status_parse(&row.status)?,
        reviewer_id: row.reviewer_id,
        audit_reference: row.audit_reference,
        created_at: row.created_at,
        decided_at: row.decided_at,
        applied_at: row.applied_at,
    })
}

fn parse_agent_tool_profile(serialized: &str) -> AgentToolProfile {
    match serde_json::from_str(serialized) {
        Ok(profile) => profile,
        Err(error) => {
            tracing::warn!(%error, "invalid persisted agent tool profile; disabling all tools");
            let mut profile = AgentToolProfile::all();
            profile.id = "persisted-invalid".to_string();
            profile.enabled_tools = Some(Default::default());
            profile
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::{Role, ecc_verdict, ecc_verdict_source};
    use std::sync::Arc;

    /// Helper to create an in-memory SessionManager for tests
    async fn test_manager() -> SessionManager {
        SessionManager::new("sqlite::memory:")
            .await
            .expect("failed to create in-memory session manager")
    }

    #[tokio::test]
    async fn lifecycle_write_faults_abort_before_sql_and_are_bounded() {
        let manager = Arc::new(test_manager().await);
        let identity = RequestIdentity {
            namespace: "runtime",
            thread_id: "fault-thread",
            request_id: "fault-request",
            trace_id: "fault-trace",
            snapshot_fingerprint: "sha256:fault",
        };
        manager
            .begin_request(identity, "fault injection")
            .await
            .expect("request should be claimed before injecting a write fault");

        let faults = manager.test_lifecycle_write_faults();
        faults
            .arm(&[LifecycleWriteFault::BlockBeforeSql])
            .expect("one fault step should be accepted");
        let writer = Arc::clone(&manager);
        let update = tokio::spawn(async move {
            writer
                .update_request_lifecycle(RequestLifecycleUpdate {
                    namespace: "runtime",
                    thread_id: "fault-thread",
                    request_id: "fault-request",
                    lifecycle_state: RunLifecycleState::Running,
                    sequence: 1,
                    messages: &[],
                    ack_required: false,
                    recovery_action: None,
                })
                .await
        });
        faults.wait_until_blocked().await;
        update.abort();
        assert!(
            update
                .await
                .expect_err("the injected write should be aborted")
                .is_cancelled()
        );
        faults.release();
        faults.clear();

        let unchanged = manager
            .get_request("runtime", "fault-thread", "fault-request")
            .await
            .expect("request should remain queryable")
            .expect("request should remain durable");
        assert_eq!(unchanged.lifecycle_state, RunLifecycleState::Accepted);
        assert_eq!(unchanged.last_sequence, 0);

        faults
            .arm(&[
                LifecycleWriteFault::FailBeforeSql,
                LifecycleWriteFault::FailBeforeSql,
                LifecycleWriteFault::FailBeforeSql,
                LifecycleWriteFault::FailBeforeSql,
            ])
            .expect("the fixed four-step script should be accepted");
        let error = manager
            .update_request_lifecycle(RequestLifecycleUpdate {
                namespace: "runtime",
                thread_id: "fault-thread",
                request_id: "fault-request",
                lifecycle_state: RunLifecycleState::Running,
                sequence: 1,
                messages: &[],
                ack_required: false,
                recovery_action: None,
            })
            .await
            .expect_err("the injected failure should reach the caller");
        assert!(matches!(
            error,
            ClawError::Database(message) if message.contains("test-injected lifecycle write failure")
        ));
        faults.clear();
        assert!(
            faults
                .arm(&[LifecycleWriteFault::FailBeforeSql; 5])
                .is_err()
        );
    }

    fn sample_message(content: &str) -> Message {
        Message {
            role: Role::User,
            content: content.to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    #[tokio::test]
    async fn test_create_session() {
        let mgr = test_manager().await;
        let session = mgr.create("test session").await.unwrap();

        assert!(!session.id.is_empty());
        assert_eq!(session.name, "test session");
        assert!(session.messages.is_empty());
        assert!(!session.created_at.is_empty());
        assert!(!session.updated_at.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_session_writes_are_serialized() {
        let manager = Arc::new(test_manager().await);
        let mut tasks = Vec::new();
        for index in 0..32 {
            let manager = Arc::clone(&manager);
            tasks.push(tokio::spawn(async move {
                manager.create(&format!("concurrent-{index}")).await
            }));
        }

        for task in tasks {
            task.await
                .expect("session writer task should not panic")
                .expect("concurrent session write should succeed");
        }
        assert_eq!(manager.count().await.unwrap(), 32);
        manager.close().await;
    }

    #[tokio::test]
    async fn test_list_empty() {
        let mgr = test_manager().await;
        let sessions = mgr.list().await.unwrap();
        assert!(sessions.is_empty());
    }

    #[tokio::test]
    async fn test_list_multiple() {
        let mgr = test_manager().await;
        mgr.create("session 1").await.unwrap();
        mgr.create("session 2").await.unwrap();
        mgr.create("session 3").await.unwrap();

        let sessions = mgr.list().await.unwrap();
        assert_eq!(sessions.len(), 3);
        // Verify all names are present
        let names: Vec<&str> = sessions.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"session 1"));
        assert!(names.contains(&"session 2"));
        assert!(names.contains(&"session 3"));
    }

    #[tokio::test]
    async fn test_get_existing() {
        let mgr = test_manager().await;
        let created = mgr.create("my session").await.unwrap();

        let fetched = mgr.get(&created.id).await.unwrap();
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.name, "my session");
    }

    #[tokio::test]
    async fn test_get_nonexistent() {
        let mgr = test_manager().await;
        let result = mgr.get("nonexistent-id").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_update_name() {
        let mgr = test_manager().await;
        let session = mgr.create("old name").await.unwrap();

        mgr.update_name(&session.id, "new name").await.unwrap();

        let updated = mgr.get(&session.id).await.unwrap().unwrap();
        assert_eq!(updated.name, "new name");
    }

    #[tokio::test]
    async fn test_update_name_nonexistent() {
        let mgr = test_manager().await;
        let result = mgr.update_name("nonexistent", "new name").await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ClawError::NotFound(id) => assert_eq!(id, "nonexistent"),
            _ => panic!("Expected NotFound error"),
        }
    }

    #[tokio::test]
    async fn test_save_messages() {
        let mgr = test_manager().await;
        let session = mgr.create("chat").await.unwrap();

        let messages = vec![
            sample_message("hello"),
            Message {
                role: Role::Assistant,
                content: "hi there".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        mgr.save_messages(&session.id, &messages).await.unwrap();

        let fetched = mgr.get(&session.id).await.unwrap().unwrap();
        assert_eq!(fetched.messages.len(), 2);
        assert_eq!(fetched.messages[0].content, "hello");
        assert_eq!(fetched.messages[1].content, "hi there");
        assert_eq!(fetched.messages[1].role, Role::Assistant);
    }

    #[tokio::test]
    async fn test_save_messages_nonexistent() {
        let mgr = test_manager().await;
        let result = mgr
            .save_messages("nonexistent", &[sample_message("x")])
            .await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ClawError::NotFound(id) => assert_eq!(id, "nonexistent"),
            _ => panic!("Expected NotFound error"),
        }
    }

    #[tokio::test]
    async fn test_save_messages_replaces_old() {
        let mgr = test_manager().await;
        let session = mgr.create("chat").await.unwrap();

        // Save initial messages
        mgr.save_messages(&session.id, &[sample_message("first")])
            .await
            .unwrap();
        let s = mgr.get(&session.id).await.unwrap().unwrap();
        assert_eq!(s.messages.len(), 1);
        assert_eq!(s.messages[0].content, "first");

        // Replace with new messages
        mgr.save_messages(
            &session.id,
            &[sample_message("second"), sample_message("third")],
        )
        .await
        .unwrap();
        let s = mgr.get(&session.id).await.unwrap().unwrap();
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[0].content, "second");
        assert_eq!(s.messages[1].content, "third");
    }

    #[tokio::test]
    async fn test_delete_existing() {
        let mgr = test_manager().await;
        let session = mgr.create("to delete").await.unwrap();

        mgr.delete(&session.id).await.unwrap();

        let result = mgr.get(&session.id).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_delete_nonexistent() {
        let mgr = test_manager().await;
        let result = mgr.delete("nonexistent").await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ClawError::NotFound(id) => assert_eq!(id, "nonexistent"),
            _ => panic!("Expected NotFound error"),
        }
    }

    #[tokio::test]
    async fn test_count() {
        let mgr = test_manager().await;
        assert_eq!(mgr.count().await.unwrap(), 0);

        mgr.create("a").await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 1);

        mgr.create("b").await.unwrap();
        mgr.create("c").await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 3);

        let sessions = mgr.list().await.unwrap();
        mgr.delete(&sessions[0].id).await.unwrap();
        assert_eq!(mgr.count().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn test_list_with_messages_shows_count() {
        let mgr = test_manager().await;
        let session = mgr.create("chatty").await.unwrap();

        let messages = vec![
            sample_message("msg1"),
            sample_message("msg2"),
            sample_message("msg3"),
        ];
        mgr.save_messages(&session.id, &messages).await.unwrap();

        let summaries = mgr.list().await.unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].message_count, 3);
    }

    #[tokio::test]
    async fn test_list_ordered_by_updated_at() {
        let mgr = test_manager().await;
        let s1 = mgr.create("first").await.unwrap();
        // Small delay to ensure different timestamps
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let s2 = mgr.create("second").await.unwrap();

        let summaries = mgr.list().await.unwrap();
        assert_eq!(summaries.len(), 2);
        // Most recently updated should be first
        assert_eq!(summaries[0].id, s2.id);
        assert_eq!(summaries[1].id, s1.id);
    }

    #[tokio::test]
    async fn test_update_name_changes_updated_at() {
        let mgr = test_manager().await;
        let session = mgr.create("test").await.unwrap();
        let original_updated = session.updated_at.clone();

        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        mgr.update_name(&session.id, "renamed").await.unwrap();

        let updated = mgr.get(&session.id).await.unwrap().unwrap();
        assert_ne!(updated.updated_at, original_updated);
    }

    #[tokio::test]
    async fn test_save_messages_changes_updated_at() {
        let mgr = test_manager().await;
        let session = mgr.create("test").await.unwrap();
        let original_updated = session.updated_at.clone();

        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        mgr.save_messages(&session.id, &[sample_message("new")])
            .await
            .unwrap();

        let updated = mgr.get(&session.id).await.unwrap().unwrap();
        assert_ne!(updated.updated_at, original_updated);
    }

    #[tokio::test]
    async fn test_full_crud_lifecycle() {
        let mgr = test_manager().await;

        // Create
        let session = mgr.create("lifecycle test").await.unwrap();
        let id = session.id.clone();

        // Read
        let fetched = mgr.get(&id).await.unwrap().unwrap();
        assert_eq!(fetched.name, "lifecycle test");
        assert!(fetched.messages.is_empty());

        // Update name
        mgr.update_name(&id, "updated lifecycle").await.unwrap();
        let updated = mgr.get(&id).await.unwrap().unwrap();
        assert_eq!(updated.name, "updated lifecycle");

        // Save messages
        let messages = vec![
            sample_message("user message"),
            Message {
                role: Role::Assistant,
                content: "assistant reply".to_string(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];
        mgr.save_messages(&id, &messages).await.unwrap();
        let with_msgs = mgr.get(&id).await.unwrap().unwrap();
        assert_eq!(with_msgs.messages.len(), 2);

        // List
        let all = mgr.list().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "updated lifecycle");
        assert_eq!(all[0].message_count, 2);

        // Delete
        mgr.delete(&id).await.unwrap();
        assert!(mgr.get(&id).await.unwrap().is_none());
        assert_eq!(mgr.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn test_multiple_sessions_independent() {
        let mgr = test_manager().await;

        let s1 = mgr.create("session A").await.unwrap();
        let s2 = mgr.create("session B").await.unwrap();

        // Add messages to s1 only
        mgr.save_messages(&s1.id, &[sample_message("A's message")])
            .await
            .unwrap();

        // s2 should still have no messages
        let fetched_s2 = mgr.get(&s2.id).await.unwrap().unwrap();
        assert!(fetched_s2.messages.is_empty());

        // s1 should have messages
        let fetched_s1 = mgr.get(&s1.id).await.unwrap().unwrap();
        assert_eq!(fetched_s1.messages.len(), 1);

        // Deleting s1 should not affect s2
        mgr.delete(&s1.id).await.unwrap();
        assert!(mgr.get(&s2.id).await.unwrap().is_some());
        assert_eq!(mgr.count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn test_metadata_is_durable_and_archive_is_non_destructive() {
        let mgr = test_manager().await;
        let session = mgr.create("metadata").await.unwrap();

        assert!(mgr.toggle_pin(&session.id).await.unwrap());
        assert_eq!(
            mgr.add_tag(&session.id, "important").await.unwrap(),
            vec!["important".to_string()]
        );
        let updated = mgr.get(&session.id).await.unwrap().unwrap();
        assert!(updated.pinned);
        assert_eq!(updated.tags, vec!["important".to_string()]);

        mgr.save_messages(&session.id, &[sample_message("retain me")])
            .await
            .unwrap();
        mgr.archive(&session.id).await.unwrap();
        assert!(mgr.list().await.unwrap().is_empty());
        let archived = mgr.get(&session.id).await.unwrap().unwrap();
        assert!(archived.archived);
        assert_eq!(archived.messages[0].content, "retain me");
    }

    #[tokio::test]
    async fn governance_proposal_requires_review_and_fingerprint_match() {
        let mgr = test_manager().await;
        let proposal = GovernanceProposal {
            proposal_id: "gov:test-model".to_string(),
            domain: GovernanceDomain::Model,
            target: "config.agent.model".to_string(),
            summary: "test model change".to_string(),
            before_fingerprint: "sha256:before".to_string(),
            after_fingerprint: "sha256:after".to_string(),
            requested_by: "test-agent".to_string(),
            status: GovernanceStatus::Proposed,
            reviewer_id: None,
            audit_reference: None,
            created_at: chrono::Utc::now().to_rfc3339(),
            decided_at: None,
            applied_at: None,
        };
        let created = mgr
            .create_governance_proposal("runtime", &proposal)
            .await
            .unwrap();
        assert_eq!(created.status, GovernanceStatus::Proposed);

        let approved = mgr
            .review_governance_proposal(
                "runtime",
                &proposal.proposal_id,
                GovernanceDecision::Approve,
                "operator",
            )
            .await
            .unwrap();
        assert_eq!(approved.status, GovernanceStatus::Approved);
        assert_eq!(approved.reviewer_id.as_deref(), Some("operator"));

        let stale = mgr
            .mark_governance_applied("runtime", &proposal.proposal_id, "sha256:wrong")
            .await;
        assert!(matches!(stale, Err(ClawError::GovernanceStale { .. })));

        let applied = mgr
            .mark_governance_applied("runtime", &proposal.proposal_id, "sha256:after")
            .await
            .unwrap();
        assert_eq!(applied.status, GovernanceStatus::Applied);
        assert_eq!(
            applied.audit_reference.as_deref(),
            Some("governance-apply:gov:test-model")
        );

        let conflict = mgr
            .review_governance_proposal(
                "runtime",
                &proposal.proposal_id,
                GovernanceDecision::Reject,
                "operator",
            )
            .await;
        assert!(matches!(
            conflict,
            Err(ClawError::IdempotencyConflict { .. })
        ));
    }

    #[tokio::test]
    async fn agent_tool_profile_survives_session_store_reload() {
        let mgr = test_manager().await;
        mgr.ensure_agent("agent-profile", "Profile Agent", "model")
            .await
            .unwrap();
        let mut profile = AgentToolProfile::all();
        profile.enabled_tools = Some(std::iter::once("file".to_string()).collect());
        mgr.update_agent_tool_profile("agent-profile", &profile)
            .await
            .unwrap();

        let restored = mgr.get_agent("agent-profile").await.unwrap().unwrap();
        assert_eq!(restored.tool_profile, profile);
    }

    #[tokio::test]
    async fn request_ledger_replays_without_provider_and_rejects_collision() {
        let mgr = test_manager().await;
        let created = mgr
            .begin_request(
                RequestIdentity {
                    namespace: "gui",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace",
                    snapshot_fingerprint: "sha256:old",
                },
                "hello",
            )
            .await
            .unwrap();
        assert!(matches!(created, RequestStart::Created(_)));

        let existing = mgr
            .begin_request(
                RequestIdentity {
                    namespace: "gui",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace-2",
                    snapshot_fingerprint: "sha256:new",
                },
                "hello",
            )
            .await
            .unwrap();
        assert!(matches!(existing, RequestStart::Existing(_)));

        let collision = mgr
            .begin_request(
                RequestIdentity {
                    namespace: "gui",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace",
                    snapshot_fingerprint: "sha256:old",
                },
                "different",
            )
            .await;
        assert!(matches!(
            collision,
            Err(ClawError::IdempotencyConflict { .. })
        ));
    }

    #[tokio::test]
    async fn acknowledged_request_is_compacted_without_losing_replay_identity() {
        let mgr = test_manager().await;
        let identity = || RequestIdentity {
            namespace: "runtime",
            thread_id: "compact-thread",
            request_id: "compact-request",
            trace_id: "compact-trace",
            snapshot_fingerprint: "sha256:compact",
        };
        mgr.begin_request(identity(), "a large request payload")
            .await
            .unwrap();
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "compact-thread",
            request_id: "compact-request",
            lifecycle_state: RunLifecycleState::CompletedPendingAck,
            sequence: 1,
            messages: &[sample_message("large response")],
            ack_required: true,
            recovery_action: None,
        })
        .await
        .unwrap();
        mgr.delete_runtime_event_details("runtime", "compact-thread", "compact-request")
            .await
            .unwrap();

        let first_ack = mgr
            .get_request("runtime", "compact-thread", "compact-request")
            .await
            .unwrap()
            .expect("request tombstone must remain after the first ACK");
        assert_eq!(
            first_ack.lifecycle_state,
            RunLifecycleState::CompletedPendingAck
        );
        assert_eq!(first_ack.last_sequence, 1);
        assert!(first_ack.ack_required);

        // The facade may receive the same ACK again after its in-memory run
        // control has been removed. Replaying the terminal projection and
        // compacting presentation details must leave the tombstone identity
        // unchanged so the original request can still be replayed.
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "compact-thread",
            request_id: "compact-request",
            lifecycle_state: RunLifecycleState::Completed,
            sequence: first_ack.last_sequence,
            messages: &[],
            ack_required: false,
            recovery_action: None,
        })
        .await
        .unwrap();
        mgr.delete_runtime_event_details("runtime", "compact-thread", "compact-request")
            .await
            .unwrap();

        let second_ack = mgr
            .get_request("runtime", "compact-thread", "compact-request")
            .await
            .unwrap()
            .expect("request tombstone must remain after the repeated ACK");
        assert_eq!(second_ack.user_message, first_ack.user_message);
        assert_eq!(second_ack.input_parts, first_ack.input_parts);
        assert_eq!(second_ack.trace_id, first_ack.trace_id);
        assert_eq!(
            second_ack.snapshot_fingerprint,
            first_ack.snapshot_fingerprint
        );
        assert_eq!(second_ack.run_id, first_ack.run_id);
        assert_eq!(second_ack.lifecycle_state, RunLifecycleState::Completed);
        assert_eq!(second_ack.last_sequence, first_ack.last_sequence);
        assert!(!second_ack.ack_required);

        let replay = mgr
            .begin_request(identity(), "a large request payload")
            .await;
        let RequestStart::Existing(record) = replay.unwrap() else {
            panic!("acknowledged request must remain replayable");
        };
        assert!(record.user_message.starts_with(ACK_TOMBSTONE_PREFIX));
        assert!(record.input_parts.is_empty());
        assert!(record.messages.is_empty());
        assert_eq!(record.tool_profile, AgentToolProfile::all());

        let collision = mgr.begin_request(identity(), "different payload").await;
        assert!(matches!(
            collision,
            Err(ClawError::IdempotencyConflict { .. })
        ));
    }

    #[tokio::test]
    async fn user_text_cannot_collide_with_ack_tombstone_encoding() {
        let mgr = test_manager().await;
        let original = format!("{ACK_TOMBSTONE_PREFIX}{}", "a".repeat(64));
        let identity = || RequestIdentity {
            namespace: "runtime",
            thread_id: "tombstone-collision-thread",
            request_id: "tombstone-collision-request",
            trace_id: "tombstone-collision-trace",
            snapshot_fingerprint: "sha256:tombstone-collision",
        };
        mgr.begin_request(identity(), &original).await.unwrap();
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "tombstone-collision-thread",
            request_id: "tombstone-collision-request",
            lifecycle_state: RunLifecycleState::Completed,
            sequence: 1,
            messages: &[],
            ack_required: false,
            recovery_action: None,
        })
        .await
        .unwrap();
        mgr.delete_runtime_event_details(
            "runtime",
            "tombstone-collision-thread",
            "tombstone-collision-request",
        )
        .await
        .unwrap();

        let stored = mgr
            .get_request(
                "runtime",
                "tombstone-collision-thread",
                "tombstone-collision-request",
            )
            .await
            .unwrap()
            .expect("compacted request must remain present");
        assert_ne!(stored.user_message, original);
        assert!(acknowledged_payload_digest(&stored.user_message).is_some());
        assert!(matches!(
            mgr.begin_request(identity(), &original).await.unwrap(),
            RequestStart::Existing(_)
        ));
        assert!(matches!(
            mgr.begin_request(identity(), "different payload").await,
            Err(ClawError::IdempotencyConflict { .. })
        ));
    }

    #[tokio::test]
    async fn bounded_claim_replays_before_outstanding_capacity() {
        let mgr = test_manager().await;
        let identity = || RequestIdentity {
            namespace: "runtime",
            thread_id: "capacity-thread",
            request_id: "capacity-request",
            trace_id: "capacity-trace",
            snapshot_fingerprint: "sha256:capacity",
        };
        mgr.begin_request_with_agent_and_profile_and_input_bounded(
            identity(),
            "hello",
            "default-agent",
            "run-capacity",
            &AgentToolProfile::all(),
            &[],
            Some(1),
        )
        .await
        .unwrap();
        let replay = mgr
            .begin_request_with_agent_and_profile_and_input_bounded(
                identity(),
                "hello",
                "default-agent",
                "run-capacity-replay",
                &AgentToolProfile::all(),
                &[],
                Some(1),
            )
            .await
            .unwrap();
        assert!(matches!(replay, RequestStart::Existing(_)));
    }

    #[tokio::test]
    async fn request_ledger_persists_terminal_messages() {
        let mgr = test_manager().await;
        mgr.begin_request(
            RequestIdentity {
                namespace: "tui",
                thread_id: "thread",
                request_id: "request",
                trace_id: "trace",
                snapshot_fingerprint: "sha256:x",
            },
            "hello",
        )
        .await
        .unwrap();
        let messages = vec![sample_message("final")];
        let record = mgr
            .update_request(
                "tui",
                "thread",
                "request",
                RequestState::Completed,
                &messages,
            )
            .await
            .unwrap();
        assert_eq!(record.state, RequestState::Completed);
        assert_eq!(record.messages, messages);
    }

    #[tokio::test]
    async fn request_ledger_preserves_the_exact_tool_profile() {
        let mgr = test_manager().await;
        let mut profile = crate::AgentToolProfile::all();
        profile.id = "read-only".to_string();
        profile.disabled_tools.insert("shell".to_string());
        mgr.begin_request_with_agent_and_profile(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread",
                request_id: "profile-request",
                trace_id: "trace-profile",
                snapshot_fingerprint: "sha256:profile",
            },
            "hello",
            "default-agent",
            "agent:trace-profile",
            &profile,
        )
        .await
        .unwrap();

        let stored = mgr
            .get_request("runtime", "thread", "profile-request")
            .await
            .unwrap()
            .expect("request is durable");
        assert_eq!(stored.tool_profile, profile);
    }

    #[tokio::test]
    async fn request_ledger_rejects_same_key_with_different_multimodal_input() {
        let mgr = test_manager().await;
        let identity = RequestIdentity {
            namespace: "runtime",
            thread_id: "thread-media",
            request_id: "request-media",
            trace_id: "trace-media",
            snapshot_fingerprint: "sha256:media",
        };
        let parts = vec![ContentPart::ImageBase64 {
            media_type: "image/png".into(),
            data: "aGVsbG8=".into(),
            detail: None,
        }];
        let start = mgr
            .begin_request_with_agent_and_profile_and_input(
                identity,
                "describe",
                "default-agent",
                "run-media",
                &crate::AgentToolProfile::all(),
                &parts,
            )
            .await
            .unwrap();
        assert!(matches!(start, RequestStart::Created(_)));

        let replay = mgr
            .begin_request_with_agent_and_profile_and_input(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread-media",
                    request_id: "request-media",
                    trace_id: "trace-media-retry",
                    snapshot_fingerprint: "sha256:media",
                },
                "describe",
                "default-agent",
                "run-media-retry",
                &crate::AgentToolProfile::all(),
                &parts,
            )
            .await
            .unwrap();
        assert!(matches!(replay, RequestStart::Existing(_)));

        let different = vec![ContentPart::ImageBase64 {
            media_type: "image/jpeg".into(),
            data: "aGVsbG8=".into(),
            detail: None,
        }];
        let collision = mgr
            .begin_request_with_agent_and_profile_and_input(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread-media",
                    request_id: "request-media",
                    trace_id: "trace-media-collision",
                    snapshot_fingerprint: "sha256:media",
                },
                "describe",
                "default-agent",
                "run-media-retry-2",
                &crate::AgentToolProfile::all(),
                &different,
            )
            .await;
        assert!(matches!(
            collision,
            Err(ClawError::IdempotencyConflict { .. })
        ));
    }

    #[tokio::test]
    async fn agent_binding_and_runtime_events_are_durable_and_ordered() {
        let mgr = test_manager().await;
        let agent = mgr
            .ensure_agent("agent-a", "Agent A", "model-a")
            .await
            .unwrap();
        assert_eq!(agent.status, "running");
        mgr.create("thread").await.unwrap();
        let start = mgr
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace",
                    snapshot_fingerprint: "sha256:x",
                },
                "hello",
                "agent-a",
                "agent:trace",
            )
            .await
            .unwrap();
        let record = match start {
            RequestStart::Created(record) => record,
            RequestStart::Existing(_) => panic!("request unexpectedly existed"),
        };
        assert_eq!(record.agent_id, "agent-a");
        let event = RuntimeEvent {
            thread_id: "thread".to_string(),
            request_id: "request".to_string(),
            trace_id: "trace".to_string(),
            run_id: Some("agent:trace".to_string()),
            agent_id: Some("agent-a".to_string()),
            sequence: 1,
            snapshot_fingerprint: "sha256:x".to_string(),
            state: RunLifecycleState::Running,
            kind: claw_api::RuntimeEventKind::Accepted,
        };
        mgr.append_runtime_event("runtime", &event).await.unwrap();
        mgr.append_runtime_event("runtime", &event).await.unwrap();
        let token = RuntimeEvent {
            kind: RuntimeEventKind::Token {
                content: "volatile".to_string(),
            },
            sequence: 2,
            ..event.clone()
        };
        mgr.append_runtime_event("runtime", &token).await.unwrap();
        let events = mgr
            .runtime_events_since("runtime", "thread", "request", 0)
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].sequence, 1);
    }

    #[tokio::test]
    async fn lifecycle_projection_rejects_stale_reopen_after_terminal_state() {
        let mgr = test_manager().await;
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-lifecycle",
                request_id: "request-lifecycle",
                trace_id: "trace-lifecycle",
                snapshot_fingerprint: "sha256:lifecycle",
            },
            "hello",
            "default-agent",
            "run-lifecycle",
        )
        .await
        .unwrap();

        let running_messages = [sample_message("running")];
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "thread-lifecycle",
            request_id: "request-lifecycle",
            lifecycle_state: RunLifecycleState::Running,
            sequence: 1,
            messages: &running_messages,
            ack_required: false,
            recovery_action: None,
        })
        .await
        .unwrap();

        let completed_messages = [sample_message("completed")];
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "thread-lifecycle",
            request_id: "request-lifecycle",
            lifecycle_state: RunLifecycleState::CompletedPendingAck,
            sequence: 2,
            messages: &completed_messages,
            ack_required: true,
            recovery_action: None,
        })
        .await
        .unwrap();

        let reopen = mgr
            .update_request_lifecycle(RequestLifecycleUpdate {
                namespace: "runtime",
                thread_id: "thread-lifecycle",
                request_id: "request-lifecycle",
                lifecycle_state: RunLifecycleState::Running,
                sequence: 3,
                messages: &completed_messages,
                ack_required: false,
                recovery_action: None,
            })
            .await;
        assert!(matches!(reopen, Err(ClawError::Execution(_))));

        let acknowledged = mgr
            .update_request_lifecycle(RequestLifecycleUpdate {
                namespace: "runtime",
                thread_id: "thread-lifecycle",
                request_id: "request-lifecycle",
                lifecycle_state: RunLifecycleState::Completed,
                sequence: 2,
                messages: &completed_messages,
                ack_required: false,
                recovery_action: None,
            })
            .await
            .unwrap();
        assert_eq!(acknowledged.lifecycle_state, RunLifecycleState::Completed);
        assert!(!acknowledged.ack_required);
    }

    fn sample_ecc_cycle(run_id: &str, candidate: bool) -> EccCycleProjection {
        EccCycleProjection {
            cycle_id: format!("ecc:{run_id}"),
            run_id: run_id.to_string(),
            request_id: "request-ecc".to_string(),
            snapshot_fingerprint: "sha256:ecc".to_string(),
            stage: if candidate {
                EccStage::Verified
            } else {
                EccStage::Escalated
            },
            score: if candidate { 92 } else { 40 },
            signals: if candidate {
                vec![EccSignal::ReflectionIssue]
            } else {
                vec![EccSignal::RecoveryRequired]
            },
            corrections: if candidate {
                vec![EccCorrection::ReviewLearningCandidate]
            } else {
                vec![EccCorrection::RequireHumanRecovery]
            },
            candidate_reference: candidate.then(|| "sha256:candidate".to_string()),
            audit_reference: Some(format!("ecc:{run_id}")),
            review_status: if candidate {
                EccReviewStatus::Pending
            } else {
                EccReviewStatus::NotRequired
            },
            observed_at: "2026-08-04T00:00:00Z".to_string(),
            corrected_at: Some("2026-08-04T00:00:01Z".to_string()),
            verified_at: candidate.then(|| "2026-08-04T00:00:02Z".to_string()),
            closed_at: None,
            updated_at: "2026-08-04T00:00:02Z".to_string(),
            verdict: candidate.then(|| ecc_verdict::ENV_SUCCESS.to_string()),
            verdict_source: candidate.then(|| ecc_verdict_source::TOOL_RETURN.to_string()),
            verdict_provenance: candidate.then(|| format!("[{}]", sample_ecc_evidence("call-1"))),
        }
    }

    fn sample_ecc_evidence(action_id: &str) -> String {
        serde_json::json!({
            "run_id": format!("agent:trace:tool:{action_id}"),
            "action_id": action_id,
            "tool_name": "robot_control",
            "ack_stage": "applied",
        })
        .to_string()
    }

    #[tokio::test]
    async fn ecc_upsert_is_idempotent_and_contains_no_raw_content() {
        let mgr = test_manager().await;
        let cycle = sample_ecc_cycle("run-ecc", true);
        mgr.upsert_ecc_cycle("runtime", &cycle).await.unwrap();
        mgr.upsert_ecc_cycle("runtime", &cycle).await.unwrap();

        let rows = mgr.list_ecc_cycles("runtime").await.unwrap();
        assert_eq!(rows, vec![cycle]);
        let raw: String = sqlx::query_scalar(
            "SELECT stage || signals || corrections || coalesce(candidate_reference, '') || coalesce(audit_reference, '') FROM ecc_cycles",
        )
        .fetch_one(&mgr.pool)
        .await
        .unwrap();
        assert!(!raw.contains("raw prompt"));
        assert!(!raw.contains("full response"));
    }

    #[tokio::test]
    async fn runtime_event_and_ecc_commit_exactly_once_before_replay() {
        let mgr = test_manager().await;
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-ecc",
                request_id: "request-ecc",
                trace_id: "trace-ecc",
                snapshot_fingerprint: "sha256:ecc",
            },
            "content is not stored in ECC",
            "default-agent",
            "run-ecc",
        )
        .await
        .unwrap();
        let cycle = sample_ecc_cycle("run-ecc", true);
        let event = RuntimeEvent {
            thread_id: "thread-ecc".to_string(),
            request_id: "request-ecc".to_string(),
            trace_id: "trace-ecc".to_string(),
            run_id: Some("run-ecc".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: "sha256:ecc".to_string(),
            state: RunLifecycleState::Running,
            kind: claw_api::RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle.clone()),
            },
        };
        mgr.persist_runtime_event(
            "runtime",
            RuntimeEventPersistence {
                event: &event,
                messages: &[],
                recovery_action: None,
                ack_required: false,
                ecc: Some(&cycle),
            },
        )
        .await
        .unwrap();
        // Replaying an already committed sequence is not a silent no-op: the
        // cursor guard refused the write, so the caller must learn that its
        // projection did not move instead of assuming it did.
        let replay = mgr
            .persist_runtime_event(
                "runtime",
                RuntimeEventPersistence {
                    event: &event,
                    messages: &[],
                    recovery_action: None,
                    ack_required: false,
                    ecc: Some(&cycle),
                },
            )
            .await;
        assert!(
            matches!(&replay, Err(ClawError::Execution(message)) if message.contains("stale runtime event")),
            "a replayed sequence must fail closed, got {replay:?}"
        );
        assert_eq!(
            mgr.runtime_events_since("runtime", "thread-ecc", "request-ecc", 0)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(mgr.list_ecc_cycles("runtime").await.unwrap().len(), 1);
        assert_eq!(
            mgr.get_request("runtime", "thread-ecc", "request-ecc")
                .await
                .unwrap()
                .unwrap()
                .last_sequence,
            1
        );
    }

    /// A3 regression: `persist_runtime_event` must not report success when the
    /// cursor guard silently rejected its projection write.
    ///
    /// `enter_event_recovery` advances `last_sequence` with the failed event's
    /// own sequence, so any later event at or below that cursor used to be
    /// dropped from SQLite while the caller still advanced its in-memory
    /// snapshot — two facts diverging with an unmarked gap in `runtime_events`.
    #[tokio::test]
    async fn runtime_event_persistence_rejects_a_cursor_the_ledger_already_passed() {
        let mgr = test_manager().await;
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-stale",
                request_id: "request-stale",
                trace_id: "trace-stale",
                snapshot_fingerprint: "sha256:stale",
            },
            "stale cursor",
            "default-agent",
            "run-stale",
        )
        .await
        .unwrap();

        // `enter_event_recovery` pushes the durable request straight to the
        // failed event's sequence, leaving the ledger ahead of the queue.
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "thread-stale",
            request_id: "request-stale",
            lifecycle_state: RunLifecycleState::RecoveryRequired,
            sequence: 3,
            messages: &[],
            ack_required: false,
            recovery_action: None,
        })
        .await
        .expect("recovery projection should be durable");

        for sequence in [1_u64, 3] {
            let event = RuntimeEvent {
                thread_id: "thread-stale".to_string(),
                request_id: "request-stale".to_string(),
                trace_id: "trace-stale".to_string(),
                run_id: Some("run-stale".to_string()),
                agent_id: Some("default-agent".to_string()),
                sequence,
                snapshot_fingerprint: "sha256:stale".to_string(),
                state: RunLifecycleState::Running,
                kind: claw_api::RuntimeEventKind::Accepted,
            };
            let result = mgr
                .persist_runtime_event(
                    "runtime",
                    RuntimeEventPersistence {
                        event: &event,
                        messages: &[],
                        recovery_action: None,
                        ack_required: false,
                        ecc: None,
                    },
                )
                .await;
            assert!(
                matches!(&result, Err(ClawError::Execution(message)) if message.contains("stale runtime event")),
                "sequence {sequence} must be refused as stale, got {result:?}"
            );
        }

        let record = mgr
            .get_request("runtime", "thread-stale", "request-stale")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.last_sequence, 3);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        assert!(
            mgr.runtime_events_since("runtime", "thread-stale", "request-stale", 0)
                .await
                .unwrap()
                .is_empty(),
            "a refused projection must not leave an unmarked event gap"
        );
    }

    #[tokio::test]
    async fn full_ecc_backlog_does_not_fail_runtime_event_persistence() {
        let mgr = test_manager().await;
        for index in 0..256 {
            let cycle = sample_ecc_cycle(&format!("run-ecc-full-{index}"), true);
            mgr.upsert_ecc_cycle("runtime", &cycle).await.unwrap();
        }

        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-ecc-overflow",
                request_id: "request-ecc-overflow",
                trace_id: "trace-ecc-overflow",
                snapshot_fingerprint: "sha256:ecc-overflow",
            },
            "lifecycle event remains durable",
            "default-agent",
            "run-ecc-overflow",
        )
        .await
        .unwrap();
        let cycle = sample_ecc_cycle("run-ecc-overflow", true);
        let event = RuntimeEvent {
            thread_id: "thread-ecc-overflow".to_string(),
            request_id: "request-ecc-overflow".to_string(),
            trace_id: "trace-ecc-overflow".to_string(),
            run_id: Some("run-ecc-overflow".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: "sha256:ecc-overflow".to_string(),
            state: RunLifecycleState::Running,
            kind: claw_api::RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle.clone()),
            },
        };
        mgr.persist_runtime_event(
            "runtime",
            RuntimeEventPersistence {
                event: &event,
                messages: &[],
                recovery_action: None,
                ack_required: false,
                ecc: Some(&cycle),
            },
        )
        .await
        .expect("ECC backlog saturation must not poison the runtime event");

        let pending: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM ecc_cycles WHERE namespace = 'runtime' AND review_status = 'pending' AND candidate_reference IS NOT NULL",
        )
        .fetch_one(&mgr.pool)
        .await
        .unwrap();
        assert_eq!(pending.0, 256);
        assert!(
            mgr.get_ecc_cycle("runtime", "run-ecc-overflow")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            mgr.runtime_events_since("runtime", "thread-ecc-overflow", "request-ecc-overflow", 0)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn ecc_review_and_restart_hydration_are_durable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.db");
        let mgr = SessionManager::open(&path).await.unwrap();
        let cycle = sample_ecc_cycle("run-review", true);
        mgr.upsert_ecc_cycle("runtime", &cycle).await.unwrap();
        mgr.close().await;

        let reopened = SessionManager::open(&path).await.unwrap();
        let hydrated = reopened
            .get_ecc_cycle("runtime", "run-review")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hydrated.review_status, EccReviewStatus::Pending);
        let approved = reopened
            .review_ecc_cycle("runtime", &hydrated.cycle_id, EccReviewDecision::Approve)
            .await
            .unwrap();
        assert_eq!(approved.review_status, EccReviewStatus::Approved);
        assert_eq!(
            reopened
                .review_ecc_cycle("runtime", &hydrated.cycle_id, EccReviewDecision::Approve)
                .await
                .unwrap()
                .review_status,
            EccReviewStatus::Approved
        );
        assert!(
            reopened
                .review_ecc_cycle("runtime", &hydrated.cycle_id, EccReviewDecision::Reject)
                .await
                .is_err()
        );
        reopened.close().await;
    }

    /// A cycle with no environment decision stores NULL, never a value. An
    /// unobservable side effect and a pure chat turn are indistinguishable in
    /// the ledger, which is the point: neither may read as success.
    #[tokio::test]
    async fn an_undecided_cycle_stores_a_null_verdict() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("verdict.db");
        let mgr = SessionManager::open(&path).await.unwrap();

        let mut unknown = sample_ecc_cycle("run-unknown", true);
        unknown.verdict = None;
        unknown.verdict_source = None;
        unknown.verdict_provenance = None;
        mgr.upsert_ecc_cycle("runtime", &unknown).await.unwrap();
        mgr.close().await;

        let reopened = SessionManager::open(&path).await.unwrap();
        let hydrated = reopened
            .get_ecc_cycle("runtime", "run-unknown")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hydrated.verdict, None);
        assert_eq!(hydrated.verdict_source, None);
        assert_eq!(hydrated.verdict_provenance, None);
        reopened.close().await;
    }

    /// Verdict and its provenance survive a restart with the exact action
    /// identity intact, so an approval can always be traced to its evidence.
    #[tokio::test]
    async fn environment_verdict_and_provenance_are_durable() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("provenance.db");
        let mgr = SessionManager::open(&path).await.unwrap();
        mgr.upsert_ecc_cycle("runtime", &sample_ecc_cycle("run-env", true))
            .await
            .unwrap();
        mgr.close().await;

        let reopened = SessionManager::open(&path).await.unwrap();
        let hydrated = reopened
            .get_ecc_cycle("runtime", "run-env")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            hydrated.verdict.as_deref(),
            Some(ecc_verdict::ENV_SUCCESS),
            "an environment-confirmed cycle keeps its verdict across restart"
        );
        assert_eq!(
            hydrated.verdict_source.as_deref(),
            Some(ecc_verdict_source::TOOL_RETURN)
        );
        let evidence: serde_json::Value =
            serde_json::from_str(&hydrated.verdict_provenance.unwrap()).unwrap();
        assert_eq!(evidence[0]["action_id"], "call-1");
        assert_eq!(evidence[0]["ack_stage"], "applied");
        reopened.close().await;
    }

    /// The publish gate: approving an unknown or failed verdict is refused, and
    /// the ledger must not move to `approved`. A human can still always reject.
    #[tokio::test]
    async fn ecc_approval_requires_an_environment_confirmed_verdict() {
        let mgr = test_manager().await;

        let mut unknown = sample_ecc_cycle("run-gate-unknown", true);
        unknown.verdict = None;
        unknown.verdict_source = None;
        unknown.verdict_provenance = None;
        mgr.upsert_ecc_cycle("runtime", &unknown).await.unwrap();

        let mut failed = sample_ecc_cycle("run-gate-failed", true);
        failed.verdict = Some(ecc_verdict::ENV_FAILURE.to_string());
        failed.verdict_source = Some(ecc_verdict_source::TOOL_RETURN.to_string());
        failed.verdict_provenance = None;
        mgr.upsert_ecc_cycle("runtime", &failed).await.unwrap();

        for (run_id, expected) in [
            ("run-gate-unknown", "NULL"),
            ("run-gate-failed", ecc_verdict::ENV_FAILURE),
        ] {
            let cycle_id = mgr
                .get_ecc_cycle("runtime", run_id)
                .await
                .unwrap()
                .unwrap()
                .cycle_id;
            let refused = mgr
                .review_ecc_cycle("runtime", &cycle_id, EccReviewDecision::Approve)
                .await;
            assert!(
                matches!(&refused, Err(ClawError::PermissionDenied(message))
                    if message.contains("environment-confirmed verdict")),
                "approving a {expected} verdict must be refused, got {refused:?}"
            );
            assert_eq!(
                mgr.get_ecc_cycle("runtime", run_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .review_status,
                EccReviewStatus::Pending,
                "a refused approval must leave the ledger pending, not approved"
            );
            // A human must always be able to reject.
            let rejected = mgr
                .review_ecc_cycle("runtime", &cycle_id, EccReviewDecision::Reject)
                .await
                .unwrap();
            assert_eq!(rejected.review_status, EccReviewStatus::Rejected);
        }
    }

    /// An operator adjudication is the only source of an `operator_*` verdict,
    /// and it is bound to one exact action. It is never derived automatically.
    #[tokio::test]
    async fn operator_adjudication_is_explicit_and_bound_to_one_action() {
        let mgr = test_manager().await;
        let mut undecided = sample_ecc_cycle("run-operator", true);
        undecided.verdict = None;
        undecided.verdict_source = None;
        undecided.verdict_provenance = None;
        mgr.upsert_ecc_cycle("runtime", &undecided).await.unwrap();
        let cycle_id = mgr
            .get_ecc_cycle("runtime", "run-operator")
            .await
            .unwrap()
            .unwrap()
            .cycle_id;

        let action = ActionSummary {
            run_id: "graph:run-9".to_string(),
            action_id: "action-9".to_string(),
            tool_name: "robot_control".to_string(),
            reason: "operator observed the arm complete the motion".to_string(),
        };
        let adjudicated = mgr
            .adjudicate_ecc_cycle("runtime", &cycle_id, &action, true)
            .await
            .unwrap();
        assert_eq!(
            adjudicated.verdict.as_deref(),
            Some(ecc_verdict::OPERATOR_SUCCESS)
        );
        assert_eq!(
            adjudicated.verdict_source.as_deref(),
            Some(ecc_verdict_source::OPERATOR)
        );
        let evidence: serde_json::Value =
            serde_json::from_str(&adjudicated.verdict_provenance.unwrap()).unwrap();
        assert_eq!(evidence[0]["run_id"], "graph:run-9");
        assert_eq!(evidence[0]["action_id"], "action-9");
        assert!(
            evidence[0]["ack_stage"].is_null(),
            "an operator decision has no device ACK and must not invent one"
        );

        // Re-adjudicating a decided cycle is refused, never a silent rewrite.
        assert!(matches!(
            mgr.adjudicate_ecc_cycle("runtime", &cycle_id, &action, false)
                .await,
            Err(ClawError::PermissionDenied(_))
        ));

        // An unreferenceable decision is refused rather than stored vaguely.
        let blank = ActionSummary {
            action_id: "   ".to_string(),
            ..action
        };
        assert!(matches!(
            mgr.adjudicate_ecc_cycle("runtime", &cycle_id, &blank, true)
                .await,
            Err(ClawError::Config(_))
        ));
    }

    #[tokio::test]
    async fn recovery_ecc_is_escalated_and_survives_shutdown_flush() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.db");
        let mgr = SessionManager::open(&path).await.unwrap();
        let cycle = sample_ecc_cycle("run-recovery", false);
        mgr.upsert_ecc_cycle("runtime", &cycle).await.unwrap();
        assert_eq!(
            mgr.get_ecc_cycle("runtime", "run-recovery")
                .await
                .unwrap()
                .unwrap()
                .stage,
            EccStage::Escalated
        );
        mgr.close().await;

        let reopened = SessionManager::open(&path).await.unwrap();
        let recovered = reopened
            .get_ecc_cycle("runtime", "run-recovery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            recovered.corrections,
            vec![EccCorrection::RequireHumanRecovery]
        );
        reopened.close().await;
    }

    /// Retention must hold an escalated cycle even though its learning candidate
    /// never needed review: an escalated cycle has `candidate_reference = None`,
    /// which the production projection turns into `not_required`, so `stage` is
    /// the only signal that an operator still has to act on it.  The paired
    /// non-escalated cycle proves the same run still ages out, so the guarantee
    /// cannot be satisfied by skipping retention altogether.
    #[tokio::test]
    async fn retention_keeps_escalated_ecc_cycle_and_ages_out_the_rest() {
        let mgr = test_manager().await;
        let mut escalated = sample_ecc_cycle("run-escalated", false);
        escalated.request_id = "request-escalated".to_string();
        // Same production shape (no candidate reference -> not_required), only the
        // stage differs, which is exactly what retention is allowed to key on.
        let mut resolved = sample_ecc_cycle("run-resolved", false);
        resolved.request_id = "request-resolved".to_string();
        resolved.stage = EccStage::Corrected;

        for (thread_id, request_id, run_id, cycle) in [
            (
                "thread-escalated",
                "request-escalated",
                "run-escalated",
                &escalated,
            ),
            (
                "thread-resolved",
                "request-resolved",
                "run-resolved",
                &resolved,
            ),
        ] {
            mgr.begin_request_with_agent(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id,
                    request_id,
                    trace_id: run_id,
                    snapshot_fingerprint: "sha256:retention",
                },
                "retention probe",
                "default-agent",
                run_id,
            )
            .await
            .unwrap();
            let event = RuntimeEvent {
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
                trace_id: run_id.to_string(),
                run_id: Some(run_id.to_string()),
                agent_id: Some("default-agent".to_string()),
                sequence: 1,
                snapshot_fingerprint: "sha256:retention".to_string(),
                state: RunLifecycleState::Completed,
                kind: claw_api::RuntimeEventKind::EccUpdated {
                    cycle: Box::new(cycle.clone()),
                },
            };
            mgr.persist_runtime_event(
                "runtime",
                RuntimeEventPersistence {
                    event: &event,
                    messages: &[],
                    recovery_action: None,
                    ack_required: false,
                    ecc: Some(cycle),
                },
            )
            .await
            .unwrap();
            // Age both rows past the cutoff so the TTL query and the quantity
            // query can each select them.
            sqlx::query(
                "UPDATE runtime_requests SET updated_at = '2020-01-01T00:00:00Z' WHERE namespace = 'runtime' AND thread_id = ? AND request_id = ?",
            )
            .bind(thread_id)
            .bind(request_id)
            .execute(&mgr.pool)
            .await
            .unwrap();
        }

        let removed = mgr
            .maintain_runtime_retention("runtime", 0, 0)
            .await
            .unwrap();

        let kept = mgr
            .get_ecc_cycle("runtime", "run-escalated")
            .await
            .unwrap()
            .expect("an escalated cycle must survive retention");
        assert_eq!(kept.stage, EccStage::Escalated);
        assert_eq!(kept.review_status, EccReviewStatus::NotRequired);
        assert!(
            mgr.get_ecc_cycle("runtime", "run-resolved")
                .await
                .unwrap()
                .is_none(),
            "a non-escalated not_required cycle must still age out"
        );
        assert_eq!(removed, 1, "only the resolved run is retention eligible");

        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT run_id FROM runtime_requests WHERE namespace = 'runtime'")
                .fetch_all(&mgr.pool)
                .await
                .unwrap();
        assert_eq!(
            remaining,
            vec!["run-escalated".to_string()],
            "retention must still delete the resolved run's request row"
        );
    }
}
