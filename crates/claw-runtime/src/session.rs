//! Session management - create, switch, save, and restore conversation sessions

mod dependency;
mod management;
mod retention;
mod review;

use crate::AgentToolProfile;
use claw_api::storage_budget::WalWriteScope;
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::sync::Mutex as StdMutex;

use claw_api::{
    ActionSummary, ClawError, ContentPart, EccCorrection, EccCycleProjection, EccReviewStatus,
    EccSignal, EccStage, GovernanceDomain, GovernanceProposal, GovernanceStatus, Message,
    RunLifecycleState, RuntimeErrorInfo, RuntimeEvent, RuntimeEventKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    AssertSqlSafe, Connection, SqlitePool,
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
const RECEIPT_BY_ID: &str = "SELECT namespace, thread_id, request_id, payload_digest AS user_message, '[]' AS input_parts, trace_id, snapshot_fingerprint, agent_id, '{}' AS tool_profile, run_id, 'completed' AS state, lifecycle_state, last_sequence, 0 AS ack_required, NULL AS recovery_action, runtime_error_json, '[]' AS messages, accepted_at AS created_at, completed_at AS updated_at, budget_json, expires_at, expires_at AS dedupe_expires_at FROM runtime_request_receipts WHERE namespace = ? AND thread_id = ? AND request_id = ?";
const RECEIPT_BY_RUN: &str = "SELECT namespace, thread_id, request_id, payload_digest AS user_message, '[]' AS input_parts, trace_id, snapshot_fingerprint, agent_id, '{}' AS tool_profile, run_id, 'completed' AS state, lifecycle_state, last_sequence, 0 AS ack_required, NULL AS recovery_action, runtime_error_json, '[]' AS messages, accepted_at AS created_at, completed_at AS updated_at, budget_json, expires_at, expires_at AS dedupe_expires_at FROM runtime_request_receipts WHERE namespace = ? AND run_id = ?";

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
type DependencyWorkRow = (String, String, String, String, String, String, String);
type RuntimeCompactionLengths = (i64, i64, i64, i64, String, i64, i64, String);
type RetentionCandidateMetadata = (i64, i64, i64, i64, i64, i64);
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
    runtime_error_json: Option<String>,
    messages: String,
    created_at: String,
    updated_at: String,
    budget_json: Option<String>,
    dedupe_expires_at: Option<i64>,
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
            runtime_error_json: row.try_get("runtime_error_json")?,
            messages: row.try_get("messages")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            budget_json: row.try_get("budget_json")?,
            dedupe_expires_at: row.try_get("dedupe_expires_at")?,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_invocations: Option<Vec<claw_api::SkillInvocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<claw_api::ToolCall>,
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
    /// Durable reason for a failed runtime event, absent for older records.
    #[serde(default)]
    pub error: Option<RuntimeErrorInfo>,
    pub messages: Vec<Message>,
    pub created_at: String,
    pub updated_at: String,
    pub ecc: Option<EccCycleProjection>,
    /// Durable budget for this request; legacy rows have no checkpoint.
    #[serde(default)]
    pub budget: Option<claw_api::budget::BudgetCheckpoint>,
    /// Last time the original request identity is guaranteed to be replayable.
    /// Legacy requests do not have a known expiry.
    #[serde(default)]
    pub dedupe_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// A bounded durable event page. A caller must fetch a snapshot when history
/// cannot be proven complete, including gaps caused by volatile tokens.
#[derive(Debug, Clone)]
pub struct RuntimeEventPage {
    pub events: Vec<RuntimeEvent>,
    pub next_sequence: u64,
    pub has_more: bool,
    pub resync_required: bool,
}

/// A durable dependency call that has not been proven to have ended.
#[derive(Debug, Clone)]
pub struct DependencyWorkRecord {
    pub owner: crate::GraphOwner,
    pub call_id: String,
    pub resource: String,
    pub deadline_utc: chrono::DateTime<chrono::Utc>,
    pub uncertain: bool,
}

/// One bounded page of durable tool isolation state.
pub(crate) struct ToolRecoveryPage {
    pub records: Vec<crate::execution::ToolRecoveryCheckpoint>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Check whether a new command is an idempotent replay of a durable request.
/// Acknowledged tombstones retain only the digest marker, while pre-ACK rows
/// continue to compare their exact payload for backward compatibility.
pub(crate) fn request_payload_matches(
    record: &RequestRecord,
    user_message: &str,
    input_parts: &[ContentPart],
) -> bool {
    request_payload_matches_with_skills(record, user_message, input_parts, None)
}

pub(crate) fn request_payload_matches_with_skills(
    record: &RequestRecord,
    user_message: &str,
    input_parts: &[ContentPart],
    invocations: Option<&[claw_api::SkillInvocation]>,
) -> bool {
    request_payload_matches_with_tool(record, user_message, input_parts, invocations, None)
}

pub(crate) fn request_payload_matches_with_tool(
    record: &RequestRecord,
    user_message: &str,
    input_parts: &[ContentPart],
    invocations: Option<&[claw_api::SkillInvocation]>,
    tool_call: Option<&claw_api::ToolCall>,
) -> bool {
    if let Some(digest) = acknowledged_payload_digest(&record.user_message)
        && record.lifecycle_state == RunLifecycleState::Completed
        && record.messages.is_empty()
    {
        request_input_digest_with_tool(user_message, input_parts, invocations, tool_call)
            .is_ok_and(|input| input == digest)
            && record.input_parts.is_empty()
            && record.skill_invocations.is_none()
            && record.tool_call.is_none()
    } else {
        record.user_message == user_message
            && input_parts_match(&record.input_parts, input_parts)
            && record.skill_invocations.as_deref() == invocations
            && record.tool_call.as_ref() == tool_call
    }
}

pub(crate) fn input_parts_match(stored: &[ContentPart], incoming: &[ContentPart]) -> bool {
    stored.len() == incoming.len()
        && stored
            .iter()
            .zip(incoming)
            .all(|(stored, incoming)| match stored {
                ContentPart::ImageRef {
                    original_sha256, ..
                } if !matches!(incoming, ContentPart::ImageRef { .. }) => {
                    serde_json::to_vec(incoming).is_ok_and(|bytes| {
                        format!("{:x}", Sha256::digest(bytes)) == *original_sha256
                    })
                }
                _ => stored == incoming,
            })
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

#[derive(Debug)]
pub(crate) enum RequestClaimError {
    Rejected(ClawError),
    PersistenceIncomplete(ClawError),
}

#[derive(Debug)]
pub(crate) enum ManagedEventError {
    NotCommitted(ClawError),
    Incomplete(ClawError),
}

impl RequestClaimError {
    fn incomplete(error: ClawError) -> Self {
        let error = match error {
            ClawError::Execution(_) => error,
            error => {
                ClawError::Execution(format!("request claim persistence is incomplete: {error}"))
            }
        };
        Self::PersistenceIncomplete(error)
    }

    fn error(&self) -> &ClawError {
        match self {
            Self::Rejected(error) | Self::PersistenceIncomplete(error) => error,
        }
    }
}

impl From<ClawError> for RequestClaimError {
    fn from(error: ClawError) -> Self {
        Self::Rejected(error)
    }
}

#[cfg(test)]
struct ManagedClaimWriteHook {
    inserted: Notify,
    release: Notify,
}

#[cfg(test)]
pub(crate) struct ManagedMessageWriteHook {
    pub(crate) committed: Notify,
    pub(crate) release: Notify,
    pub(crate) commits: AtomicUsize,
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

    pub(crate) async fn before_sql(&self) -> Result<(), ClawError> {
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

struct ManagedRequestClaim {
    namespace: String,
    thread_id: String,
    request_id: String,
    trace_id: String,
    snapshot_fingerprint: String,
    user_message: String,
    agent_id: String,
    run_id: String,
    tool_profile: AgentToolProfile,
    input_parts: Vec<ContentPart>,
    skill_invocations: Option<Vec<claw_api::SkillInvocation>>,
    tool_call: Option<claw_api::ToolCall>,
    outstanding_limit: Option<usize>,
    checkpoint: claw_api::budget::BudgetCheckpoint,
    normalized_parts: Option<Vec<ContentPart>>,
}

impl ManagedRequestClaim {
    fn identity(&self) -> RequestIdentity<'_> {
        RequestIdentity {
            namespace: &self.namespace,
            thread_id: &self.thread_id,
            request_id: &self.request_id,
            trace_id: &self.trace_id,
            snapshot_fingerprint: &self.snapshot_fingerprint,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum GraphGc {
    Tracking {
        store_id: String,
    },
    Prepared {
        store_id: String,
        run_ids: Vec<String>,
    },
    Collected {
        store_id: String,
        run_ids: Vec<String>,
    },
    BatchPrepared {
        store_id: String,
        run_ids: Vec<String>,
    },
    BatchCollected {
        store_id: String,
        run_ids: Vec<String>,
    },
    LegacyPrepared {
        store_id: String,
        run_ids: Vec<String>,
        next_index: usize,
    },
    LegacyCollected {
        store_id: String,
        run_ids: Vec<String>,
        next_index: usize,
    },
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
    lifecycle_guard: Mutex<Option<Arc<std::fs::File>>>,
    /// SQLite has one writer; serialize every durable write/read-modify-write
    /// operation while leaving independent reads concurrent.
    runtime_write_gate: Arc<Mutex<()>>,
    retention: OnceLock<RetentionContext>,
    storage: Arc<OnceLock<StorageBinding>>,
    storage_limiter: OnceLock<Arc<dyn claw_api::storage_budget::StorageLimiter>>,
    wal_vfs: OnceLock<claw_memory::sqlite_vfs::WalVfsDatabase>,
    retention_cursor: Arc<AtomicUsize>,
    media: OnceLock<std::sync::Weak<crate::media::MediaStore>>,
    #[cfg(test)]
    lifecycle_write_faults: Arc<LifecycleWriteFaultHandle>,
    #[cfg(test)]
    managed_claim_write_hook: StdMutex<Option<Arc<ManagedClaimWriteHook>>>,
    #[cfg(test)]
    managed_message_write_hook: StdMutex<Option<Arc<ManagedMessageWriteHook>>>,
}

impl SessionManager {
    pub(crate) fn bind_media_store(
        &self,
        media: &Arc<crate::media::MediaStore>,
    ) -> Result<(), ClawError> {
        self.media
            .set(Arc::downgrade(media))
            .map_err(|_| ClawError::Execution("session media store is already bound".into()))
    }
    pub(crate) fn try_lock_media_reference_writes(
        &self,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.runtime_write_gate).try_lock_owned().ok()
    }

    pub(crate) async fn references_media(&self, id: &str) -> Result<bool, ClawError> {
        // Searching the stored JSON conservatively also protects references in text summaries.
        sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE instr(messages, ?) > 0) OR EXISTS(SELECT 1 FROM runtime_requests WHERE instr(messages, ?) > 0 OR instr(input_parts, ?) > 0) OR EXISTS(SELECT 1 FROM runtime_events WHERE instr(event, ?) > 0)",
        )
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .map(|found| found != 0)
        .map_err(|error| ClawError::Database(error.to_string()))
    }

    pub(crate) async fn request_owns_active_media(&self, trace: &str) -> Result<bool, ClawError> {
        sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM runtime_requests WHERE trace_id = ? AND (lifecycle_state NOT IN ('completed','cancelled','failed') OR ack_required != 0 OR recovery_action IS NOT NULL))")
            .bind(trace).fetch_one(&self.pool).await.map(|found|found!=0).map_err(|error|ClawError::Database(error.to_string()))
    }
}

#[derive(Clone)]
struct RetentionContext {
    graph: Arc<crate::GraphRunner>,
    store: Arc<crate::SqliteCheckpointStore>,
    backups: Arc<crate::StateBackupManager>,
    store_id: String,
    maintenance: crate::file_lock::MaintenanceGate,
}

#[derive(Default)]
pub(crate) struct RetentionOutcome {
    pub deleted: usize,
    pub busy: bool,
    pub deferred: bool,
}

struct StorageBinding {
    limits: claw_api::budget::StorageLimits,
    retention_days: AtomicU32,
}

struct ManagedSessionSchema {
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
    transaction_growth_bytes: u64,
}

enum RuntimeStorageMetadata {
    Limits {
        limits: claw_api::budget::StorageLimits,
        encoded: String,
    },
    Layout {
        graph_database: String,
        backup_path: String,
    },
}

async fn write_runtime_storage_metadata(
    connection: &mut sqlx::SqliteConnection,
    metadata: &RuntimeStorageMetadata,
) -> Result<(), MemoryWriteFailure> {
    let mut transaction = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
    let result: Result<(), ClawError> = async {
        match metadata {
            RuntimeStorageMetadata::Limits { limits, encoded } => {
                sqlx::query("CREATE TABLE IF NOT EXISTS runtime_storage_limits (id INTEGER PRIMARY KEY CHECK (id = 1), limits_json TEXT NOT NULL)")
                    .execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                let existing: Option<(String,)> =
                    sqlx::query_as("SELECT limits_json FROM runtime_storage_limits WHERE id = 1")
                        .fetch_optional(&mut *transaction)
                        .await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                if let Some((existing,)) = existing {
                    let existing: claw_api::budget::StorageLimits = serde_json::from_str(&existing)
                        .map_err(|error| ClawError::Serialization(error.to_string()))?;
                    if existing != *limits {
                        return Err(ClawError::Config(
                            "memory database is already bound to different storage limits".to_string(),
                        ));
                    }
                } else {
                    sqlx::query("INSERT INTO runtime_storage_limits (id, limits_json) VALUES (1, ?)")
                        .bind(encoded)
                        .execute(&mut *transaction)
                        .await
                        .map_err(|error| ClawError::Database(error.to_string()))?;
                }
            }
            RuntimeStorageMetadata::Layout { graph_database, backup_path } => {
                sqlx::query("CREATE TABLE IF NOT EXISTS runtime_storage_layout (id INTEGER PRIMARY KEY CHECK (id = 1), graph_database TEXT NOT NULL, memory_backups TEXT NOT NULL)")
                    .execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                let existing: Option<(String, String)> = sqlx::query_as(
                    "SELECT graph_database, memory_backups FROM runtime_storage_layout WHERE id = 1",
                ).fetch_optional(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                if existing.as_ref().is_some_and(|(graph, backups)| graph != graph_database || backups != backup_path) {
                    return Err(ClawError::Config("memory.path is already bound to another graph database or memory backup directory; use the same workspace.memory_dir or a separate memory database".to_string()));
                }
                let (conflicts,): (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM runtime_requests WHERE graph_gc IS NOT NULL AND CASE WHEN json_valid(graph_gc) THEN COALESCE(json_extract(graph_gc, '$.store_id'), '') != ? ELSE 1 END",
                ).bind(graph_database).fetch_one(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                if conflicts != 0 {
                    return Err(ClawError::Config("memory.path contains requests owned by another graph database; use the original workspace.memory_dir or a separate memory database".to_string()));
                }
                sqlx::query("INSERT OR IGNORE INTO runtime_storage_layout (id, graph_database, memory_backups) VALUES (1, ?, ?)")
                    .bind(graph_database).bind(backup_path).execute(&mut *transaction).await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
        }
        Ok(())
    }.await;
    match result {
        Ok(()) => transaction
            .commit()
            .await
            .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))),
        Err(error) => match transaction.rollback().await {
            Ok(()) => Err(MemoryWriteFailure::NotCommitted(error)),
            Err(rollback) => Err(MemoryWriteFailure::Unknown(ClawError::Database(format!(
                "{error}; rollback failed: {rollback}"
            )))),
        },
    }
}

async fn write_managed_storage_metadata(
    pool: SqlitePool,
    limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
    payload_bytes: usize,
    metadata: &RuntimeStorageMetadata,
) -> Result<(), ClawError> {
    use claw_api::storage_budget::WalDatabase;
    use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};

    let demands = memory_storage_demands(payload_bytes, false, true);
    let guard = limiter
        .reserve_wal_write(WalWriteScope::Independent, &demands)
        .await?;
    let reservation = ManagedWalReservation::new(guard, WalDatabase::Memory, None).await?;
    let mut connection = ManagedWalConnection::bind(pool, vfs, reservation).await?;
    let outcome = match connection.parts() {
        Ok((connection, _)) => write_runtime_storage_metadata(connection, metadata).await,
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
}

async fn execute_unmanaged_schema_step(
    connection: &mut sqlx::SqliteConnection,
    step: claw_memory::sqlite::ManagedSchemaStep,
) -> Result<(), ClawError> {
    use claw_memory::sqlite::ManagedSchemaStep;
    match step {
        ManagedSchemaStep::Statement(statement) => {
            sqlx::query(statement)
                .execute(connection)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
        ManagedSchemaStep::AddColumnIfMissing {
            table,
            column,
            statement,
        } => {
            let (count,): (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
                    .bind(table)
                    .bind(column)
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            if count == 0 {
                sqlx::query(statement)
                    .execute(connection)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
        }
    }
    Ok(())
}

async fn apply_session_schema_step(
    pool: &SqlitePool,
    managed: Option<&ManagedSessionSchema>,
    step: claw_memory::sqlite::ManagedSchemaStep,
) -> Result<(), ClawError> {
    use claw_memory::sqlite::{ManagedSchemaBegin, ManagedSchemaStep};
    let ManagedSchemaStep::Statement(statement) = step else {
        // Serialize the existence check and ALTER even for standalone openers.
        return apply_session_schema_transaction(
            pool,
            managed,
            ManagedSchemaBegin::Immediate,
            vec![step],
        )
        .await;
    };
    if let Some(managed) = managed {
        return claw_memory::sqlite::execute_managed_schema_statement(
            pool.clone(),
            managed.vfs.clone(),
            Arc::clone(&managed.limiter),
            claw_api::storage_budget::WalDatabase::Memory,
            managed.transaction_growth_bytes,
            statement,
        )
        .await;
    }
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    execute_unmanaged_schema_step(&mut connection, step).await
}

async fn apply_session_schema_transaction(
    pool: &SqlitePool,
    managed: Option<&ManagedSessionSchema>,
    begin: claw_memory::sqlite::ManagedSchemaBegin,
    steps: Vec<claw_memory::sqlite::ManagedSchemaStep>,
) -> Result<(), ClawError> {
    use claw_memory::sqlite::ManagedSchemaBegin;
    if let Some(managed) = managed {
        return claw_memory::sqlite::execute_managed_schema_transaction(
            pool.clone(),
            managed.vfs.clone(),
            Arc::clone(&managed.limiter),
            claw_api::storage_budget::WalDatabase::Memory,
            managed.transaction_growth_bytes,
            begin,
            steps,
        )
        .await;
    }
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    let mut transaction = match begin {
        ManagedSchemaBegin::Deferred => connection.begin().await,
        ManagedSchemaBegin::Immediate => connection.begin_with("BEGIN IMMEDIATE").await,
    }
    .map_err(|error| ClawError::Database(error.to_string()))?;
    for step in steps {
        execute_unmanaged_schema_step(&mut transaction, step).await?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| ClawError::Database(error.to_string()))
}

impl SessionManager {
    pub(crate) fn managed_wal_enabled(&self) -> bool {
        self.wal_vfs.get().is_some()
    }

    pub(crate) async fn try_ack_maintenance(
        &self,
    ) -> Result<Arc<crate::file_lock::MaintenanceGuard>, ClawError> {
        let context = self.retention.get().ok_or_else(|| {
            ClawError::Execution("acknowledgment maintenance gate is unavailable".to_string())
        })?;
        context
            .maintenance
            .try_start()
            .await?
            .ok_or(ClawError::Busy {
                scope: "storage_maintenance".to_string(),
                limit: 1,
                active: 1,
            })
    }

    pub(crate) async fn has_request_tail(&self, trace_id: &str) -> Result<bool, ClawError> {
        let limiter = self.storage_limiter.get().ok_or_else(|| {
            ClawError::Execution("managed session accounting is unavailable".to_string())
        })?;
        Ok(limiter.request_tail_status(trace_id).await?.is_some())
    }

    pub(crate) async fn release_acknowledged_tail_with_control(
        &self,
        owner: &crate::GraphOwner,
        _permit: &crate::budget::ActivePermit,
    ) -> Result<(), ManagedEventError> {
        let limiter = self.storage_limiter.get().ok_or_else(|| {
            ManagedEventError::NotCommitted(ClawError::Execution(
                "managed session accounting is unavailable".to_string(),
            ))
        })?;
        let _write_gate = self.runtime_write_gate.lock().await;
        let record = get_request_from_pool(
            &self.pool,
            &owner.namespace,
            &owner.thread_id,
            &owner.request_id,
        )
        .await
        .map_err(ManagedEventError::NotCommitted)?
        .ok_or_else(|| {
            ManagedEventError::NotCommitted(ClawError::Execution(
                "acknowledged request identity is unavailable".to_string(),
            ))
        })?;
        let (dependencies,): (i64,) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM runtime_dependency_work WHERE namespace = ? AND thread_id = ? AND request_id = ? AND (status IS NULL OR status != 'completed'))",
        )
        .bind(&owner.namespace)
        .bind(&owner.thread_id)
        .bind(&owner.request_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|error| ManagedEventError::NotCommitted(ClawError::Database(error.to_string())))?;
        if record.trace_id != owner.trace_id
            || record.lifecycle_state != RunLifecycleState::Completed
            || record.ack_required
            || record.recovery_action.is_some()
            || dependencies != 0
        {
            return Err(ManagedEventError::NotCommitted(ClawError::Execution(
                "request still has unacknowledged or unresolved work".to_string(),
            )));
        }
        if limiter
            .request_tail_status(&owner.trace_id)
            .await
            .map_err(ManagedEventError::NotCommitted)?
            .is_some()
        {
            limiter
                .release_request_tail(&owner.trace_id)
                .await
                .map_err(|error| match error {
                    ClawError::Busy { .. }
                    | ClawError::ResourceLimit(_)
                    | ClawError::NotFound(_) => ManagedEventError::NotCommitted(error),
                    error => ManagedEventError::Incomplete(error),
                })?;
        }
        Ok(())
    }

    pub(crate) fn bind_storage_limiter(
        &self,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
    ) -> Result<(), ClawError> {
        self.storage_limiter.set(limiter).map_err(|_| {
            ClawError::Execution("session storage limiter is already bound".to_string())
        })
    }

    /// Bind a single durable storage layout to this pool before accepting work.
    ///
    /// With a managed WAL, the actual write continues if the waiting caller is
    /// cancelled. Dropping that wait does not establish that binding succeeded.
    pub async fn bind_storage_limits(
        &self,
        limits: claw_api::budget::StorageLimits,
        terminal_retention_days: u32,
    ) -> Result<(), ClawError> {
        limits.validate().map_err(ClawError::Config)?;
        if self.storage.get().is_some() {
            return Err(ClawError::Execution(
                "storage limits are already bound".to_string(),
            ));
        }
        let encoded = serde_json::to_string(&limits)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let metadata = RuntimeStorageMetadata::Limits { limits, encoded };
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed session accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let gate = Arc::clone(&self.runtime_write_gate);
            let storage = Arc::clone(&self.storage);
            return tokio::spawn(async move {
                let result = async {
                    let _write_gate = gate.lock_owned().await;
                    if storage.get().is_some() {
                        return Err(ClawError::Execution(
                            "storage limits are already bound".to_string(),
                        ));
                    }
                    write_managed_storage_metadata(pool, limiter, vfs, 1024, &metadata).await?;
                    storage
                        .set(StorageBinding {
                            limits,
                            retention_days: AtomicU32::new(terminal_retention_days),
                        })
                        .map_err(|_| {
                            ClawError::Execution("storage limits are already bound".to_string())
                        })
                }
                .await;
                if let Err(error) = &result {
                    tracing::error!(%error, "managed storage limits binding failed");
                }
                result
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("storage limits worker failed: {error}"))
            })?;
        }
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            1024,
            false,
            true,
            async move {
                let _write_gate = self.runtime_write_gate.lock().await;
                if self.storage.get().is_some() {
                    return Err(ClawError::Execution(
                        "storage limits are already bound".to_string(),
                    ));
                }
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                write_runtime_storage_metadata(&mut connection, &metadata)
                    .await
                    .map_err(MemoryWriteFailure::into_error)?;
                self.storage
                    .set(StorageBinding {
                        limits,
                        retention_days: AtomicU32::new(terminal_retention_days),
                    })
                    .map_err(|_| {
                        ClawError::Execution("storage limits are already bound".to_string())
                    })
            },
        )
        .await
    }

    /// Set the retention period used only for subsequently accepted requests.
    pub fn set_terminal_retention_days_for_new_requests(&self, days: u32) -> Result<(), ClawError> {
        let storage = self
            .storage
            .get()
            .ok_or_else(|| ClawError::Execution("storage limits are not bound".to_string()))?;
        storage.retention_days.store(days, Ordering::Release);
        Ok(())
    }

    /// Bind the graph and backup paths. A cancelled wait does not establish
    /// whether the managed write succeeded.
    pub(crate) async fn bind_storage_layout(
        &self,
        graph_database: &str,
        memory_backups: &Path,
    ) -> Result<(), ClawError> {
        let reservation_payload = graph_database
            .len()
            .saturating_add(memory_backups.to_string_lossy().len());
        let backup_path = memory_backups.to_str().ok_or_else(|| {
            ClawError::Io("memory backup directory path is not UTF-8".to_string())
        })?;
        let metadata = RuntimeStorageMetadata::Layout {
            graph_database: graph_database.to_string(),
            backup_path: backup_path.to_string(),
        };
        if let Some(vfs) = self.wal_vfs.get().cloned() {
            let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
                ClawError::Execution("managed session accounting is unavailable".to_string())
            })?;
            let pool = self.pool.clone();
            let gate = Arc::clone(&self.runtime_write_gate);
            return tokio::spawn(async move {
                let _write_gate = gate.lock_owned().await;
                let result = write_managed_storage_metadata(
                    pool,
                    limiter,
                    vfs,
                    reservation_payload,
                    &metadata,
                )
                .await;
                if let Err(error) = &result {
                    tracing::error!(%error, "managed storage layout binding failed");
                }
                result
            })
            .await
            .map_err(|error| {
                ClawError::Execution(format!("storage layout worker failed: {error}"))
            })?;
        }
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            reservation_payload,
            false,
            true,
            async move {
                let _write_gate = self.runtime_write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                write_runtime_storage_metadata(&mut connection, &metadata)
                    .await
                    .map_err(MemoryWriteFailure::into_error)
            },
        )
        .await
    }

    pub(crate) fn bind_retention(
        &self,
        graph: Arc<crate::GraphRunner>,
        store: Arc<crate::SqliteCheckpointStore>,
        backups: Arc<crate::StateBackupManager>,
    ) -> Result<(), ClawError> {
        let store_id = store.database_identity()?.to_string();
        let maintenance = crate::file_lock::MaintenanceGate::for_database(Path::new(&store_id))?;
        self.retention
            .set(RetentionContext {
                graph,
                store,
                backups,
                store_id,
                maintenance,
            })
            .map_err(|_| ClawError::Execution("runtime retention is already bound".to_string()))
    }

    /// Create a new `SessionManager` and initialize the database schema
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the database connection or schema initialization fails.
    pub async fn new(database_url: &str) -> Result<Self, ClawError> {
        let lifecycle_guard = match crate::checkpoint::database_path_from_url(database_url) {
            Some(path) => Some(Arc::new(
                crate::file_lock::FileLock::for_database(
                    &path,
                    crate::file_lock::LockKind::Lifecycle,
                )?
                .shared()
                .await?,
            )),
            None => None,
        };
        let mut options = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| ClawError::Database(e.to_string()))?
            .busy_timeout(Duration::from_secs(5));
        if let Some(guard) = &lifecycle_guard {
            options = claw_memory::sqlite::with_sqlite_lifetime_guard(
                options,
                "__claw_database_lifetime",
                Arc::clone(guard),
            );
        }
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        Self::initialize(pool, lifecycle_guard, None).await
    }

    /// Open a file-backed session store without encoding a platform path as a
    /// URL. This is required for Windows drive letters and spaces.
    pub async fn open(database_path: &Path) -> Result<Self, ClawError> {
        Self::open_with_page_limit(database_path, None).await
    }

    /// Open the session store with a live SQLite database page limit.
    pub async fn open_with_storage_limits(
        database_path: &Path,
        limits: &claw_api::budget::StorageLimits,
    ) -> Result<Self, ClawError> {
        limits.validate().map_err(ClawError::Config)?;
        Self::open_with_page_limit(database_path, Some(limits.memory_db_bytes)).await
    }

    /// Attach the ledger to the host's bounded memory pool. Its owner retains
    /// the lifecycle file lock until the shared pool has closed.
    pub(crate) async fn from_shared_pool(
        pool: SqlitePool,
        limits: &claw_api::budget::StorageLimits,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        wal_vfs: Option<claw_memory::sqlite_vfs::WalVfsDatabase>,
    ) -> Result<Self, ClawError> {
        use claw_api::storage_budget::{StorageClass, StorageDemand};
        limits.validate().map_err(ClawError::Config)?;
        if pool.options().get_max_connections() > 2 {
            return Err(ClawError::Config(
                "shared memory pool must have at most two connections".to_string(),
            ));
        }
        if let Some(wal_vfs) = wal_vfs {
            let mut connection = pool
                .acquire()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            claw_memory::sqlite::enforce_database_page_limit(
                &mut connection,
                limits.memory_db_bytes,
            )
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            drop(connection);
            let schema = ManagedSessionSchema {
                limiter: Arc::clone(&limiter),
                vfs: wal_vfs.clone(),
                transaction_growth_bytes: limits.wal_transaction_growth_bytes,
            };
            let manager = Self::initialize(pool, None, Some(&schema)).await?;
            manager.bind_storage_limiter(limiter)?;
            manager.wal_vfs.set(wal_vfs).map_err(|_| {
                ClawError::Execution("session WAL VFS is already bound".to_string())
            })?;
            return Ok(manager);
        }
        let mut reservation = limiter
            .reserve(&[
                StorageDemand {
                    class: StorageClass::MemoryDatabase,
                    bytes: 1024 * 1024,
                },
                StorageDemand {
                    class: StorageClass::MemoryWal,
                    bytes: 1024 * 1024,
                },
            ])
            .await?;
        let mut connection = pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        claw_memory::sqlite::enforce_database_page_limit(&mut connection, limits.memory_db_bytes)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        drop(connection);
        let result = Self::initialize(pool, None, None).await;
        match result {
            Ok(manager) => {
                manager.bind_storage_limiter(limiter)?;
                if let Err(error) =
                    claw_api::storage_budget::commit_storage_reservation(reservation.as_mut()).await
                {
                    manager.close().await;
                    return Err(error);
                }
                Ok(manager)
            }
            Err(error) => {
                reservation.release().await?;
                Err(error)
            }
        }
    }

    async fn open_with_page_limit(
        database_path: &Path,
        max_bytes: Option<u64>,
    ) -> Result<Self, ClawError> {
        let lifecycle_guard = Arc::new(
            crate::file_lock::FileLock::for_database(
                database_path,
                crate::file_lock::LockKind::Lifecycle,
            )?
            .shared()
            .await?,
        );
        let options = SqliteConnectOptions::new()
            .filename(database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let options = claw_memory::sqlite::with_sqlite_lifetime_guard(
            options,
            "__claw_database_lifetime",
            Arc::clone(&lifecycle_guard),
        );
        let mut pool_options = SqlitePoolOptions::new().max_connections(4);
        if let Some(max_bytes) = max_bytes {
            pool_options = pool_options.after_connect(move |connection, _| {
                Box::pin(claw_memory::sqlite::enforce_database_page_limit(
                    connection, max_bytes,
                ))
            });
        }
        let pool = pool_options
            .connect_with(options)
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;

        Self::initialize(pool, Some(lifecycle_guard), None).await
    }

    async fn initialize(
        pool: SqlitePool,
        lifecycle_guard: Option<Arc<std::fs::File>>,
        managed: Option<&ManagedSessionSchema>,
    ) -> Result<Self, ClawError> {
        use claw_memory::sqlite::{ManagedSchemaBegin, ManagedSchemaStep};
        let initialized: Result<(), ClawError> = async {
        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            r"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                messages TEXT NOT NULL DEFAULT '[]',
                history_version BLOB,
                pinned INTEGER NOT NULL DEFAULT 0,
                tags TEXT NOT NULL DEFAULT '[]',
                archived INTEGER NOT NULL DEFAULT 0,
                agent_id TEXT
            )
            ",
        )).await?;

        let session_columns = [
            ("pinned", "ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0"),
            ("tags", "ALTER TABLE sessions ADD COLUMN tags TEXT NOT NULL DEFAULT '[]'"),
            ("archived", "ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0"),
            ("agent_id", "ALTER TABLE sessions ADD COLUMN agent_id TEXT"),
            ("history_version", "ALTER TABLE sessions ADD COLUMN history_version BLOB"),
        ];

        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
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
                history_version BLOB,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (namespace, thread_id, request_id)
            )
            ",
        )).await?;

        let request_columns = [
            ("input_parts", "ALTER TABLE runtime_requests ADD COLUMN input_parts TEXT NOT NULL DEFAULT '[]'"),
            ("agent_id", "ALTER TABLE runtime_requests ADD COLUMN agent_id TEXT NOT NULL DEFAULT 'default-agent'"),
            ("tool_profile", "ALTER TABLE runtime_requests ADD COLUMN tool_profile TEXT NOT NULL DEFAULT '{}'"),
            ("run_id", "ALTER TABLE runtime_requests ADD COLUMN run_id TEXT NOT NULL DEFAULT ''"),
            ("lifecycle_state", "ALTER TABLE runtime_requests ADD COLUMN lifecycle_state TEXT NOT NULL DEFAULT 'accepted'"),
            ("last_sequence", "ALTER TABLE runtime_requests ADD COLUMN last_sequence INTEGER NOT NULL DEFAULT 0"),
            ("ack_required", "ALTER TABLE runtime_requests ADD COLUMN ack_required INTEGER NOT NULL DEFAULT 0"),
            ("recovery_action", "ALTER TABLE runtime_requests ADD COLUMN recovery_action TEXT"),
            ("runtime_error_json", "ALTER TABLE runtime_requests ADD COLUMN runtime_error_json TEXT"),
            ("graph_gc", "ALTER TABLE runtime_requests ADD COLUMN graph_gc TEXT"),
            ("budget_json", "ALTER TABLE runtime_requests ADD COLUMN budget_json TEXT"),
            ("dedupe_expires_at", "ALTER TABLE runtime_requests ADD COLUMN dedupe_expires_at INTEGER"),
            ("history_version", "ALTER TABLE runtime_requests ADD COLUMN history_version BLOB"),
        ];
        apply_session_schema_transaction(
            &pool,
            managed,
            ManagedSchemaBegin::Immediate,
            session_columns.into_iter().map(|(column, statement)| ManagedSchemaStep::AddColumnIfMissing {
                table: "sessions", column, statement,
            }).chain(request_columns.into_iter().map(|(column, statement)| ManagedSchemaStep::AddColumnIfMissing {
                table: "runtime_requests", column, statement,
            })).collect(),
        ).await?;

        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            "CREATE TABLE IF NOT EXISTS runtime_request_receipts (namespace TEXT NOT NULL, thread_id TEXT NOT NULL, request_id TEXT NOT NULL, payload_digest TEXT NOT NULL, trace_id TEXT NOT NULL, snapshot_fingerprint TEXT NOT NULL, agent_id TEXT NOT NULL, run_id TEXT NOT NULL, lifecycle_state TEXT NOT NULL, last_sequence INTEGER NOT NULL, accepted_at TEXT NOT NULL, completed_at TEXT NOT NULL, expires_at INTEGER NOT NULL, budget_json TEXT, runtime_error_json TEXT, PRIMARY KEY(namespace, thread_id, request_id))",
        )).await?;
        apply_session_schema_transaction(&pool, managed, ManagedSchemaBegin::Immediate, vec![
            ManagedSchemaStep::AddColumnIfMissing {
                table: "runtime_request_receipts",
                column: "runtime_error_json",
                statement: "ALTER TABLE runtime_request_receipts ADD COLUMN runtime_error_json TEXT",
            },
        ]).await?;
        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            "CREATE INDEX IF NOT EXISTS idx_runtime_request_receipts_expiry ON runtime_request_receipts(expires_at)"
        )).await?;
        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            "CREATE INDEX IF NOT EXISTS idx_runtime_request_receipts_run ON runtime_request_receipts(namespace, run_id)"
        )).await?;

        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            "CREATE TABLE IF NOT EXISTS runtime_dependency_work (namespace TEXT NOT NULL, thread_id TEXT NOT NULL, request_id TEXT NOT NULL, trace_id TEXT NOT NULL, call_id TEXT NOT NULL, resource TEXT NOT NULL, deadline_utc TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('prepared', 'uncertain', 'completed')), updated_at TEXT NOT NULL, PRIMARY KEY(namespace, thread_id, request_id, call_id))"
        )).await?;
        apply_session_schema_transaction(&pool, managed, ManagedSchemaBegin::Immediate, vec![
            ManagedSchemaStep::Statement("DROP INDEX IF EXISTS idx_runtime_dependency_active_resource"),
            ManagedSchemaStep::Statement("CREATE INDEX IF NOT EXISTS idx_runtime_dependency_resource ON runtime_dependency_work(resource)"),
            ManagedSchemaStep::Statement("CREATE INDEX IF NOT EXISTS idx_runtime_dependency_unfinished_resource ON runtime_dependency_work(resource) WHERE status IS NULL OR status != 'completed'"),
        ]).await?;
        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            "CREATE TABLE IF NOT EXISTS runtime_tool_recovery (tool_name TEXT PRIMARY KEY, isolated INTEGER NOT NULL CHECK (isolated IN (0, 1)))"
        )).await?;

        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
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
        )).await?;

        // Keep admission, retention and projection scans indexed without
        // introducing another copy of the runtime ledger.
        for statement in [
            "CREATE INDEX IF NOT EXISTS idx_runtime_requests_lifecycle_updated ON runtime_requests(namespace, lifecycle_state, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_runtime_requests_updated ON runtime_requests(namespace, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_runtime_events_request ON runtime_events(namespace, thread_id, request_id)",
        ] {
            apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(statement)).await?;
        }

        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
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
        )).await?;

        apply_session_schema_step(&pool, managed, ManagedSchemaStep::AddColumnIfMissing {
            table: "agents",
            column: "tool_profile",
            statement: "ALTER TABLE agents ADD COLUMN tool_profile TEXT NOT NULL DEFAULT '{}'",
        }).await?;

        // ECC is a metadata-only durable projection. Keep its migration in a
        // transaction so a partially-created table cannot be observed by a
        // concurrent runtime opener.
        apply_session_schema_transaction(&pool, managed, ManagedSchemaBegin::Deferred, vec![ManagedSchemaStep::Statement(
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
        )]).await?;
        apply_session_schema_step(&pool, managed, ManagedSchemaStep::Statement(
            "CREATE INDEX IF NOT EXISTS idx_ecc_cycles_review_updated ON ecc_cycles(namespace, review_status, updated_at)",
        )).await?;

        // Environment verdict columns. Guarded ALTERs keep an existing
        // database readable without a migration framework: a NULL verdict is
        // the honest value for every historical row, because no cycle before
        // this change recorded environment evidence at all.
        for (column, statement) in [
            ("verdict", "ALTER TABLE ecc_cycles ADD COLUMN verdict TEXT"),
            ("verdict_source", "ALTER TABLE ecc_cycles ADD COLUMN verdict_source TEXT"),
            ("verdict_provenance", "ALTER TABLE ecc_cycles ADD COLUMN verdict_provenance TEXT"),
        ] {
            apply_session_schema_step(&pool, managed, ManagedSchemaStep::AddColumnIfMissing {
                table: "ecc_cycles", column, statement,
            }).await?;
        }

        apply_session_schema_transaction(&pool, managed, ManagedSchemaBegin::Deferred, vec![ManagedSchemaStep::Statement(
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
        )]).await?;

        Ok(())
        }.await;
        if let Err(error) = initialized {
            pool.close().await;
            return Err(error);
        }

        Ok(Self {
            pool,
            lifecycle_guard: Mutex::new(lifecycle_guard),
            runtime_write_gate: Arc::new(Mutex::new(())),
            retention: OnceLock::new(),
            retention_cursor: Arc::new(AtomicUsize::new(0)),
            media: OnceLock::new(),
            storage: Arc::new(OnceLock::new()),
            storage_limiter: OnceLock::new(),
            wal_vfs: OnceLock::new(),
            #[cfg(test)]
            lifecycle_write_faults: Arc::new(LifecycleWriteFaultHandle::new()),
            #[cfg(test)]
            managed_claim_write_hook: StdMutex::new(None),
            #[cfg(test)]
            managed_message_write_hook: StdMutex::new(None),
        })
    }

    /// Return the test-only lifecycle write fault controller.
    #[cfg(test)]
    pub(crate) fn test_lifecycle_write_faults(&self) -> LifecycleWriteFaultHandle {
        self.lifecycle_write_faults.as_ref().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_pause_managed_messages_after_commit(&self) -> Arc<ManagedMessageWriteHook> {
        let hook = Arc::new(ManagedMessageWriteHook {
            committed: Notify::new(),
            release: Notify::new(),
            commits: AtomicUsize::new(0),
        });
        *self.managed_message_write_hook.lock().unwrap() = Some(Arc::clone(&hook));
        hook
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
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        get_agent_from_connection(&mut connection, id).await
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
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        get_session_from_connection(&mut connection, id).await
    }

    /// Load only the messages belonging to this claim. A concurrent replacement
    /// must never become another request's initial context.
    pub(crate) async fn claimed_history(
        &self,
        owner: &crate::GraphOwner,
    ) -> Result<Option<Vec<Message>>, ClawError> {
        let row: Option<Option<String>> = sqlx::query_scalar(
            "SELECT CASE WHEN r.history_version IS s.history_version THEN s.messages END
             FROM runtime_requests r JOIN sessions s ON s.id = r.thread_id
             WHERE r.namespace = ? AND r.thread_id = ? AND r.request_id = ? AND r.trace_id = ?
               AND r.lifecycle_state IN ('accepted', 'running') AND r.recovery_action IS NULL",
        )
        .bind(&owner.namespace)
        .bind(&owner.thread_id)
        .bind(&owner.request_id)
        .bind(&owner.trace_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        row.ok_or_else(|| ClawError::Execution("session or active request is unavailable".into()))?
            .map(|json| {
                serde_json::from_str(&json)
                    .map_err(|error| ClawError::Serialization(error.to_string()))
            })
            .transpose()
    }

    /// Save (replace) messages for a session
    ///
    /// # Errors
    ///
    /// Returns `ClawError::NotFound` if the session does not exist,
    /// or `ClawError::Serialization`/`ClawError::Database` on failure.
    pub async fn save_messages(&self, id: &str, messages: &[Message]) -> Result<(), ClawError> {
        self.replace_session_messages(id, messages, None).await
    }

    /// Complete a request on a store without managed WAL accounting.
    pub(crate) async fn save_unmanaged_request_messages(
        &self,
        owner: &crate::GraphOwner,
        messages: &[Message],
    ) -> Result<(), ClawError> {
        self.replace_session_messages(&owner.thread_id, messages, Some(owner))
            .await
    }

    async fn replace_session_messages(
        &self,
        id: &str,
        messages: &[Message],
        owner: Option<&crate::GraphOwner>,
    ) -> Result<(), ClawError> {
        let messages_json = serde_json::to_string(messages)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let reservation_payload = messages_json.len();
        if reservation_payload > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "session messages exceed 256 KiB".to_string(),
            ));
        }
        if self.managed_wal_enabled() {
            if owner.is_some() {
                return Err(ClawError::Execution(
                    "managed request writes require the original work reservation".to_string(),
                ));
            }
            return self
                .management_write(
                    reservation_payload,
                    true,
                    false,
                    (id.to_string(), messages_json),
                    |connection, (id, messages), managed| {
                        Box::pin(async move {
                            write_session_messages(connection, &id, &messages, None, managed).await
                        })
                    },
                )
                .await;
        }
        let reservation_recovery = false;
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            reservation_payload,
            reservation_recovery,
            true,
            async move {
                let _write_gate = self.runtime_write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                match write_session_messages(&mut connection, id, &messages_json, owner, false)
                    .await
                    .map_err(MemoryWriteFailure::into_error)?
                {
                    management::ManagementSuccess::Unwritten(result)
                    | management::ManagementSuccess::Committed(result) => result,
                }
            },
        )
        .await
    }

    /// Replace an inactive session only while the original snapshot still matches.
    ///
    /// Returns `false` when another writer changed the session or durable work
    /// still needs its history. The conditional update also protects other processes.
    pub(crate) async fn save_messages_if_unchanged(
        &self,
        expected: &Session,
        messages: &[Message],
    ) -> Result<bool, ClawError> {
        let previous = serde_json::to_string(&expected.messages)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let replacement = serde_json::to_string(messages)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        if previous.len() > 256 * 1024 || replacement.len() > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "session messages exceed 256 KiB".to_string(),
            ));
        }
        if expected.messages == messages {
            // A no-op still checks the original snapshot and pending work, without a WAL write.
            let current: Option<(String, String, Option<String>, bool)> = sqlx::query_as(
                "SELECT messages, updated_at, agent_id, NOT EXISTS(SELECT 1 FROM runtime_requests WHERE thread_id = sessions.id AND (COALESCE(lifecycle_state, '') NOT IN ('completed', 'cancelled', 'failed') OR COALESCE(ack_required, 1) != 0 OR recovery_action IS NOT NULL)) AND NOT EXISTS(SELECT 1 FROM runtime_dependency_work WHERE thread_id = sessions.id AND (status IS NULL OR status != 'completed')) FROM sessions WHERE id = ?",
            )
            .bind(&expected.id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((current, updated_at, agent_id, idle)) = current else {
                return Ok(false);
            };
            let current: Vec<Message> = serde_json::from_str(&current)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            return Ok(idle
                && updated_at == expected.updated_at
                && agent_id == expected.agent_id
                && current == expected.messages);
        }
        self.management_write(
            replacement.len(),
            true,
            false,
            (
                expected.id.clone(),
                expected.updated_at.clone(),
                expected.agent_id.clone(),
                previous,
                replacement,
            ),
            |connection, (id, updated_at, agent_id, previous, replacement), managed| {
                Box::pin(async move {
                    let current: Option<(String, String, Option<String>)> = sqlx::query_as(
                        "SELECT messages, updated_at, agent_id FROM sessions WHERE id = ?",
                    )
                    .bind(&id)
                    .fetch_optional(&mut *connection)
                    .await
                    .map_err(|error| {
                        MemoryWriteFailure::NotCommitted(ClawError::Database(error.to_string()))
                    })?;
                    let Some((current, current_updated_at, current_agent)) = current else {
                        return Ok(management::ManagementSuccess::Unwritten(Ok(false)));
                    };
                    if current_updated_at != updated_at || current_agent != agent_id {
                        return Ok(management::ManagementSuccess::Unwritten(Ok(false)));
                    }
                    // Legacy JSON can omit optional fields. Compare its content,
                    // then use the exact stored bytes in the atomic update.
                    if current != previous {
                        let decode = |json: &str| {
                            serde_json::from_str::<Vec<Message>>(json).map_err(|error| {
                                MemoryWriteFailure::NotCommitted(ClawError::Serialization(
                                    error.to_string(),
                                ))
                            })
                        };
                        if decode(&current)? != decode(&previous)? {
                            return Ok(management::ManagementSuccess::Unwritten(Ok(false)));
                        }
                    }
                    let result = management::management_statement!(
                        connection,
                        managed,
                        sqlx::query(
                            "UPDATE sessions SET messages = ?, updated_at = ?, history_version = randomblob(16) WHERE id = ? AND updated_at = ? AND agent_id IS ? AND messages = ? AND NOT EXISTS(SELECT 1 FROM runtime_requests WHERE thread_id = sessions.id AND (COALESCE(lifecycle_state, '') NOT IN ('completed', 'cancelled', 'failed') OR COALESCE(ack_required, 1) != 0 OR recovery_action IS NOT NULL)) AND NOT EXISTS(SELECT 1 FROM runtime_dependency_work WHERE thread_id = sessions.id AND (status IS NULL OR status != 'completed'))",
                        )
                        .bind(replacement)
                        .bind(chrono::Utc::now().to_rfc3339())
                        .bind(id)
                        .bind(updated_at)
                        .bind(agent_id)
                        .bind(current),
                        |error: sqlx::Error| ClawError::Database(error.to_string())
                    );
                    Ok(management::ManagementSuccess::Committed(Ok(
                        result.rows_affected() == 1,
                    )))
                })
            },
        )
        .await
    }

    /// The owning task must retain the original work and lifecycle guard until
    /// this write, its receipt and the caller's result handling have completed.
    pub(crate) async fn save_messages_for_request(
        &self,
        owner: &crate::GraphOwner,
        messages: &[Message],
        _work: &claw_api::budget::WorkReservation,
    ) -> Result<(), ManagedEventError> {
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};

        let messages_json = serde_json::to_string(messages).map_err(|error| {
            ManagedEventError::NotCommitted(ClawError::Serialization(error.to_string()))
        })?;
        if owner.trace_id.trim().is_empty() {
            return Err(ManagedEventError::NotCommitted(ClawError::Config(
                "original request trace is unavailable".to_string(),
            )));
        }
        if messages_json.len() > 256 * 1024 {
            return Err(ManagedEventError::NotCommitted(ClawError::ResourceLimit(
                "session messages exceed 256 KiB".to_string(),
            )));
        }
        let _write_gate = self.runtime_write_gate.lock().await;
        let (vfs, reservation) = self
            .reserve_managed_request_memory(&owner.trace_id, messages_json.len(), true, true)
            .await?;
        let mut connection = ManagedWalConnection::bind(self.pool.clone(), vfs, reservation)
            .await
            .map_err(ManagedEventError::Incomplete)?;
        let outcome = match connection.parts() {
            Ok((connection, _)) => {
                write_session_messages(
                    connection,
                    &owner.thread_id,
                    &messages_json,
                    Some(owner),
                    true,
                )
                .await
            }
            Err(error) => Err(MemoryWriteFailure::Unknown(error)),
        };
        #[cfg(test)]
        if matches!(
            &outcome,
            Ok(management::ManagementSuccess::Committed(Ok(())))
        ) {
            let hook = self.managed_message_write_hook.lock().unwrap().clone();
            if let Some(hook) = hook
                && hook.commits.fetch_add(1, Ordering::AcqRel) == 0
            {
                hook.committed.notify_one();
                hook.release.notified().await;
            }
        }
        match outcome {
            Ok(management::ManagementSuccess::Unwritten(result)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                result.map_err(ManagedEventError::NotCommitted)
            }
            Ok(management::ManagementSuccess::Committed(result)) => {
                connection
                    .finish(ManagedWalOutcome::Committed)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                // The only post-commit error is zero affected rows, so no
                // session content was changed.
                result.map_err(ManagedEventError::NotCommitted)
            }
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Err(ManagedEventError::NotCommitted(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(ManagedEventError::Incomplete(
                connection.discard(error).await,
            )),
        }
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
        self.begin_request_with_agent_and_profile_and_input_bounded_inner(
            identity,
            user_message,
            agent_id,
            run_id,
            tool_profile,
            input_parts,
            outstanding_limit,
            None,
        )
        .await
    }

    /// Atomically claim a request with its original deadline and usage.
    #[allow(clippy::too_many_arguments)]
    pub async fn begin_request_with_agent_and_profile_and_input_bounded_with_budget(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        outstanding_limit: Option<usize>,
        budget: &claw_api::budget::BudgetCheckpoint,
    ) -> Result<RequestStart, ClawError> {
        self.begin_request_with_agent_and_profile_and_input_bounded_inner(
            identity,
            user_message,
            agent_id,
            run_id,
            tool_profile,
            input_parts,
            outstanding_limit,
            Some(budget),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn begin_request_with_task_budget(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        skill_invocations: Option<&[claw_api::SkillInvocation]>,
        tool_call: Option<&claw_api::ToolCall>,
        outstanding_limit: Option<usize>,
        checkpoint: &claw_api::budget::BudgetCheckpoint,
        budget: claw_api::budget::TaskBudget,
        work: claw_api::budget::WorkReservation,
    ) -> Result<RequestStart, RequestClaimError> {
        let Some(vfs) = self.wal_vfs.get().cloned() else {
            let _work = work;
            return self
                .claim_legacy_with_task_budget(
                    identity,
                    user_message,
                    agent_id,
                    run_id,
                    tool_profile,
                    input_parts,
                    skill_invocations,
                    tool_call,
                    outstanding_limit,
                    checkpoint,
                    budget,
                )
                .await;
        };
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ClawError::Execution("managed request claim accounting is unavailable".to_string())
        })?;
        let claim = ManagedRequestClaim {
            namespace: identity.namespace.to_string(),
            thread_id: identity.thread_id.to_string(),
            request_id: identity.request_id.to_string(),
            trace_id: identity.trace_id.to_string(),
            snapshot_fingerprint: identity.snapshot_fingerprint.to_string(),
            user_message: user_message.to_string(),
            agent_id: agent_id.to_string(),
            run_id: run_id.to_string(),
            tool_profile: tool_profile.clone(),
            input_parts: input_parts.to_vec(),
            skill_invocations: skill_invocations.map(<[_]>::to_vec),
            tool_call: tool_call.cloned(),
            outstanding_limit,
            checkpoint: checkpoint.clone(),
            normalized_parts: None,
        };
        let pool = self.pool.clone();
        let gate = Arc::clone(&self.runtime_write_gate);
        let storage = Arc::clone(&self.storage);
        let retention_store_id = self.retention.get().map(|context| context.store_id.clone());
        let media = self.media.get().and_then(std::sync::Weak::upgrade);
        #[cfg(test)]
        let claim_hook = self.managed_claim_write_hook.lock().unwrap().clone();
        tokio::spawn(async move {
            let _work = work;
            let _write_gate = gate.lock_owned().await;
            let result = Self::claim_managed_request(
                pool,
                limiter,
                vfs,
                storage,
                retention_store_id,
                claim,
                budget,
                media,
                &_work,
                #[cfg(test)]
                claim_hook,
            )
            .await;
            if let Err(error) = &result {
                tracing::error!(error = %error.error(), "managed request claim failed");
            }
            result
        })
        .await
        .map_err(|error| {
            RequestClaimError::incomplete(ClawError::Execution(format!(
                "request claim worker failed: {error}"
            )))
        })?
    }

    #[allow(clippy::too_many_arguments)]
    async fn claim_legacy_with_task_budget(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        skill_invocations: Option<&[claw_api::SkillInvocation]>,
        tool_call: Option<&claw_api::ToolCall>,
        outstanding_limit: Option<usize>,
        checkpoint: &claw_api::budget::BudgetCheckpoint,
        budget: claw_api::budget::TaskBudget,
    ) -> Result<RequestStart, RequestClaimError> {
        use claw_api::budget::BudgetPhase;

        let replay_identity = (identity.namespace, identity.thread_id, identity.request_id);
        if let Some(record) = self
            .get_request(replay_identity.0, replay_identity.1, replay_identity.2)
            .await?
        {
            return if request_payload_matches_with_tool(
                &record,
                user_message,
                input_parts,
                skill_invocations,
                tool_call,
            ) {
                Ok(RequestStart::Existing(record))
            } else {
                Err(RequestClaimError::Rejected(
                    ClawError::IdempotencyConflict {
                        thread_id: replay_identity.1.to_string(),
                        request_id: replay_identity.2.to_string(),
                    },
                ))
            };
        }
        let input_size =
            encode_request_input_with_tool(input_parts, skill_invocations, tool_call)?.len();
        let payload = user_message
            .len()
            .saturating_add(input_size)
            .saturating_add(identity.namespace.len())
            .saturating_add(identity.thread_id.len())
            .saturating_add(identity.request_id.len())
            .saturating_add(identity.trace_id.len());
        let mut reservation = if let Some(limiter) = self.storage_limiter.get() {
            let demands = memory_storage_demands(payload, false, true);
            match limiter.reserve(&demands).await {
                Ok(guard) => Some(guard),
                Err(error) => {
                    if matches!(error, ClawError::Busy { .. } | ClawError::ResourceLimit(_))
                        && let Some(record) = self
                            .get_request(replay_identity.0, replay_identity.1, replay_identity.2)
                            .await?
                    {
                        return if request_payload_matches_with_tool(
                            &record,
                            user_message,
                            input_parts,
                            skill_invocations,
                            tool_call,
                        ) {
                            Ok(RequestStart::Existing(record))
                        } else {
                            Err(RequestClaimError::Rejected(
                                ClawError::IdempotencyConflict {
                                    thread_id: replay_identity.1.to_string(),
                                    request_id: replay_identity.2.to_string(),
                                },
                            ))
                        };
                    }
                    return Err(match error {
                        error @ (ClawError::Busy { .. }
                        | ClawError::ResourceLimit(_)
                        | ClawError::Config(_)) => RequestClaimError::Rejected(error),
                        error => RequestClaimError::incomplete(error),
                    });
                }
            }
        } else {
            None
        };
        if budget.remaining(BudgetPhase::Ordinary).is_zero() {
            if let Some(guard) = reservation.as_mut() {
                guard
                    .release()
                    .await
                    .map_err(RequestClaimError::incomplete)?;
            }
            return Err(RequestClaimError::Rejected(ClawError::Execution(
                "request expired or cancelled before its durable claim".to_string(),
            )));
        }
        let result = self
            .begin_request_unreserved(
                identity,
                user_message,
                agent_id,
                run_id,
                tool_profile,
                input_parts,
                skill_invocations,
                tool_call,
                outstanding_limit,
                Some(checkpoint),
                Some(&budget),
            )
            .await;
        match result {
            Ok(record) => {
                if let Some(guard) = reservation.as_mut() {
                    claw_api::storage_budget::commit_storage_reservation(guard.as_mut())
                        .await
                        .map_err(RequestClaimError::incomplete)?;
                }
                Ok(record)
            }
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                if let Some(guard) = reservation.as_mut() {
                    guard
                        .release()
                        .await
                        .map_err(RequestClaimError::incomplete)?;
                }
                Err(RequestClaimError::Rejected(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(RequestClaimError::incomplete(error)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn begin_request_with_agent_and_profile_and_input_bounded_inner(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        outstanding_limit: Option<usize>,
        budget: Option<&claw_api::budget::BudgetCheckpoint>,
    ) -> Result<RequestStart, ClawError> {
        if self.wal_vfs.get().is_some() {
            return Err(ClawError::Execution(
                "managed request claim requires the original task work".to_string(),
            ));
        }
        if let Some(record) = self
            .get_request(identity.namespace, identity.thread_id, identity.request_id)
            .await?
        {
            if request_payload_matches(&record, user_message, input_parts) {
                return Ok(RequestStart::Existing(record));
            }
            return Err(ClawError::IdempotencyConflict {
                thread_id: identity.thread_id.to_string(),
                request_id: identity.request_id.to_string(),
            });
        }
        let input_size = serde_json::to_vec(input_parts)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let payload = user_message
            .len()
            .saturating_add(input_size)
            .saturating_add(identity.namespace.len())
            .saturating_add(identity.thread_id.len())
            .saturating_add(identity.request_id.len())
            .saturating_add(identity.trace_id.len());
        let replay_identity = (identity.namespace, identity.thread_id, identity.request_id);
        let result = with_memory_write_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            payload,
            false,
            true,
            self.begin_request_unreserved(
                identity,
                user_message,
                agent_id,
                run_id,
                tool_profile,
                input_parts,
                None,
                None,
                outstanding_limit,
                budget,
                None,
            ),
        )
        .await;
        if matches!(
            result,
            Err(ClawError::Busy { .. } | ClawError::ResourceLimit(_))
        ) && let Some(record) = self
            .get_request(replay_identity.0, replay_identity.1, replay_identity.2)
            .await?
        {
            if request_payload_matches(&record, user_message, input_parts) {
                return Ok(RequestStart::Existing(record));
            }
            return Err(ClawError::IdempotencyConflict {
                thread_id: replay_identity.1.to_string(),
                request_id: replay_identity.2.to_string(),
            });
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn claim_managed_request(
        pool: SqlitePool,
        limiter: Arc<dyn claw_api::storage_budget::StorageLimiter>,
        vfs: claw_memory::sqlite_vfs::WalVfsDatabase,
        storage: Arc<OnceLock<StorageBinding>>,
        retention_store_id: Option<String>,
        mut claim: ManagedRequestClaim,
        budget: claw_api::budget::TaskBudget,
        media: Option<Arc<crate::media::MediaStore>>,
        work: &claw_api::WorkReservation,
        #[cfg(test)] claim_hook: Option<Arc<ManagedClaimWriteHook>>,
    ) -> Result<RequestStart, RequestClaimError> {
        use claw_api::budget::BudgetPhase;
        use claw_api::storage_budget::{RequestWalTail, WalDatabase};
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};

        if let Some(record) =
            get_request_from_pool(&pool, &claim.namespace, &claim.thread_id, &claim.request_id)
                .await?
        {
            return match_request_replay(record, &claim).map_err(RequestClaimError::Rejected);
        }
        if budget.remaining(BudgetPhase::Ordinary).is_zero() {
            return Err(RequestClaimError::Rejected(ClawError::Execution(
                "request expired or cancelled before its durable claim".to_string(),
            )));
        }
        let live_checkpoint = budget
            .checkpoint()
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        if live_checkpoint.received_at_utc != claim.checkpoint.received_at_utc
            || live_checkpoint.deadline_utc != claim.checkpoint.deadline_utc
            || live_checkpoint.limits != claim.checkpoint.limits
        {
            return Err(RequestClaimError::Rejected(ClawError::Config(
                "request claim does not match its original task budget".to_string(),
            )));
        }
        let limits = storage
            .get()
            .ok_or_else(|| {
                ClawError::Config(
                    "storage limits must be bound before accepting requests".to_string(),
                )
            })?
            .limits;
        if claim.checkpoint.limits.storage != limits {
            return Err(RequestClaimError::Rejected(ClawError::Config(
                "request and durable storage limits do not match".to_string(),
            )));
        }
        let input_size = encode_request_input_with_tool(
            &claim.input_parts,
            claim.skill_invocations.as_deref(),
            claim.tool_call.as_ref(),
        )?
        .len();
        let payload = claim
            .user_message
            .len()
            .saturating_add(input_size)
            .saturating_add(claim.namespace.len())
            .saturating_add(claim.thread_id.len())
            .saturating_add(claim.request_id.len())
            .saturating_add(claim.trace_id.len());
        let demands = memory_storage_demands(payload, false, true);
        // The per-run tail starts small and grows through the top-up path of
        // `consume_request_tail_with_top_up`: each managed write recharges the
        // margin it needs from its own ordinary demands, so the shared tail
        // budget stays proportional to actual concurrent traffic instead of
        // `max_outstanding x wal_transaction_growth x databases` (which does
        // not fit the default WAL envelope at 8 concurrent runs). The single
        // transaction growth ceiling itself is still enforced per write.
        let initial_tail = limits.wal_transaction_growth_bytes.min(256 * 1024);
        let tail = RequestWalTail {
            memory_bytes: initial_tail,
            graph_bytes: initial_tail,
        };
        let guard = match limiter
            .reserve_wal_write(
                WalWriteScope::InitialRequest {
                    trace_id: claim.trace_id.clone(),
                    tail,
                },
                &demands,
            )
            .await
        {
            Ok(guard) => guard,
            Err(error) => {
                let candidate = limiter
                    .request_tail_status(&claim.trace_id)
                    .await
                    .map_err(RequestClaimError::incomplete)?;
                if candidate.is_some() {
                    return Err(RequestClaimError::incomplete(error));
                }
                if let Some(record) = get_request_from_pool(
                    &pool,
                    &claim.namespace,
                    &claim.thread_id,
                    &claim.request_id,
                )
                .await?
                {
                    return match_request_replay(record, &claim)
                        .map_err(RequestClaimError::Rejected);
                }
                return Err(RequestClaimError::Rejected(error));
            }
        };
        let mut reservation =
            match ManagedWalReservation::new(guard, WalDatabase::Memory, Some(&claim.trace_id))
                .await
            {
                Ok(reservation) => reservation,
                Err(error) => {
                    return Err(claim_setup_error(limiter.as_ref(), &claim.trace_id, error).await);
                }
            };
        if budget.remaining(BudgetPhase::Ordinary).is_zero() {
            reservation
                .finish_unbound()
                .map_err(RequestClaimError::incomplete)?;
            reservation
                .settle(ManagedWalOutcome::RolledBack)
                .await
                .map_err(RequestClaimError::incomplete)?;
            release_unclaimed_tail(limiter.as_ref(), &claim.trace_id)
                .await
                .map_err(RequestClaimError::incomplete)?;
            return Err(RequestClaimError::Rejected(ClawError::Execution(
                "request expired or cancelled before its durable claim".to_string(),
            )));
        }
        if claim.input_parts.iter().any(|part| {
            matches!(part, ContentPart::ImageBase64 { .. })
                || matches!(part,ContentPart::ImageUrl { url, .. } if url.starts_with("data:"))
        }) {
            let owner = crate::GraphOwner {
                namespace: claim.namespace.clone(),
                thread_id: claim.thread_id.clone(),
                request_id: claim.request_id.clone(),
                trace_id: claim.trace_id.clone(),
            };
            let normalized = async {
                let media = media.ok_or_else(|| {
                    ClawError::Execution("durable user media store is unavailable".into())
                })?;
                let digest = request_input_digest_with_tool(
                    &claim.user_message,
                    &claim.input_parts,
                    claim.skill_invocations.as_deref(),
                    claim.tool_call.as_ref(),
                )?;
                media
                    .normalize_user_input(&owner, claim.input_parts.clone(), work, &digest)
                    .await
            }
            .await;
            match normalized {
                Ok(parts) => claim.normalized_parts = Some(parts),
                Err(error) => {
                    reservation
                        .finish_unbound()
                        .map_err(RequestClaimError::incomplete)?;
                    reservation
                        .settle(ManagedWalOutcome::RolledBack)
                        .await
                        .map_err(RequestClaimError::incomplete)?;
                    release_unclaimed_tail(limiter.as_ref(), &claim.trace_id)
                        .await
                        .map_err(RequestClaimError::incomplete)?;
                    return Err(RequestClaimError::Rejected(error));
                }
            }
        }
        let mut connection = match ManagedWalConnection::bind(pool, vfs, reservation).await {
            Ok(connection) => connection,
            Err(error) => {
                return Err(claim_setup_error(limiter.as_ref(), &claim.trace_id, error).await);
            }
        };
        if budget.remaining(BudgetPhase::Ordinary).is_zero() {
            connection
                .finish(ManagedWalOutcome::RolledBack)
                .await
                .map_err(RequestClaimError::incomplete)?;
            release_unclaimed_tail(limiter.as_ref(), &claim.trace_id)
                .await
                .map_err(RequestClaimError::incomplete)?;
            return Err(RequestClaimError::Rejected(ClawError::Execution(
                "request expired or cancelled before its durable claim".to_string(),
            )));
        }
        let result = match connection.parts() {
            Ok((connection, _)) => {
                Self::begin_request_on_connection(
                    connection,
                    storage.as_ref(),
                    retention_store_id.as_deref(),
                    claim.identity(),
                    &claim.user_message,
                    &claim.agent_id,
                    &claim.run_id,
                    &claim.tool_profile,
                    &claim.input_parts,
                    claim.normalized_parts.as_deref(),
                    claim.skill_invocations.as_deref(),
                    claim.tool_call.as_ref(),
                    claim.outstanding_limit,
                    Some(&claim.checkpoint),
                    Some(&budget),
                    true,
                    #[cfg(test)]
                    claim_hook,
                )
                .await
            }
            Err(error) => Err(MemoryWriteFailure::Unknown(error)),
        };
        match result {
            Ok(RequestStart::Created(record)) => {
                connection
                    .finish(ManagedWalOutcome::Committed)
                    .await
                    .map_err(RequestClaimError::incomplete)?;
                Ok(RequestStart::Created(record))
            }
            Ok(RequestStart::Existing(record)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(RequestClaimError::incomplete)?;
                release_unclaimed_tail(limiter.as_ref(), &claim.trace_id)
                    .await
                    .map_err(RequestClaimError::incomplete)?;
                Ok(RequestStart::Existing(record))
            }
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(RequestClaimError::incomplete)?;
                release_unclaimed_tail(limiter.as_ref(), &claim.trace_id)
                    .await
                    .map_err(RequestClaimError::incomplete)?;
                Err(RequestClaimError::Rejected(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(RequestClaimError::incomplete(
                connection.discard(error).await,
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn begin_request_unreserved(
        &self,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        skill_invocations: Option<&[claw_api::SkillInvocation]>,
        tool_call: Option<&claw_api::ToolCall>,
        outstanding_limit: Option<usize>,
        budget: Option<&claw_api::budget::BudgetCheckpoint>,
        task_budget: Option<&claw_api::budget::TaskBudget>,
    ) -> Result<RequestStart, MemoryWriteFailure> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Self::begin_request_on_connection(
            &mut connection,
            self.storage.as_ref(),
            self.retention
                .get()
                .map(|context| context.store_id.as_str()),
            identity,
            user_message,
            agent_id,
            run_id,
            tool_profile,
            input_parts,
            None,
            skill_invocations,
            tool_call,
            outstanding_limit,
            budget,
            task_budget,
            false,
            #[cfg(test)]
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn begin_request_on_connection(
        connection: &mut sqlx::SqliteConnection,
        storage: &OnceLock<StorageBinding>,
        retention_store_id: Option<&str>,
        identity: RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        input_parts: &[ContentPart],
        normalized_parts: Option<&[ContentPart]>,
        skill_invocations: Option<&[claw_api::SkillInvocation]>,
        tool_call: Option<&claw_api::ToolCall>,
        outstanding_limit: Option<usize>,
        budget: Option<&claw_api::budget::BudgetCheckpoint>,
        task_budget: Option<&claw_api::budget::TaskBudget>,
        rollback_existing: bool,
        #[cfg(test)] claim_hook: Option<Arc<ManagedClaimWriteHook>>,
    ) -> Result<RequestStart, MemoryWriteFailure> {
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
            if value.trim().is_empty() && (name != "user_message" || skill_invocations.is_none()) {
                return Err(MemoryWriteFailure::NotCommitted(ClawError::Config(
                    format!("{name} must not be empty"),
                )));
            }
            if value.len() > 256 * 1024 {
                return Err(MemoryWriteFailure::NotCommitted(ClawError::ResourceLimit(
                    format!("{name} exceeds 256 KiB"),
                )));
            }
        }
        if input_parts.len() > claw_api::MAX_MULTIMODAL_PARTS {
            return Err(MemoryWriteFailure::NotCommitted(ClawError::Config(
                format!(
                    "multimodal input contains too many parts (maximum {})",
                    claw_api::MAX_MULTIMODAL_PARTS
                ),
            )));
        }
        if let Some(invocations) = skill_invocations {
            claw_api::skill::validate_invocations(invocations)?;
        }
        encode_request_input_with_tool(input_parts, skill_invocations, tool_call)?;
        for part in input_parts {
            part.validate().map_err(ClawError::Config)?;
        }
        if let Some(budget) = budget {
            let storage = storage.get().ok_or_else(|| {
                ClawError::Config(
                    "storage limits must be bound before accepting requests".to_string(),
                )
            })?;
            if budget.limits.storage != storage.limits {
                return Err(MemoryWriteFailure::NotCommitted(ClawError::Config(
                    "request and durable storage limits do not match".to_string(),
                )));
            }
        }
        let budget_json = budget.map(serialize_budget_checkpoint).transpose()?;
        if task_budget.is_some_and(|budget| {
            budget
                .remaining(claw_api::budget::BudgetPhase::Ordinary)
                .is_zero()
        }) {
            return Err(MemoryWriteFailure::NotCommitted(ClawError::Execution(
                "request expired or cancelled before its durable claim".to_string(),
            )));
        }
        // A local mutex cannot serialize claims made by another process.  Take
        // SQLite's writer lock before replay, capacity admission, and insert so
        // the count cannot become stale between the check and the claim.
        let mut transaction = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| MemoryWriteFailure::Unknown(ClawError::Database(e.to_string())))?;

        let result: Result<RequestStart, ClawError> = async {
        // Replay is always resolved before capacity admission.  This keeps a
        // duplicate request idempotent even when the durable outstanding
        // backlog is full, and avoids manufacturing a Busy result for an
        // already-claimed request.
        let existing: Option<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, runtime_error_json, messages, created_at, updated_at, budget_json, dedupe_expires_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if let Some(existing) = existing {
            let record = request_from_row(existing)?;
            if !request_payload_matches_with_tool(&record, user_message, input_parts, skill_invocations, tool_call) {
                return Err(ClawError::IdempotencyConflict {
                    thread_id: thread_id.to_string(),
                    request_id: request_id.to_string(),
                });
            }
            return Ok(RequestStart::Existing(record));
        }

        let receipt = sqlx::query(RECEIPT_BY_ID)
            .bind(namespace)
            .bind(thread_id)
            .bind(request_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if let Some(receipt) = receipt {
            let record = request_from_receipt(&receipt)?;
            if !request_payload_matches_with_tool(&record, user_message, input_parts, skill_invocations, tool_call) {
                return Err(ClawError::IdempotencyConflict {
                    thread_id: thread_id.to_string(),
                    request_id: request_id.to_string(),
                });
            }
            return Ok(RequestStart::Existing(record));
        }

        if let Some(storage) = storage.get() {
            let (mut count,): (i64,) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM runtime_requests) + (SELECT COUNT(*) FROM runtime_request_receipts)")
                .fetch_one(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= storage.limits.max_dedup_entries {
                sqlx::query("DELETE FROM runtime_request_receipts WHERE rowid IN (SELECT rowid FROM runtime_request_receipts WHERE expires_at <= ? ORDER BY expires_at LIMIT 16)")
                    .bind(chrono::Utc::now().timestamp()).execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
                (count,) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM runtime_requests) + (SELECT COUNT(*) FROM runtime_request_receipts)")
                    .fetch_one(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
            }
            if usize::try_from(count).unwrap_or(usize::MAX) >= storage.limits.max_dedup_entries {
                return Err(ClawError::ResourceLimit(
                    "request deduplication capacity is full".to_string(),
                ));
            }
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
                return Err(error);
            }
        }
        let accepted_at = chrono::Utc::now();
        let now = accepted_at.to_rfc3339();
        let dedupe_expires_at = storage
            .get()
            .map(|storage| {
                let days = storage.retention_days.load(Ordering::Acquire);
                accepted_at
                    .timestamp()
                    .checked_add(i64::from(days) * 86_400)
                    .ok_or_else(|| {
                        ClawError::Config(
                            "request deduplication expiry is out of range".to_string(),
                        )
                    })
            })
            .transpose()?;
        let tool_profile_json = serde_json::to_string(tool_profile)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let saved_parts = normalized_parts.unwrap_or(input_parts);
        let input_parts_json = encode_request_input_with_tool(saved_parts, skill_invocations, tool_call)?;
        if tool_profile_json.len() > 256 * 1024 || input_parts_json.len() > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "request storage field exceeds 256 KiB".to_string(),
            ));
        }
        let graph_gc = retention_store_id
            .filter(|_| namespace == "runtime")
            .map(|store_id| {
                serde_json::to_string(&GraphGc::Tracking {
                    store_id: store_id.to_string(),
                })
            })
            .transpose()
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        // INSERT OR IGNORE closes the SELECT-then-INSERT race when two UI
        // retries arrive concurrently. Exactly one caller creates the row;
        // the other reads the durable row and follows the replay path.
        // Capture the original message version under the same writer lock. A
        // replay or a confirmation must never rebase a request onto a later edit.
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO runtime_requests (namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, messages, created_at, updated_at, graph_gc, budget_json, dedupe_expires_at, history_version) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'accepted', 'accepted', 0, 0, NULL, '[]', ?, ?, ?, ?, ?, (SELECT history_version FROM sessions WHERE id = ?))",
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
        .bind(graph_gc)
        .bind(budget_json)
        .bind(dedupe_expires_at)
        .bind(thread_id)
        .execute(&mut *transaction)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if inserted.rows_affected() == 1 {
            #[cfg(test)]
            if let Some(hook) = &claim_hook {
                hook.inserted.notify_one();
                hook.release.notified().await;
            }
            let record = RequestRecord {
                namespace: namespace.to_string(),
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
                user_message: user_message.to_string(),
                input_parts: saved_parts.to_vec(),
                skill_invocations: skill_invocations.map(<[_]>::to_vec),
                tool_call: tool_call.cloned(),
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
                error: None,
                messages: Vec::new(),
                created_at: now.clone(),
                updated_at: now,
                ecc: None,
                budget: budget.cloned(),
                dedupe_expires_at: dedupe_expiry(dedupe_expires_at)?,
            };
            return Ok(RequestStart::Created(record));
        }

        // INSERT OR IGNORE can still observe a row created by another process
        // between the replay SELECT and this transaction.  Read it back and
        // apply the same conflict check instead of returning a second claim.
        let existing: RequestRow = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, runtime_error_json, messages, created_at, updated_at, budget_json, dedupe_expires_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let record = request_from_row(existing)?;
        if !request_payload_matches_with_tool(&record, user_message, input_parts, skill_invocations, tool_call) {
            return Err(ClawError::IdempotencyConflict {
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
            });
        }
        Ok(RequestStart::Existing(record))
        }
        .await;
        match result {
            Ok(RequestStart::Existing(record)) if rollback_existing => transaction
                .rollback()
                .await
                .map(|()| RequestStart::Existing(record))
                .map_err(|error| {
                    MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
                }),
            Ok(record) => transaction
                .commit()
                .await
                .map(|()| record)
                .map_err(|error| {
                    MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
                }),
            Err(error) => match transaction.rollback().await {
                Ok(()) => Err(MemoryWriteFailure::NotCommitted(error)),
                Err(rollback) => Err(MemoryWriteFailure::Unknown(ClawError::Database(format!(
                    "{error}; rollback failed: {rollback}"
                )))),
            },
        }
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
        let reservation_payload = serde_json::to_vec(messages)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let reservation_recovery = matches!(
            &state,
            RequestState::Completed
                | RequestState::Cancelled
                | RequestState::RecoveryRequired
                | RequestState::Failed
        );
        with_memory_reservation(self.storage_limiter.get().map(AsRef::as_ref), reservation_payload, reservation_recovery, true, async move {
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

        }).await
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
        let reservation_payload = reason.len().saturating_add(request.request_id.len());
        let reservation_recovery = true;
        with_memory_reservation(self.storage_limiter.get().map(AsRef::as_ref), reservation_payload, reservation_recovery, false, async move {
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

        }).await
    }

    /// Advance a request projection after its durable work has been recorded.
    pub async fn update_request_lifecycle(
        &self,
        update: RequestLifecycleUpdate<'_>,
    ) -> Result<RequestRecord, ClawError> {
        self.update_request_lifecycle_inner(update, None).await
    }

    pub(crate) async fn update_request_lifecycle_for_trace(
        &self,
        update: RequestLifecycleUpdate<'_>,
        trace_id: &str,
    ) -> Result<RequestRecord, ClawError> {
        if trace_id.trim().is_empty() {
            return Err(ClawError::Config(
                "request trace must not be empty".to_string(),
            ));
        }
        self.update_request_lifecycle_inner(update, Some(trace_id))
            .await
    }

    /// Test-only: durable lifecycle projection through the managed,
    /// control-permitted path. The trace is read from the durable row so the
    /// test setup code does not need to track it separately.
    #[cfg(test)]
    pub async fn test_permitted_lifecycle(
        &self,
        update: RequestLifecycleUpdate<'_>,
    ) -> Result<RequestRecord, ClawError> {
        if !self.managed_wal_enabled() {
            // Legacy fixtures have no WAL VFS: keep the original direct path.
            return self.update_request_lifecycle(update).await;
        }
        let budget = crate::budget::AdmissionBudget::new(8, 0)
            .expect("test admission budget should construct");
        let permit = budget
            .try_enter()
            .expect("test admission slot should be free")
            .start()
            .await
            .expect("test admission should start");
        let record = self
            .get_request(update.namespace, update.thread_id, update.request_id)
            .await?
            .ok_or_else(|| {
                ClawError::NotFound(format!(
                    "request {}/{}/{}",
                    update.namespace, update.thread_id, update.request_id
                ))
            })?;
        self.update_request_lifecycle_with_control(update, &record.trace_id, &permit)
            .await
            .map_err(|error| match error {
                ManagedEventError::NotCommitted(error) | ManagedEventError::Incomplete(error) => {
                    error
                }
            })
    }

    /// Managed-claim fixture entry: claim a durable request through the same
    /// task-budgeted managed writer the facade uses, so tests exercise the
    /// production claim path instead of the legacy in-place insert that the
    /// managed WAL rejects. Returns the budget that owns the claim's work
    /// lifetime for later budgeted writes in the test.
    #[cfg(test)]
    // Mirrors the production claim entry's parameter list on purpose, so the
    // fixture exercises the same call shape the facade makes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn test_permitted_claim(
        &self,
        identity: crate::RequestIdentity<'_>,
        user_message: &str,
        agent_id: &str,
        run_id: &str,
        tool_profile: &AgentToolProfile,
        outstanding_limit: Option<usize>,
        limits: claw_api::budget::ResourceLimits,
    ) -> Result<claw_api::budget::TaskBudget, ClawError> {
        use claw_api::budget::BudgetPhase;
        use std::time::Instant;

        let budget = claw_api::budget::TaskBudget::new(limits, Instant::now())
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let slots = crate::budget::AdmissionBudget::new(1, 0)
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let permit = std::sync::Arc::new(
            slots
                .try_enter()
                .map_err(|error| ClawError::Execution(error.to_string()))?
                .start()
                .await
                .map_err(|error| ClawError::Execution(error.to_string()))?,
        );
        let lifetime: std::sync::Arc<dyn Send + Sync> = permit.clone();
        budget
            .attach_work_lifetime(lifetime)
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let checkpoint = budget
            .checkpoint()
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let work = budget
            .try_begin_work(BudgetPhase::Ordinary)
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        self.begin_request_with_task_budget(
            identity,
            user_message,
            agent_id,
            run_id,
            tool_profile,
            &[],
            None,
            None,
            outstanding_limit,
            &checkpoint,
            budget.clone(),
            work,
        )
        .await
        .map_err(|error| match error {
            crate::session::RequestClaimError::Rejected(error) => error,
            crate::session::RequestClaimError::PersistenceIncomplete(error) => error,
        })?;
        Ok(budget)
    }

    async fn update_request_lifecycle_inner(
        &self,
        update: RequestLifecycleUpdate<'_>,
        expected_trace: Option<&str>,
    ) -> Result<RequestRecord, ClawError> {
        if self.managed_wal_enabled() {
            return Err(ClawError::Execution(
                "managed lifecycle write requires the original work or control permit".to_string(),
            ));
        }
        let reservation_payload = serde_json::to_vec(update.messages)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let reservation_recovery = matches!(
            update.lifecycle_state,
            RunLifecycleState::RecoveryRequired
                | RunLifecycleState::Cancelling
                | RunLifecycleState::Cancelled
                | RunLifecycleState::CompletedPendingAck
                | RunLifecycleState::Completed
                | RunLifecycleState::Failed
        );
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            reservation_payload,
            reservation_recovery,
            true,
            async move {
                #[cfg(test)]
                self.lifecycle_write_faults.before_sql().await?;
                let _write_gate = self.runtime_write_gate.lock().await;
                let mut connection = self
                    .pool
                    .acquire()
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                Self::update_request_lifecycle_on_connection(
                    &mut connection,
                    update,
                    expected_trace,
                )
                .await
            },
        )
        .await
    }

    /// The owning control task retains this permit and pending accounting until
    /// the transaction and WAL receipt are settled.
    pub(crate) async fn acknowledge_request_with_control(
        &self,
        update: RequestLifecycleUpdate<'_>,
        trace_id: &str,
        _permit: &crate::budget::ActivePermit,
    ) -> Result<RequestRecord, ManagedEventError> {
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};

        if update.lifecycle_state != RunLifecycleState::Completed
            || update.ack_required
            || update.recovery_action.is_some()
            || trace_id.trim().is_empty()
        {
            return Err(ManagedEventError::NotCommitted(ClawError::Config(
                "invalid managed request acknowledgment".to_string(),
            )));
        }
        #[cfg(test)]
        self.lifecycle_write_faults
            .before_sql()
            .await
            .map_err(ManagedEventError::NotCommitted)?;
        let payload = serde_json::to_vec(update.messages)
            .map_err(|error| {
                ManagedEventError::NotCommitted(ClawError::Serialization(error.to_string()))
            })?
            .len();
        let _write_gate = self.runtime_write_gate.lock().await;
        let (vfs, reservation) = self
            .reserve_managed_request_memory(trace_id, payload, true, true)
            .await?;
        let mut connection = ManagedWalConnection::bind(self.pool.clone(), vfs, reservation)
            .await
            .map_err(ManagedEventError::Incomplete)?;
        let outcome = match connection.parts() {
            Ok((connection, _)) => {
                Self::acknowledge_request_transaction(connection, update, trace_id).await
            }
            Err(error) => Err(MemoryWriteFailure::Unknown(error)),
        };
        match outcome {
            Ok(record) => {
                connection
                    .finish(ManagedWalOutcome::Committed)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Ok(record)
            }
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Err(ManagedEventError::NotCommitted(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(ManagedEventError::Incomplete(
                connection.discard(error).await,
            )),
        }
    }

    async fn acknowledge_request_transaction(
        connection: &mut sqlx::SqliteConnection,
        update: RequestLifecycleUpdate<'_>,
        trace_id: &str,
    ) -> Result<RequestRecord, MemoryWriteFailure> {
        let mut transaction = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
        let result =
            Self::update_request_lifecycle_on_connection(&mut transaction, update, Some(trace_id))
                .await;
        match result {
            Ok(record) => {
                transaction.commit().await.map_err(|error| {
                    MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
                })?;
                Ok(record)
            }
            Err(error) => match transaction.rollback().await {
                Ok(()) => Err(MemoryWriteFailure::NotCommitted(error)),
                Err(rollback) => Err(MemoryWriteFailure::Unknown(ClawError::Database(format!(
                    "{error}; rollback failed: {rollback}"
                )))),
            },
        }
    }

    /// Managed-WAL lifecycle update for facade control-path compensations.
    ///
    /// The caller must hold a control permit (the same admission the managed
    /// acknowledgment uses). The write is accounted to the original request
    /// trace through `reserve_managed_request_memory` and keeps the same
    /// fail-closed cursor guard as every other lifecycle write.
    pub(crate) async fn update_request_lifecycle_with_control(
        &self,
        update: RequestLifecycleUpdate<'_>,
        trace_id: &str,
        _permit: &crate::budget::ActivePermit,
    ) -> Result<RequestRecord, ManagedEventError> {
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};

        if trace_id.trim().is_empty() {
            return Err(ManagedEventError::NotCommitted(ClawError::Config(
                "request trace must not be empty".to_string(),
            )));
        }
        #[cfg(test)]
        self.lifecycle_write_faults
            .before_sql()
            .await
            .map_err(ManagedEventError::NotCommitted)?;
        let payload = serde_json::to_vec(update.messages)
            .map_err(|error| {
                ManagedEventError::NotCommitted(ClawError::Serialization(error.to_string()))
            })?
            .len();
        let reservation_recovery = matches!(
            update.lifecycle_state,
            RunLifecycleState::RecoveryRequired
                | RunLifecycleState::Cancelling
                | RunLifecycleState::Cancelled
                | RunLifecycleState::CompletedPendingAck
                | RunLifecycleState::Completed
                | RunLifecycleState::Failed
        );
        let _write_gate = self.runtime_write_gate.lock().await;
        let (vfs, reservation) = self
            .reserve_managed_request_memory(trace_id, payload, reservation_recovery, true)
            .await?;
        let mut connection = ManagedWalConnection::bind(self.pool.clone(), vfs, reservation)
            .await
            .map_err(ManagedEventError::Incomplete)?;
        // `acknowledge_request_transaction` is the generic managed
        // begin/commit wrapper despite its acknowledgment-specific name; it
        // runs the same cursor-guarded lifecycle projection for any state.
        let outcome = match connection.parts() {
            Ok((connection, _)) => {
                Self::acknowledge_request_transaction(connection, update, trace_id).await
            }
            Err(error) => Err(MemoryWriteFailure::Unknown(error)),
        };
        match outcome {
            Ok(record) => {
                connection
                    .finish(ManagedWalOutcome::Committed)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Ok(record)
            }
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Err(ManagedEventError::NotCommitted(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(ManagedEventError::Incomplete(
                connection.discard(error).await,
            )),
        }
    }

    async fn update_request_lifecycle_on_connection(
        connection: &mut sqlx::SqliteConnection,
        update: RequestLifecycleUpdate<'_>,
        expected_trace: Option<&str>,
    ) -> Result<RequestRecord, ClawError> {
        let messages_json = serde_json::to_string(update.messages)
            .map_err(|e| ClawError::Serialization(e.to_string()))?;
        let recovery_json = update
            .recovery_action
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| ClawError::Serialization(e.to_string()))?;
        if messages_json.len() > 256 * 1024
            || recovery_json
                .as_ref()
                .is_some_and(|value| value.len() > 256 * 1024)
        {
            return Err(ClawError::ResourceLimit(
                "request lifecycle field exceeds 256 KiB".to_string(),
            ));
        }
        let state = request_state_for_lifecycle(update.lifecycle_state);
        let lifecycle_name = lifecycle_state_name(update.lifecycle_state);
        let sequence = i64::try_from(update.sequence).unwrap_or(i64::MAX);
        let result = sqlx::query(
            "UPDATE runtime_requests SET state = ?, lifecycle_state = ?, last_sequence = ?, ack_required = ?, recovery_action = ?, messages = ?, updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND (? IS NULL OR trace_id = ?) AND (last_sequence < ? OR (last_sequence = ? AND (lifecycle_state = ? OR (lifecycle_state = 'completed_pending_ack' AND ? = 'completed') OR (lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') AND ? IN ('cancelled', 'failed', 'recovery_required'))))) AND (lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') OR lifecycle_state = ? OR (lifecycle_state = 'completed_pending_ack' AND ? = 'completed'))",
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
        .bind(expected_trace)
        .bind(expected_trace)
        .bind(sequence)
        .bind(sequence)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .bind(lifecycle_name)
        .execute(&mut *connection)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            let existing = get_request_from_connection(
                connection,
                update.namespace,
                update.thread_id,
                update.request_id,
            )
            .await?;
            return match existing {
                Some(record) => Err(ClawError::Execution(format!(
                    "stale lifecycle update or request trace mismatch for request {}/{}/{} (durable sequence {}, requested {})",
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
        let record = get_request_from_connection(
            connection,
            update.namespace,
            update.thread_id,
            update.request_id,
        )
        .await?
        .ok_or_else(|| ClawError::NotFound(update.request_id.to_string()))?;
        if expected_trace.is_some_and(|trace| record.trace_id != trace) {
            return Err(ClawError::Execution(
                "request trace changed after lifecycle update".to_string(),
            ));
        }
        Ok(record)
    }

    /// Persist one ordered runtime event. Retries with the same sequence are
    /// idempotent and never create duplicate presentation events.
    pub async fn append_runtime_event(
        &self,
        namespace: &str,
        event: &RuntimeEvent,
    ) -> Result<(), ClawError> {
        if matches!(&event.kind, RuntimeEventKind::Token { .. }) {
            return Ok(());
        }
        let reservation_payload = serde_json::to_vec(event)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
            .len();
        let reservation_recovery = matches!(
            event.state,
            RunLifecycleState::RecoveryRequired
                | RunLifecycleState::Cancelling
                | RunLifecycleState::Cancelled
                | RunLifecycleState::CompletedPendingAck
                | RunLifecycleState::Completed
                | RunLifecycleState::Failed
        );
        with_memory_reservation(self.storage_limiter.get().map(AsRef::as_ref), reservation_payload, reservation_recovery, true, async move {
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

        }).await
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
        if self.managed_wal_enabled() {
            return Err(ClawError::Execution(
                "managed runtime event requires the original task work".to_string(),
            ));
        }
        let payload = serde_json::to_vec(persistence.event)
            .and_then(|event| {
                serde_json::to_vec(persistence.messages)
                    .map(|messages| event.len().saturating_add(messages.len()))
            })
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let recovery = matches!(
            persistence.event.state,
            RunLifecycleState::RecoveryRequired
                | RunLifecycleState::Cancelling
                | RunLifecycleState::Cancelled
                | RunLifecycleState::CompletedPendingAck
                | RunLifecycleState::Completed
                | RunLifecycleState::Failed
        );
        with_memory_write_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            payload,
            recovery,
            true,
            self.persist_runtime_event_unreserved(namespace, persistence),
        )
        .await
    }

    /// The caller must hold the original work, event accounting and lifecycle
    /// guard in an owned task until this method has finished and its result has
    /// been handled. The trace comes from the durable event itself.
    pub(crate) async fn persist_runtime_event_with_work(
        &self,
        namespace: &str,
        persistence: RuntimeEventPersistence<'_>,
        _work: &claw_api::budget::WorkReservation,
    ) -> Result<(), ManagedEventError> {
        self.persist_managed_runtime_event(namespace, persistence)
            .await
    }

    pub(crate) async fn persist_runtime_event_with_control(
        &self,
        namespace: &str,
        persistence: RuntimeEventPersistence<'_>,
        _permit: &crate::budget::ActivePermit,
    ) -> Result<(), ManagedEventError> {
        let context_recovery = persistence.event.state == RunLifecycleState::RecoveryRequired
            && matches!(
                &persistence.event.kind,
                RuntimeEventKind::Failed { error } if error.code == "context_recovery_required"
            );
        if !context_recovery
            && !matches!(
                (persistence.event.state, &persistence.event.kind),
                (
                    RunLifecycleState::Cancelling | RunLifecycleState::Cancelled,
                    RuntimeEventKind::Cancelled { .. }
                ) | (RunLifecycleState::Failed, RuntimeEventKind::Failed { .. })
                    | (
                        RunLifecycleState::RecoveryRequired,
                        RuntimeEventKind::RecoveryRequired { .. }
                    )
                    | (_, RuntimeEventKind::EccUpdated { .. })
            )
        {
            return Err(ManagedEventError::NotCommitted(ClawError::Config(
                "control work can only persist cancellation or recovery events".to_string(),
            )));
        }
        self.persist_managed_runtime_event(namespace, persistence)
            .await
    }

    async fn persist_managed_runtime_event(
        &self,
        namespace: &str,
        persistence: RuntimeEventPersistence<'_>,
    ) -> Result<(), ManagedEventError> {
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};
        let _write_gate = self.runtime_write_gate.lock().await;
        let event = persistence.event;
        let trace_id = event.trace_id.as_str();
        if trace_id.trim().is_empty() {
            return Err(ManagedEventError::NotCommitted(ClawError::Config(
                "runtime event trace must not be empty".to_string(),
            )));
        }
        let payload = serde_json::to_vec(event)
            .and_then(|event| {
                serde_json::to_vec(persistence.messages)
                    .map(|messages| event.len().saturating_add(messages.len()))
            })
            .map_err(|error| {
                ManagedEventError::NotCommitted(ClawError::Serialization(error.to_string()))
            })?;
        let recovery = runtime_event_uses_recovery(event.state, &event.kind);
        let (vfs, reservation) = self
            .reserve_managed_request_memory(trace_id, payload, recovery, true)
            .await?;
        let mut connection = ManagedWalConnection::bind(self.pool.clone(), vfs, reservation)
            .await
            .map_err(ManagedEventError::Incomplete)?;
        let result = match connection.parts() {
            Ok((connection, _)) => {
                Self::persist_runtime_event_on_connection(connection, namespace, persistence).await
            }
            Err(error) => Err(MemoryWriteFailure::Unknown(error)),
        };
        match result {
            Ok(()) => {
                connection
                    .finish(ManagedWalOutcome::Committed)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                // A terminal event settles the request's big tail margin: the
                // remaining margin shrinks to the small post-terminal reserve
                // (acknowledgment and cleanup writes top up through their own
                // demands), releasing the rest back to the shared tail budget
                // as a per-database main-growth commitment. A failed or
                // cancelled request never reaches the acknowledgment flow, so
                // its record retires outright instead of stranding the
                // reserve in the shared budget forever.
                if matches!(
                    event.state,
                    RunLifecycleState::CompletedPendingAck
                        | RunLifecycleState::Completed
                        | RunLifecycleState::Failed
                        | RunLifecycleState::Cancelled
                ) {
                    let trace_id = event.trace_id.clone();
                    let without_acknowledgment = matches!(
                        event.state,
                        RunLifecycleState::Failed | RunLifecycleState::Cancelled
                    );
                    if let Some(limiter) = self.storage_limiter.get().map(AsRef::as_ref) {
                        let settlement = async {
                            if without_acknowledgment {
                                limiter
                                    .settle_request_tail_without_acknowledgment(&trace_id)
                                    .await
                            } else {
                                limiter.settle_request_tail(&trace_id).await
                            }
                        };
                        if let Err(error) = settlement.await {
                            tracing::warn!(
                                %error,
                                trace_id,
                                "terminal request tail settlement failed"
                            );
                        }
                    }
                }
                Ok(())
            }
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Err(ManagedEventError::NotCommitted(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(ManagedEventError::Incomplete(
                connection.discard(error).await,
            )),
        }
    }

    async fn reserve_managed_request_memory(
        &self,
        trace_id: &str,
        payload: usize,
        recovery: bool,
        database_growth: bool,
    ) -> Result<
        (
            claw_memory::sqlite_vfs::WalVfsDatabase,
            claw_memory::sqlite::ManagedWalReservation,
        ),
        ManagedEventError,
    > {
        use claw_api::storage_budget::{RequestWalTail, StorageClass, WalDatabase};
        use claw_memory::sqlite::ManagedWalReservation;

        let limits = self
            .storage
            .get()
            .ok_or_else(|| {
                ManagedEventError::NotCommitted(ClawError::Execution(
                    "managed session storage limits are unavailable".to_string(),
                ))
            })?
            .limits;
        let limiter = self.storage_limiter.get().cloned().ok_or_else(|| {
            ManagedEventError::NotCommitted(ClawError::Execution(
                "managed session accounting is unavailable".to_string(),
            ))
        })?;
        let vfs = self.wal_vfs.get().cloned().ok_or_else(|| {
            ManagedEventError::NotCommitted(ClawError::Execution(
                "managed session WAL is unavailable".to_string(),
            ))
        })?;
        let mut demands = memory_storage_demands(payload, recovery, database_growth);
        let mut request_bound = true;
        let guard = if recovery {
            demands.retain(|demand| demand.class != StorageClass::MemoryWalRecovery);
            let tail = RequestWalTail {
                memory_bytes: limits.wal_transaction_growth_bytes,
                graph_bytes: 0,
            };
            match limiter
                .replenish_request_tail_and_wal(trace_id, tail, &demands)
                .await
            {
                // The request's tail record already retired (a failed or
                // cancelled terminal released it). Write on the shared budget
                // instead: reserve the same single-transaction WAL growth
                // ceiling the tail margin granted, so late cleanup writes
                // keep their durable accounting without re-inflating a
                // per-request promise nobody will ever release. The plain
                // reservation carries no request owner, so the WAL
                // allocation binds to no request below.
                Ok(None) => {
                    request_bound = false;
                    let mut fallback = memory_storage_demands(payload, false, database_growth);
                    for demand in &mut fallback {
                        if demand.class == StorageClass::MemoryWal {
                            demand.bytes = limits.wal_transaction_growth_bytes;
                        }
                    }
                    limiter
                        .reserve_wal_write(WalWriteScope::Independent, &fallback)
                        .await
                }
                Ok(Some(guard)) => Ok(guard),
                Err(error) => Err(error),
            }
        } else {
            for demand in &mut demands {
                if demand.class == StorageClass::MemoryWal {
                    demand.bytes = limits.wal_transaction_growth_bytes;
                }
            }
            limiter
                .reserve_wal_write(
                    WalWriteScope::Request {
                        trace_id: trace_id.to_string(),
                    },
                    &demands,
                )
                .await
        }
        .map_err(|error| match error {
            ClawError::Busy { .. } | ClawError::ResourceLimit(_) | ClawError::NotFound(_) => {
                ManagedEventError::NotCommitted(error)
            }
            error => ManagedEventError::Incomplete(error),
        })?;
        let reservation = ManagedWalReservation::new(
            guard,
            WalDatabase::Memory,
            request_bound.then_some(trace_id),
        )
        .await
        .map_err(ManagedEventError::Incomplete)?;
        Ok((vfs, reservation))
    }

    async fn persist_runtime_event_unreserved(
        &self,
        namespace: &str,
        persistence: RuntimeEventPersistence<'_>,
    ) -> Result<(), MemoryWriteFailure> {
        #[cfg(test)]
        self.lifecycle_write_faults
            .before_sql()
            .await
            .map_err(MemoryWriteFailure::NotCommitted)?;
        let _write_gate = self.runtime_write_gate.lock().await;
        let mut connection =
            self.pool.acquire().await.map_err(|error| {
                MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
            })?;
        Self::persist_runtime_event_on_connection(&mut connection, namespace, persistence).await
    }

    async fn persist_runtime_event_on_connection(
        connection: &mut sqlx::SqliteConnection,
        namespace: &str,
        persistence: RuntimeEventPersistence<'_>,
    ) -> Result<(), MemoryWriteFailure> {
        let event = persistence.event;
        let messages = persistence.messages;
        let recovery_action = persistence.recovery_action;
        let ack_required = persistence.ack_required;
        let ecc = persistence.ecc;
        let event_lifecycle_name = lifecycle_state_name(event.state);
        let payload = serde_json::to_string(event).map_err(|e| {
            MemoryWriteFailure::NotCommitted(ClawError::Serialization(e.to_string()))
        })?;
        let messages_json = serde_json::to_string(messages).map_err(|e| {
            MemoryWriteFailure::NotCommitted(ClawError::Serialization(e.to_string()))
        })?;
        let recovery_json = recovery_action
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| {
                MemoryWriteFailure::NotCommitted(ClawError::Serialization(e.to_string()))
            })?;
        let runtime_error_json = match &event.kind {
            RuntimeEventKind::Failed { error } => {
                Some(serde_json::to_string(error).map_err(|error| {
                    MemoryWriteFailure::NotCommitted(ClawError::Serialization(error.to_string()))
                })?)
            }
            _ => None,
        };
        if payload.len() > 256 * 1024
            || messages_json.len() > 256 * 1024
            || recovery_json
                .as_ref()
                .is_some_and(|value| value.len() > 256 * 1024)
            || runtime_error_json
                .as_ref()
                .is_some_and(|value| value.len() > 256 * 1024)
        {
            return Err(MemoryWriteFailure::NotCommitted(ClawError::ResourceLimit(
                "runtime event storage field exceeds 256 KiB".to_string(),
            )));
        }
        let mut tx = connection
            .begin()
            .await
            .map_err(|e| MemoryWriteFailure::Unknown(ClawError::Database(e.to_string())))?;
        let result: Result<(), ClawError> = async {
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
            "UPDATE runtime_requests SET state = ?, lifecycle_state = ?, last_sequence = ?, ack_required = ?, recovery_action = ?, runtime_error_json = COALESCE(?, runtime_error_json), messages = ?, updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND last_sequence < ? AND (lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed') OR lifecycle_state = ? OR (lifecycle_state = 'completed_pending_ack' AND ? = 'completed'))",
        )
        .bind(request_state_for_lifecycle(event.state).as_str())
        .bind(lifecycle_state_name(event.state))
        .bind(i64::try_from(event.sequence).unwrap_or(i64::MAX))
        .bind(if ack_required { 1 } else { 0 })
        .bind(recovery_json)
        .bind(runtime_error_json)
        .bind(messages_json)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(namespace)
        .bind(&event.thread_id)
        .bind(&event.request_id)
        .bind(&event.trace_id)
        .bind(i64::try_from(event.sequence).unwrap_or(i64::MAX))
        .bind(event_lifecycle_name)
        .bind(event_lifecycle_name)
        .execute(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;

        if request_update.rows_affected() == 0 {
            // Refuse to advance the in-memory projection when the cursor or
            // original request trace does not match the durable row.
            // The error path explicitly waits for rollback of the event row
            // before releasing the storage reservation.
            return Err(ClawError::Execution(format!(
                "stale runtime event: lifecycle update or request trace mismatch for {}/{}/{} at sequence {}",
                namespace, event.thread_id, event.request_id, event.sequence
            )));
        }

        if persist_ecc && let Some(cycle) = ecc {
            upsert_ecc_cycle_tx(&mut tx, namespace, cycle).await?;
        }

        Ok(())
        }
        .await;
        match result {
            Ok(()) => tx
                .commit()
                .await
                .map_err(|e| MemoryWriteFailure::Unknown(ClawError::Database(e.to_string()))),
            Err(error) => match tx.rollback().await {
                Ok(()) => Err(MemoryWriteFailure::NotCommitted(error)),
                Err(rollback) => Err(MemoryWriteFailure::Unknown(ClawError::Database(format!(
                    "{error}; rollback failed: {rollback}"
                )))),
            },
        }
    }

    pub async fn get_ecc_cycle(
        &self,
        namespace: &str,
        run_id: &str,
    ) -> Result<Option<EccCycleProjection>, ClawError> {
        get_ecc_cycle_from_pool(&self.pool, namespace, run_id).await
    }

    pub async fn list_ecc_cycles(
        &self,
        namespace: &str,
    ) -> Result<Vec<EccCycleProjection>, ClawError> {
        let rows: Vec<EccCycleRow> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? ORDER BY updated_at DESC LIMIT 10256"
        )))
        .bind(namespace)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        rows.into_iter().map(ecc_cycle_from_row).collect()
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

    /// Load events after a sequence for reconnect and gap compensation.
    pub async fn runtime_events_since(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        after_sequence: u64,
    ) -> Result<Vec<RuntimeEvent>, ClawError> {
        let page = self
            .runtime_events_page(
                namespace,
                thread_id,
                request_id,
                after_sequence,
                (64, 512 * 1024),
            )
            .await?;
        if page.has_more || page.resync_required {
            return Err(ClawError::ResourceLimit(
                "runtime event history requires snapshot resynchronization".to_string(),
            ));
        }
        Ok(page.events)
    }

    /// Read a bounded page and end the read transaction before returning.
    pub async fn runtime_events_page(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        after_sequence: u64,
        limits: (usize, usize),
    ) -> Result<RuntimeEventPage, ClawError> {
        let (max_rows, max_bytes) = limits;
        let max_rows = max_rows.min(64);
        let max_bytes = max_bytes.min(512 * 1024);
        if max_rows == 0 || max_bytes == 0 {
            return Err(ClawError::Config(
                "runtime event page limits must be positive".to_string(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let last: Option<(i64,)> = sqlx::query_as("SELECT last_sequence FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?")
            .bind(namespace).bind(thread_id).bind(request_id).fetch_optional(&mut *tx).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let mut page = RuntimeEventPage {
            events: Vec::new(),
            next_sequence: after_sequence,
            has_more: false,
            resync_required: false,
        };
        let Some((last,)) = last else {
            page.resync_required = true;
            tx.commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            return Ok(page);
        };
        let last = u64::try_from(last)
            .map_err(|_| ClawError::Serialization("invalid runtime sequence".to_string()))?;
        if after_sequence > last {
            page.resync_required = true;
        }
        let mut bytes = 0_usize;
        while !page.resync_required && page.events.len() < max_rows {
            let metadata: Option<(i64, i64)> = sqlx::query_as(
                "SELECT sequence, length(CAST(event AS BLOB)) FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ? AND sequence > ? ORDER BY sequence ASC LIMIT 1",
            ).bind(namespace).bind(thread_id).bind(request_id).bind(i64::try_from(page.next_sequence).unwrap_or(i64::MAX))
                .fetch_optional(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((sequence, length)) = metadata else {
                page.resync_required = page.next_sequence < last;
                break;
            };
            let sequence = u64::try_from(sequence)
                .map_err(|_| ClawError::Serialization("invalid event sequence".to_string()))?;
            let length = usize::try_from(length)
                .map_err(|_| ClawError::Serialization("invalid event length".to_string()))?;
            if sequence != page.next_sequence.saturating_add(1) || length > max_bytes {
                page.resync_required = true;
                break;
            }
            if length > max_bytes.saturating_sub(bytes) {
                page.has_more = true;
                break;
            }
            let (payload,): (String,) = sqlx::query_as("SELECT event FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ? AND sequence = ?")
                .bind(namespace).bind(thread_id).bind(request_id).bind(i64::try_from(sequence).unwrap_or(i64::MAX))
                .fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let event: RuntimeEvent = serde_json::from_str(&payload)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            if event.sequence != sequence
                || event.thread_id != thread_id
                || event.request_id != request_id
            {
                return Err(ClawError::Serialization(
                    "runtime event identity does not match its ledger key".to_string(),
                ));
            }
            bytes += length;
            page.next_sequence = sequence;
            page.events.push(event);
        }
        if !page.resync_required && !page.has_more && page.events.len() == max_rows {
            let (more,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ? AND sequence > ?)")
                .bind(namespace).bind(thread_id).bind(request_id).bind(i64::try_from(page.next_sequence).unwrap_or(i64::MAX))
                .fetch_one(&mut *tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
            page.has_more = more != 0;
            if !page.has_more && page.next_sequence < last {
                page.resync_required = true;
            }
        }
        tx.commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(page)
    }

    pub async fn get_request(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
    ) -> Result<Option<RequestRecord>, ClawError> {
        get_request_from_pool(&self.pool, namespace, thread_id, request_id).await
    }

    /// Mark an interrupted request only while its original identity and
    /// non-terminal state still match the graph observed during startup.
    pub(crate) async fn restore_request_recovery(
        &self,
        owner: &crate::GraphOwner,
        snapshot_fingerprint: &str,
        action: Option<&ActionSummary>,
        error: Option<&RuntimeErrorInfo>,
    ) -> Result<bool, ClawError> {
        let action = action
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let error = error
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        let payload =
            action.as_ref().map_or(0, String::len) + error.as_ref().map_or(0, String::len);
        if payload > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "recovery action exceeds 256 KiB".to_string(),
            ));
        }
        if self.wal_vfs.get().is_some() {
            // Under managed WAL the shared pool has no direct write grant, so
            // the startup recovery projection must run on a managed
            // connection with its own request-accounted reservation.
            use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};
            let (vfs, reservation) = self
                .reserve_managed_request_memory(&owner.trace_id, payload, true, true)
                .await
                .map_err(|error| match error {
                    ManagedEventError::NotCommitted(error)
                    | ManagedEventError::Incomplete(error) => error,
                })?;
            let mut connection = ManagedWalConnection::bind(self.pool.clone(), vfs, reservation)
                .await
                .map_err(|error| {
                    ClawError::Execution(format!(
                        "managed recovery projection bind failed: {error}"
                    ))
                })?;
            let outcome = match connection.parts() {
                Ok((connection, _)) => {
                    let result = sqlx::query(
                        "UPDATE runtime_requests SET state = 'recovery_required', lifecycle_state = 'recovery_required', recovery_action = COALESCE(recovery_action, ?), runtime_error_json = COALESCE(?, runtime_error_json), updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND snapshot_fingerprint = ? AND state NOT IN ('cancelled', 'completed', 'failed') AND lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed')",
                    )
                    .bind(&action)
                    .bind(&error)
                    .bind(chrono::Utc::now().to_rfc3339())
                    .bind(&owner.namespace)
                    .bind(&owner.thread_id)
                    .bind(&owner.request_id)
                    .bind(&owner.trace_id)
                    .bind(snapshot_fingerprint)
                    .execute(connection)
                    .await;
                    match result {
                        Ok(record) => Ok(record.rows_affected() != 0),
                        Err(error) => Err(ClawError::Database(error.to_string())),
                    }
                }
                Err(error) => Err(error),
            };
            return match outcome {
                Ok(updated) => {
                    connection
                        .finish(ManagedWalOutcome::Committed)
                        .await
                        .map_err(|error| {
                            ClawError::Execution(format!(
                                "managed recovery projection finish failed: {error}"
                            ))
                        })?;
                    Ok(updated)
                }
                Err(error) => {
                    connection
                        .finish(ManagedWalOutcome::RolledBack)
                        .await
                        .map_err(|error| {
                            ClawError::Execution(format!(
                                "managed recovery projection finish failed: {error}"
                            ))
                        })?;
                    Err(error)
                }
            };
        }
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            payload,
            true,
            true,
            async {
                let _write_gate = self.runtime_write_gate.lock().await;
                let result = sqlx::query(
                    "UPDATE runtime_requests SET state = 'recovery_required', lifecycle_state = 'recovery_required', recovery_action = COALESCE(recovery_action, ?), runtime_error_json = COALESCE(?, runtime_error_json), updated_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND snapshot_fingerprint = ? AND state NOT IN ('cancelled', 'completed', 'failed') AND lifecycle_state NOT IN ('cancelled', 'completed_pending_ack', 'completed', 'failed')",
                )
                .bind(action)
                .bind(error)
                .bind(chrono::Utc::now().to_rfc3339())
                .bind(&owner.namespace)
                .bind(&owner.thread_id)
                .bind(&owner.request_id)
                .bind(&owner.trace_id)
                .bind(snapshot_fingerprint)
                .execute(&self.pool)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
                Ok(result.rows_affected() != 0)
            },
        )
        .await
    }

    /// Find the unresolved holder of a trusted resource, if present.
    pub async fn dependency_work_for_resource(
        &self,
        resource: &str,
    ) -> Result<Option<DependencyWorkRecord>, ClawError> {
        let row: Option<DependencyWorkRow> = sqlx::query_as("SELECT namespace, thread_id, request_id, trace_id, call_id, deadline_utc, status FROM runtime_dependency_work WHERE resource = ? AND (status IS NULL OR status != 'completed')")
            .bind(resource).fetch_optional(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        row.map(
            |(namespace, thread_id, request_id, trace_id, call_id, deadline, status)| {
                if !matches!(status.as_str(), "prepared" | "uncertain") {
                    return Err(ClawError::Serialization(
                        "invalid dependency work status".to_string(),
                    ));
                }
                let deadline_utc = chrono::DateTime::parse_from_rfc3339(&deadline)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?
                    .with_timezone(&chrono::Utc);
                Ok(DependencyWorkRecord {
                    owner: crate::GraphOwner {
                        namespace,
                        thread_id,
                        request_id,
                        trace_id,
                    },
                    call_id,
                    resource: resource.to_string(),
                    deadline_utc,
                    uncertain: status == "uncertain",
                })
            },
        )
        .transpose()
    }

    /// Load tool isolation without materializing an unbounded result set.
    pub(crate) async fn tool_recovery_page(
        &self,
        after: Option<&str>,
        max_rows: usize,
        max_bytes: usize,
    ) -> Result<ToolRecoveryPage, ClawError> {
        if max_rows == 0 || max_rows > 64 || max_bytes == 0 || max_bytes > 1024 * 1024 {
            return Err(ClawError::Config(
                "invalid tool recovery page limit".to_string(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let count = i64::try_from(max_rows + 1).unwrap_or(i64::MAX);
        let metadata: Vec<(i64, i64)> = if let Some(after) = after {
            sqlx::query_as("SELECT rowid, length(CAST(tool_name AS BLOB)) FROM runtime_tool_recovery WHERE tool_name > ? ORDER BY tool_name LIMIT ?")
                .bind(after).bind(count).fetch_all(&mut *tx).await
        } else {
            sqlx::query_as("SELECT rowid, length(CAST(tool_name AS BLOB)) FROM runtime_tool_recovery ORDER BY tool_name LIMIT ?")
                .bind(count).fetch_all(&mut *tx).await
        }.map_err(|error| ClawError::Database(error.to_string()))?;
        let mut records = Vec::new();
        let mut used = 0_usize;
        for (rowid, length) in metadata.iter().take(max_rows) {
            let length = usize::try_from(*length).map_err(|_| {
                ClawError::Serialization("invalid tool recovery name length".to_string())
            })?;
            if length == 0 || length > 256 * 1024 || length > max_bytes {
                return Err(ClawError::ResourceLimit(
                    "tool recovery record exceeds page limits".to_string(),
                ));
            }
            if used.saturating_add(length) > max_bytes {
                break;
            }
            let (tool_name, isolated): (String, i64) = sqlx::query_as(
                "SELECT tool_name, isolated FROM runtime_tool_recovery WHERE rowid = ?",
            )
            .bind(rowid)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            if tool_name.trim().is_empty() || !matches!(isolated, 0 | 1) {
                return Err(ClawError::Serialization(
                    "invalid tool recovery record".to_string(),
                ));
            }
            used += length;
            records.push(crate::execution::ToolRecoveryCheckpoint {
                tool_name,
                isolated: isolated == 1,
            });
        }
        let has_more = records.len() < metadata.len();
        let next_cursor = records.last().map(|record| record.tool_name.clone());
        tx.commit()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(ToolRecoveryPage {
            records,
            next_cursor,
            has_more,
        })
    }

    /// Read the latest accepted identity in a thread, including retired ACK receipts.
    pub(crate) async fn get_latest_request(
        &self,
        namespace: &str,
        thread_id: &str,
    ) -> Result<Option<RequestRecord>, ClawError> {
        let run_id: Option<String> = sqlx::query_scalar(
            "SELECT run_id FROM (SELECT run_id, created_at AS accepted_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? UNION ALL SELECT run_id, accepted_at FROM runtime_request_receipts WHERE namespace = ? AND thread_id = ?) ORDER BY accepted_at DESC, run_id DESC LIMIT 1",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(namespace)
        .bind(thread_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        match run_id {
            Some(run_id) => self.get_request_by_run(namespace, &run_id).await,
            None => Ok(None),
        }
    }

    /// Find a durable request by its stable run identity for reconnects after
    /// the presentation process has restarted.
    pub async fn get_request_by_run(
        &self,
        namespace: &str,
        run_id: &str,
    ) -> Result<Option<RequestRecord>, ClawError> {
        let row: Option<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, runtime_error_json, messages, created_at, updated_at, budget_json, dedupe_expires_at FROM runtime_requests WHERE namespace = ? AND run_id = ?",
        )
        .bind(namespace)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let Some(row) = row else {
            let receipt = sqlx::query(RECEIPT_BY_RUN)
                .bind(namespace)
                .bind(run_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            return receipt.as_ref().map(request_from_receipt).transpose();
        };
        let mut record = request_from_row(row)?;
        record.ecc = self.get_ecc_cycle(namespace, &record.run_id).await?;
        Ok(Some(record))
    }

    pub(crate) async fn graph_retention_tracked(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
    ) -> Result<bool, ClawError> {
        let row: Option<(Option<String>,)> = sqlx::query_as(
            "SELECT graph_gc FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        match row {
            Some((Some(progress),)) => {
                let progress: GraphGc = serde_json::from_str(&progress)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                Ok(
                    matches!(progress, GraphGc::Tracking { store_id } if self.retention.get().is_some_and(|context| context.store_id == store_id)),
                )
            }
            Some((None,)) => Ok(false),
            None => Err(ClawError::NotFound(format!(
                "request {namespace}/{thread_id}/{request_id}"
            ))),
        }
    }

    /// List durable requests that have not reached a terminal lifecycle state.
    pub async fn list_active_requests(
        &self,
        namespace: &str,
    ) -> Result<Vec<RequestRecord>, ClawError> {
        let rows: Vec<RequestRow> = sqlx::query_as(
            "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, runtime_error_json, messages, created_at, updated_at, budget_json, dedupe_expires_at FROM runtime_requests WHERE namespace = ? AND lifecycle_state NOT IN ('cancelled', 'completed', 'failed') ORDER BY updated_at DESC",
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

    /// Compact an acknowledged request and remove a bounded page of events.
    pub async fn delete_runtime_event_details(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
    ) -> Result<(), ClawError> {
        if self.managed_wal_enabled() {
            return Err(ClawError::Execution(
                "managed event cleanup requires the original control permit".to_string(),
            ));
        }
        with_memory_reservation(
            self.storage_limiter.get().map(AsRef::as_ref),
            1024 * 1024,
            true,
            false,
            self.delete_runtime_event_details_unreserved(namespace, thread_id, request_id),
        )
        .await
    }

    pub(crate) async fn delete_runtime_event_details_with_control(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        trace_id: &str,
        _permit: &crate::budget::ActivePermit,
    ) -> Result<(), ManagedEventError> {
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome};

        if trace_id.trim().is_empty() {
            return Err(ManagedEventError::NotCommitted(ClawError::Config(
                "request trace must not be empty".to_string(),
            )));
        }
        let _write_gate = self.runtime_write_gate.lock().await;
        let (vfs, reservation) = self
            .reserve_managed_request_memory(trace_id, 1024 * 1024, true, false)
            .await?;
        let mut connection = ManagedWalConnection::bind(self.pool.clone(), vfs, reservation)
            .await
            .map_err(ManagedEventError::Incomplete)?;
        let outcome = match connection.parts() {
            Ok((connection, _)) => {
                Self::delete_runtime_event_details_on_connection(
                    connection,
                    namespace,
                    thread_id,
                    request_id,
                    Some(trace_id),
                )
                .await
            }
            Err(error) => Err(MemoryWriteFailure::Unknown(error)),
        };
        match outcome {
            Ok(()) => connection
                .finish(ManagedWalOutcome::Committed)
                .await
                .map_err(ManagedEventError::Incomplete),
            Err(MemoryWriteFailure::NotCommitted(error)) => {
                connection
                    .finish(ManagedWalOutcome::RolledBack)
                    .await
                    .map_err(ManagedEventError::Incomplete)?;
                Err(ManagedEventError::NotCommitted(error))
            }
            Err(MemoryWriteFailure::Unknown(error)) => Err(ManagedEventError::Incomplete(
                connection.discard(error).await,
            )),
        }
    }

    async fn delete_runtime_event_details_unreserved(
        &self,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
    ) -> Result<(), ClawError> {
        let _write_gate = self.runtime_write_gate.lock().await;
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|e| ClawError::Database(e.to_string()))?;
        Self::delete_runtime_event_details_on_connection(
            &mut connection,
            namespace,
            thread_id,
            request_id,
            None,
        )
        .await
        .map_err(MemoryWriteFailure::into_error)
    }

    async fn delete_runtime_event_details_on_connection(
        connection: &mut sqlx::SqliteConnection,
        namespace: &str,
        thread_id: &str,
        request_id: &str,
        expected_trace: Option<&str>,
    ) -> Result<(), MemoryWriteFailure> {
        let mut tx = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| MemoryWriteFailure::Unknown(ClawError::Database(error.to_string())))?;
        let result: Result<(), ClawError> = async {
        // Read the original request payload while it is still available so
        // the tombstone can retain only a bounded digest for conflict checks.
        let lengths: Option<RuntimeCompactionLengths> = sqlx::query_as("SELECT length(CAST(user_message AS BLOB)), length(CAST(input_parts AS BLOB)), length(CAST(tool_profile AS BLOB)), length(CAST(messages AS BLOB)), lifecycle_state, ack_required, recovery_action IS NOT NULL, trace_id FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?")
            .bind(namespace).bind(thread_id).bind(request_id).fetch_optional(&mut *tx).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((a, b, c, d, state, ack_required, recovery_required, trace_id)) = lengths else {
            return Err(ClawError::NotFound("request to compact".to_string()));
        };
        if expected_trace.is_some_and(|expected| expected != trace_id) {
            return Err(ClawError::Execution("request trace changed before event cleanup".to_string()));
        }
        if state != "completed" || ack_required != 0 || recovery_required != 0 {
            return Err(ClawError::Execution(
                "only an acknowledged completed request can be compacted".to_string(),
            ));
        }
        let lengths = [a, b, c, d];
        if lengths.iter().any(|length| !(0..=262_144).contains(length)) {
            return Err(ClawError::ResourceLimit(
                "request compaction field exceeds 256 KiB".to_string(),
            ));
        }
        let mut budget = crate::checkpoint::CollectionBudget::new();
        let bytes = usize::try_from(lengths.into_iter().sum::<i64>())
            .map_err(|_| ClawError::Serialization("invalid request field size".to_string()))?;
        if !budget.consume_bytes(bytes) {
            return Err(ClawError::ResourceLimit(
                "request compaction exceeds batch byte limit".to_string(),
            ));
        }
        let original: Option<RuntimeCompactionRow> = sqlx::query_as(
            "SELECT user_message, input_parts, tool_profile, messages, recovery_action FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ClawError::Database(e.to_string()))?;
        let (user_message, input_parts_json, tool_profile_json, messages_json, recovery_action) =
            original.ok_or_else(|| ClawError::NotFound("request to compact".to_string()))?;
        let (input_parts, skill_invocations, tool_call) = decode_request_input(&input_parts_json)?;
        // Recognize a tombstone by its complete compact row shape so user text
        // cannot impersonate an acknowledged digest.
        let already_compacted = input_parts.is_empty()
            && skill_invocations.is_none()
            && tool_call.is_none()
            && tool_profile_json == "{}"
            && messages_json == "[]"
            && recovery_action.is_none()
            && acknowledged_payload_digest(&user_message).is_some();
        let tombstone = if already_compacted {
            user_message
        } else {
            format!(
                "{ACK_TOMBSTONE_PREFIX}{}",
                request_input_digest_with_tool(&user_message, &input_parts, skill_invocations.as_deref(), tool_call.as_ref())?
            )
        };
        if !budget.consume_bytes(bytes) {
            return Err(ClawError::ResourceLimit(
                "request compaction exceeds batch byte limit".to_string(),
            ));
        }

        // The request row remains the compact idempotency/replay tombstone.
        // Runtime events are presentation details and must not duplicate the
        // complete response after ACK.
        let _ =
            delete_runtime_events_bounded(&mut tx, namespace, thread_id, request_id, &mut budget)
                .await?;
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
        Ok(())
        }.await;
        match result {
            Ok(()) => tx.commit().await.map_err(|error| {
                MemoryWriteFailure::Unknown(ClawError::Database(error.to_string()))
            }),
            Err(error) => match tx.rollback().await {
                Ok(()) => Err(MemoryWriteFailure::NotCommitted(error)),
                Err(rollback) => Err(MemoryWriteFailure::Unknown(ClawError::Database(format!(
                    "{error}; rollback failed: {rollback}"
                )))),
            },
        }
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
        self.pool.set_connect_options(SqliteConnectOptions::new());
        self.lifecycle_guard.lock().await.take();
    }
}

#[async_trait::async_trait]
impl crate::execution::ToolRecoveryStore for SessionManager {
    async fn save_tool_recovery(
        &self,
        checkpoint: &crate::execution::ToolRecoveryCheckpoint,
    ) -> Result<(), ClawError> {
        with_memory_reservation(self.storage_limiter.get().map(AsRef::as_ref), checkpoint.tool_name.len(), checkpoint.isolated, true, async {
        if checkpoint.tool_name.trim().is_empty() || checkpoint.tool_name.len() > 256 * 1024 {
            return Err(ClawError::Config("invalid tool recovery name".to_string()));
        }
        let _write_gate = self.runtime_write_gate.lock().await;
        // Once a tool has required isolation, preserve that fact across restarts.
        // A new process must prove health again before opening the tool.
        sqlx::query("INSERT INTO runtime_tool_recovery (tool_name, isolated) VALUES (?, ?) ON CONFLICT(tool_name) DO UPDATE SET isolated = MAX(runtime_tool_recovery.isolated, excluded.isolated)")
            .bind(&checkpoint.tool_name).bind(if checkpoint.isolated { 1_i64 } else { 0_i64 })
            .execute(&self.pool).await.map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
        }).await
    }
}

async fn with_memory_reservation<T>(
    limiter: Option<&dyn claw_api::storage_budget::StorageLimiter>,
    payload_bytes: usize,
    recovery: bool,
    database_growth: bool,
    operation: impl std::future::Future<Output = Result<T, ClawError>>,
) -> Result<T, ClawError> {
    use claw_api::storage_budget::with_storage_reservation;
    let demands = memory_storage_demands(payload_bytes, recovery, database_growth);
    with_storage_reservation(limiter, &demands, operation).await
}

async fn write_session_messages(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    messages: &str,
    owner: Option<&crate::GraphOwner>,
    managed: bool,
) -> Result<management::ManagementSuccess<()>, MemoryWriteFailure> {
    let namespace = owner.map(|owner| owner.namespace.as_str());
    let thread_id = owner.map(|owner| owner.thread_id.as_str());
    let request_id = owner.map(|owner| owner.request_id.as_str());
    let trace_id = owner.map(|owner| owner.trace_id.as_str());
    let updated_at = chrono::Utc::now().to_rfc3339();
    // A legacy session and its original requests both start with NULL. The
    // first write (or recreation) gives the history a fresh, opaque identity.
    let result = management::management_statement!(
        connection,
        managed,
        sqlx::query(
            "UPDATE sessions SET messages = ?, updated_at = ?, history_version = randomblob(16)
             WHERE id = ? AND (? IS NULL OR EXISTS(
                 SELECT 1 FROM runtime_requests r
                 WHERE r.namespace = ? AND r.thread_id = sessions.id AND r.thread_id = ?
                   AND r.request_id = ? AND r.trace_id = ?
                   AND r.lifecycle_state IN ('accepted', 'running') AND r.recovery_action IS NULL
                   AND r.history_version IS sessions.history_version
             ))",
        )
        .bind(messages)
        .bind(updated_at)
        .bind(id)
        .bind(namespace)
        .bind(namespace)
        .bind(thread_id)
        .bind(request_id)
        .bind(trace_id),
        |error: sqlx::Error| ClawError::Database(error.to_string())
    );
    if result.rows_affected() == 0 {
        let Some(owner) = owner else {
            return Ok(management::ManagementSuccess::Committed(Err(
                ClawError::NotFound(id.to_string()),
            )));
        };
        // Explicit commands publish their own durable result and ACK. A competing
        // history write must neither replace the winning history nor turn an
        // executed command into a failed action. Recheck the exact active owner.
        let outcome = explicit_history_conflict(connection, owner).await;
        return Ok(management::ManagementSuccess::Committed(outcome));
    }
    Ok(management::ManagementSuccess::Committed(Ok(())))
}

async fn explicit_history_conflict(
    connection: &mut sqlx::SqliteConnection,
    owner: &crate::GraphOwner,
) -> Result<(), ClawError> {
    let input: Option<String> = sqlx::query_scalar(
        "SELECT r.input_parts FROM runtime_requests r JOIN sessions s ON s.id = r.thread_id
         WHERE r.namespace = ? AND r.thread_id = ? AND r.request_id = ? AND r.trace_id = ?
           AND r.lifecycle_state IN ('accepted', 'running') AND r.recovery_action IS NULL
           AND r.history_version IS NOT s.history_version",
    )
    .bind(&owner.namespace)
    .bind(&owner.thread_id)
    .bind(&owner.request_id)
    .bind(&owner.trace_id)
    .fetch_optional(connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    if let Some(input) = input {
        let (_, skills, call) = decode_request_input(&input)?;
        if skills.is_some() || call.is_some() {
            return Ok(());
        }
    }
    Err(ClawError::Execution(
        "session history changed or request is no longer active; reload the thread".to_string(),
    ))
}

fn memory_storage_demands(
    payload_bytes: usize,
    recovery: bool,
    database_growth: bool,
) -> Vec<claw_api::storage_budget::StorageDemand> {
    use claw_api::storage_budget::{StorageClass, StorageDemand};
    let payload = u64::try_from(payload_bytes).unwrap_or(u64::MAX);
    let mut demands = Vec::with_capacity(2);
    if database_growth {
        demands.push(StorageDemand {
            class: StorageClass::MemoryDatabase,
            bytes: payload.saturating_mul(4).saturating_add(256 * 1024),
        });
    }
    demands.push(StorageDemand {
        class: if recovery {
            StorageClass::MemoryWalRecovery
        } else {
            StorageClass::MemoryWal
        },
        bytes: payload.saturating_mul(8).saturating_add(512 * 1024),
    });
    demands
}

pub(crate) fn runtime_event_uses_recovery(
    state: RunLifecycleState,
    kind: &RuntimeEventKind,
) -> bool {
    matches!(
        state,
        RunLifecycleState::RecoveryRequired
            | RunLifecycleState::Cancelling
            | RunLifecycleState::Cancelled
            | RunLifecycleState::CompletedPendingAck
            | RunLifecycleState::Completed
            | RunLifecycleState::Failed
    ) || matches!(
        kind,
        RuntimeEventKind::ToolCompleted { .. } | RuntimeEventKind::ConfirmationRequired { .. }
    )
}

async fn get_agent_from_connection(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<Option<PersistedAgent>, ClawError> {
    let row: Option<AgentRow> = sqlx::query_as(
        "SELECT id, name, status, model, archived, created_at, updated_at, tool_profile FROM agents WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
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

async fn get_session_from_connection(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<Option<Session>, ClawError> {
    let row: Option<SessionRow> = sqlx::query_as(
        "SELECT id, name, created_at, updated_at, messages, pinned, tags, archived, agent_id FROM sessions WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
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
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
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

async fn get_ecc_cycle_from_pool(
    pool: &SqlitePool,
    namespace: &str,
    run_id: &str,
) -> Result<Option<EccCycleProjection>, ClawError> {
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    get_ecc_cycle_from_connection(&mut connection, namespace, run_id).await
}

async fn get_ecc_cycle_from_connection(
    connection: &mut sqlx::SqliteConnection,
    namespace: &str,
    run_id: &str,
) -> Result<Option<EccCycleProjection>, ClawError> {
    let row: Option<EccCycleRow> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {ECC_CYCLE_SELECT} FROM ecc_cycles WHERE namespace = ? AND run_id = ?"
    )))
    .bind(namespace)
    .bind(run_id)
    .fetch_optional(connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    row.map(ecc_cycle_from_row).transpose()
}

async fn get_request_from_pool(
    pool: &SqlitePool,
    namespace: &str,
    thread_id: &str,
    request_id: &str,
) -> Result<Option<RequestRecord>, ClawError> {
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    get_request_from_connection(&mut connection, namespace, thread_id, request_id).await
}

async fn get_request_from_connection(
    connection: &mut sqlx::SqliteConnection,
    namespace: &str,
    thread_id: &str,
    request_id: &str,
) -> Result<Option<RequestRecord>, ClawError> {
    let row: Option<RequestRow> = sqlx::query_as(
        "SELECT namespace, thread_id, request_id, user_message, input_parts, trace_id, snapshot_fingerprint, agent_id, tool_profile, run_id, state, lifecycle_state, last_sequence, ack_required, recovery_action, runtime_error_json, messages, created_at, updated_at, budget_json, dedupe_expires_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
    )
    .bind(namespace)
    .bind(thread_id)
    .bind(request_id)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    let Some(row) = row else {
        let receipt = sqlx::query(RECEIPT_BY_ID)
            .bind(namespace)
            .bind(thread_id)
            .bind(request_id)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        return receipt.as_ref().map(request_from_receipt).transpose();
    };
    let mut record = request_from_row(row)?;
    record.ecc = get_ecc_cycle_from_connection(connection, namespace, &record.run_id).await?;
    Ok(Some(record))
}

fn match_request_replay(
    record: RequestRecord,
    claim: &ManagedRequestClaim,
) -> Result<RequestStart, ClawError> {
    if request_payload_matches_with_tool(
        &record,
        &claim.user_message,
        &claim.input_parts,
        claim.skill_invocations.as_deref(),
        claim.tool_call.as_ref(),
    ) {
        Ok(RequestStart::Existing(record))
    } else {
        Err(ClawError::IdempotencyConflict {
            thread_id: claim.thread_id.clone(),
            request_id: claim.request_id.clone(),
        })
    }
}

async fn release_unclaimed_tail(
    limiter: &dyn claw_api::storage_budget::StorageLimiter,
    trace_id: &str,
) -> Result<(), ClawError> {
    limiter
        .release_request_tail(trace_id)
        .await
        .map_err(|error| {
            ClawError::Execution(format!(
                "uncommitted request retains its storage reservation: {error}"
            ))
        })
}

async fn claim_setup_error(
    limiter: &dyn claw_api::storage_budget::StorageLimiter,
    trace_id: &str,
    error: ClawError,
) -> RequestClaimError {
    match release_unclaimed_tail(limiter, trace_id).await {
        Ok(()) => RequestClaimError::Rejected(error),
        Err(cleanup) => {
            RequestClaimError::incomplete(ClawError::Execution(format!("{error}; {cleanup}")))
        }
    }
}

enum MemoryWriteFailure {
    NotCommitted(ClawError),
    Unknown(ClawError),
}

impl MemoryWriteFailure {
    fn into_error(self) -> ClawError {
        match self {
            Self::NotCommitted(error) | Self::Unknown(error) => error,
        }
    }
}

impl From<ClawError> for MemoryWriteFailure {
    fn from(error: ClawError) -> Self {
        Self::NotCommitted(error)
    }
}

async fn with_memory_write_reservation<T>(
    limiter: Option<&dyn claw_api::storage_budget::StorageLimiter>,
    payload_bytes: usize,
    recovery: bool,
    database_growth: bool,
    operation: impl std::future::Future<Output = Result<T, MemoryWriteFailure>>,
) -> Result<T, ClawError> {
    use claw_api::storage_budget::{StorageWriteOutcome, with_storage_reservation_outcome};
    let demands = memory_storage_demands(payload_bytes, recovery, database_growth);
    with_storage_reservation_outcome(limiter, &demands, async {
        match operation.await {
            Ok(value) => StorageWriteOutcome::Committed(value),
            Err(MemoryWriteFailure::NotCommitted(error)) => StorageWriteOutcome::RolledBack(error),
            Err(MemoryWriteFailure::Unknown(error)) => StorageWriteOutcome::Uncertain(error),
        }
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExplicitRequestInput {
    version: u32,
    parts: Vec<ContentPart>,
    #[serde(default)]
    skill_invocations: Option<Vec<claw_api::SkillInvocation>>,
    #[serde(default)]
    tool_call: Option<claw_api::ToolCall>,
}

pub(crate) fn normalize_tool_call(
    call: &claw_api::ToolCall,
) -> Result<claw_api::ToolCall, ClawError> {
    for (field, value) in [
        ("tool call id", &call.id),
        ("tool name", &call.function.name),
    ] {
        if value.is_empty()
            || value.len() > 256
            || value.trim() != value
            || value.chars().any(char::is_control)
        {
            return Err(ClawError::Config(format!(
                "{field} must contain 1-256 non-control bytes"
            )));
        }
    }
    claw_api::budget::serialized_json_size(call, 256 * 1024)?;
    let arguments: serde_json::Value = serde_json::from_str(&call.function.arguments)
        .map_err(|error| ClawError::Serialization(format!("invalid tool arguments: {error}")))?;
    if !arguments.is_object() {
        return Err(ClawError::Config(
            "tool arguments must be a JSON object".into(),
        ));
    }
    let mut normalized = call.clone();
    normalized.function.arguments = serde_json::to_string(&arguments)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    Ok(normalized)
}

fn encode_request_input_with_tool(
    parts: &[ContentPart],
    skills: Option<&[claw_api::SkillInvocation]>,
    tool_call: Option<&claw_api::ToolCall>,
) -> Result<String, ClawError> {
    let Some(call) = tool_call else {
        return encode_request_input(parts, skills);
    };
    if skills.is_some() {
        return Err(ClawError::Config(
            "explicit request modes are mutually exclusive".into(),
        ));
    }
    #[derive(Serialize)]
    struct Input<'a> {
        version: u32,
        parts: &'a [ContentPart],
        tool_call: claw_api::ToolCall,
    }
    let input = Input {
        version: 3,
        parts,
        tool_call: normalize_tool_call(call)?,
    };
    claw_api::budget::serialized_json_size(&input, 256 * 1024)?;
    serde_json::to_string(&input).map_err(|error| ClawError::Serialization(error.to_string()))
}

fn encode_request_input(
    parts: &[ContentPart],
    skills: Option<&[claw_api::SkillInvocation]>,
) -> Result<String, ClawError> {
    #[derive(Serialize)]
    struct Input<'a> {
        version: u32,
        parts: &'a [ContentPart],
        skill_invocations: &'a [claw_api::SkillInvocation],
    }
    match skills {
        Some(skills) => {
            claw_api::skill::validate_invocations(skills)?;
            let input = Input {
                version: 3,
                parts,
                skill_invocations: skills,
            };
            claw_api::budget::serialized_json_size(&input, 256 * 1024)?;
            serde_json::to_string(&input)
                .map_err(|error| ClawError::Serialization(error.to_string()))
        }
        None => {
            claw_api::budget::serialized_json_size(parts, 256 * 1024)?;
            serde_json::to_string(parts)
                .map_err(|error| ClawError::Serialization(error.to_string()))
        }
    }
}

type StoredRequestInput = (
    Vec<ContentPart>,
    Option<Vec<claw_api::SkillInvocation>>,
    Option<claw_api::ToolCall>,
);

fn decode_request_input(input: &str) -> Result<StoredRequestInput, ClawError> {
    if input.len() > 256 * 1024 {
        return Err(ClawError::ResourceLimit(
            "request input exceeds 256 KiB".into(),
        ));
    }
    if input.trim_start().starts_with('[') {
        return serde_json::from_str(input)
            .map(|parts| (parts, None, None))
            .map_err(|error| ClawError::Serialization(error.to_string()));
    }
    let input: ExplicitRequestInput =
        serde_json::from_str(input).map_err(|error| ClawError::Serialization(error.to_string()))?;
    if input.version != 3 {
        return Err(ClawError::Serialization(
            "unsupported request input version".into(),
        ));
    }
    match (&input.skill_invocations, &input.tool_call) {
        (Some(skills), None) => claw_api::skill::validate_invocations(skills)?,
        (None, Some(call)) => {
            if normalize_tool_call(call)? != *call {
                return Err(ClawError::Serialization(
                    "stored tool arguments are not canonical".into(),
                ));
            }
        }
        _ => {
            return Err(ClawError::Serialization(
                "missing or mixed explicit request mode".into(),
            ));
        }
    }
    Ok((input.parts, input.skill_invocations, input.tool_call))
}

pub(crate) fn request_input_digest_with_tool(
    user_message: &str,
    parts: &[ContentPart],
    skills: Option<&[claw_api::SkillInvocation]>,
    tool_call: Option<&claw_api::ToolCall>,
) -> Result<String, ClawError> {
    let Some(call) = tool_call else {
        return request_input_digest(user_message, parts, skills);
    };
    let mut hasher = Sha256::new();
    hasher.update(b"single-tool-request\0");
    hasher.update(user_message.as_bytes());
    hasher.update([0_u8]);
    hasher.update(encode_request_input_with_tool(&[], skills, Some(call))?.as_bytes());
    // Hash original part identities so saving an image never changes the request digest.
    for part in parts {
        let identity = match part {
            ContentPart::ImageRef {
                original_sha256, ..
            } => {
                if original_sha256.len() != 64
                    || !original_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(ClawError::Serialization(
                        "invalid original image digest".into(),
                    ));
                }
                original_sha256.to_ascii_lowercase()
            }
            _ => {
                claw_api::budget::serialized_json_size(part, 256 * 1024)?;
                let encoded = serde_json::to_vec(part)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                format!("{:x}", Sha256::digest(encoded))
            }
        };
        hasher.update([0_u8]);
        hasher.update(identity.as_bytes());
    }
    let digest = format!("{:x}", hasher.finalize());
    if parts.iter().any(|part| matches!(part, ContentPart::ImageRef { request_sha256, .. } if request_sha256 != &digest)) {
        return Err(ClawError::Serialization("stored media does not match the complete tool request".into()));
    }
    Ok(digest)
}

pub(crate) fn request_input_digest(
    user_message: &str,
    input_parts: &[ContentPart],
    invocations: Option<&[claw_api::SkillInvocation]>,
) -> Result<String, ClawError> {
    let mut stored_digest = None;
    for part in input_parts {
        if let ContentPart::ImageRef { request_sha256, .. } = part {
            if request_sha256.len() != 64
                || !request_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                || stored_digest.is_some_and(|digest| digest != request_sha256)
            {
                return Err(ClawError::Serialization(
                    "invalid or conflicting stored request media digest".into(),
                ));
            }
            stored_digest = Some(request_sha256);
        }
    }
    if let Some(digest) = stored_digest {
        return Ok(digest.clone());
    }
    let mut hasher = Sha256::new();
    hasher.update(user_message.as_bytes());
    hasher.update([0_u8]);
    hasher.update(encode_request_input(input_parts, invocations)?.as_bytes());
    Ok(format!("{:x}", hasher.finalize()))
}

fn serialize_budget_checkpoint(
    checkpoint: &claw_api::budget::BudgetCheckpoint,
) -> Result<String, ClawError> {
    checkpoint.limits.validate().map_err(ClawError::Config)?;
    if let Some(context) = checkpoint.agent_context_budget {
        context
            .validate()
            .map_err(|error| ClawError::Config(error.to_string()))?;
    }
    let duration_ms = i64::try_from(checkpoint.limits.run.max_duration_ms)
        .map_err(|_| ClawError::Config("budget duration is too large".to_string()))?;
    let deadline = checkpoint
        .received_at_utc
        .checked_add_signed(chrono::Duration::milliseconds(duration_ms))
        .ok_or_else(|| ClawError::Config("budget deadline is out of range".to_string()))?;
    if checkpoint.checkpointed_at_utc < checkpoint.received_at_utc
        || checkpoint.deadline_utc != deadline
    {
        return Err(ClawError::Config(
            "invalid budget checkpoint times".to_string(),
        ));
    }
    let encoded = serde_json::to_string(checkpoint)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    if encoded.len() > 256 * 1024 {
        return Err(ClawError::ResourceLimit(
            "budget checkpoint exceeds 256 KiB".to_string(),
        ));
    }
    Ok(encoded)
}

pub(crate) fn validate_budget_advance(
    old: &claw_api::budget::BudgetCheckpoint,
    checkpoint: &claw_api::budget::BudgetCheckpoint,
) -> Result<(), ClawError> {
    let old_usage = old.usage;
    let usage = checkpoint.usage;
    if old.received_at_utc != checkpoint.received_at_utc
        || old.deadline_utc != checkpoint.deadline_utc
        || old.limits != checkpoint.limits
        || (old.cancelled && !checkpoint.cancelled)
        || (old.read_only && !checkpoint.read_only)
        || old.checkpointed_at_utc > checkpoint.checkpointed_at_utc
        || old_usage.provider_calls > usage.provider_calls
        || old_usage.tool_calls > usage.tool_calls
        || old_usage.tool_output_bytes > usage.tool_output_bytes
        || old_usage.reflection_rounds > usage.reflection_rounds
        || old_usage.compactions > usage.compactions
        || old_usage.elapsed_ms > usage.elapsed_ms
    {
        return Err(ClawError::Execution(
            "request budget update would reset its deadline or consumed resources".to_string(),
        ));
    }
    Ok(())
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
        runtime_error_json,
        messages,
        created_at,
        updated_at,
        budget_json,
        dedupe_expires_at,
    } = row;
    let tool_profile = serde_json::from_str(&tool_profile)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    let (input_parts, skill_invocations, tool_call) = decode_request_input(&input_parts)?;
    let budget: Option<claw_api::budget::BudgetCheckpoint> = budget_json
        .map(|value| {
            serde_json::from_str(&value)
                .map_err(|error| ClawError::Serialization(error.to_string()))
        })
        .transpose()?;
    if let Some(context) = budget
        .as_ref()
        .and_then(|budget| budget.agent_context_budget)
    {
        context
            .validate()
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
    }
    Ok(RequestRecord {
        namespace,
        thread_id,
        request_id,
        user_message,
        input_parts,
        skill_invocations,
        tool_call,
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
        error: runtime_error_json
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
        budget,
        dedupe_expires_at: dedupe_expiry(dedupe_expires_at)?,
    })
}

fn dedupe_expiry(value: Option<i64>) -> Result<Option<chrono::DateTime<chrono::Utc>>, ClawError> {
    value
        .map(|seconds| {
            chrono::DateTime::from_timestamp(seconds, 0).ok_or_else(|| {
                ClawError::Serialization("invalid request deduplication expiry".to_string())
            })
        })
        .transpose()
}

fn request_from_receipt(row: &sqlx::sqlite::SqliteRow) -> Result<RequestRecord, ClawError> {
    use sqlx::{FromRow, Row};
    let expires_at: i64 = row
        .try_get("expires_at")
        .map_err(|error| ClawError::Database(error.to_string()))?;
    if chrono::Utc::now().timestamp() >= expires_at {
        return Err(ClawError::Execution(
            "request replay window expired".to_string(),
        ));
    }
    let record =
        RequestRow::from_row(row).map_err(|error| ClawError::Database(error.to_string()))?;
    if acknowledged_payload_digest(&record.user_message).is_none() {
        return Err(ClawError::Serialization(
            "invalid request receipt digest".to_string(),
        ));
    }
    request_from_row(record)
}

async fn retention_row_matches(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    owner: &crate::GraphOwner,
    run_id: &str,
    progress: &str,
) -> Result<bool, ClawError> {
    let (count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ? AND run_id = ? AND graph_gc = ? AND lifecycle_state = 'completed' AND ack_required = 0 AND recovery_action IS NULL AND NOT EXISTS (SELECT 1 FROM runtime_dependency_work WHERE runtime_dependency_work.namespace = runtime_requests.namespace AND runtime_dependency_work.thread_id = runtime_requests.thread_id AND runtime_dependency_work.request_id = runtime_requests.request_id AND (runtime_dependency_work.status IS NULL OR runtime_dependency_work.status != 'completed')) AND NOT EXISTS (SELECT 1 FROM ecc_cycles WHERE ecc_cycles.namespace = runtime_requests.namespace AND ecc_cycles.run_id = runtime_requests.run_id AND (ecc_cycles.review_status IS NULL OR ecc_cycles.review_status NOT IN ('approved', 'rejected', 'not_required') OR ecc_cycles.stage IS NULL OR ecc_cycles.stage NOT IN ('observed', 'corrected', 'verified', 'closed')))",
    )
    .bind(&owner.namespace)
    .bind(&owner.thread_id)
    .bind(&owner.request_id)
    .bind(&owner.trace_id)
    .bind(run_id)
    .bind(progress)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    Ok(count == 1)
}

async fn delete_runtime_events_bounded(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    namespace: &str,
    thread_id: &str,
    request_id: &str,
    budget: &mut crate::checkpoint::CollectionBudget,
) -> Result<bool, ClawError> {
    for _ in 0..256 {
        let next: Option<(i64, i64)> = sqlx::query_as("SELECT sequence, length(CAST(event AS BLOB)) FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ? ORDER BY sequence LIMIT 1")
            .bind(namespace).bind(thread_id).bind(request_id).fetch_optional(&mut **tx).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((sequence, length)) = next else {
            return Ok(true);
        };
        let length = usize::try_from(length)
            .map_err(|_| ClawError::Serialization("invalid event size".to_string()))?;
        if length > 256 * 1024 {
            return Err(ClawError::ResourceLimit(
                "runtime event exceeds 256 KiB".to_string(),
            ));
        }
        if !budget.consume_bytes(length) {
            return Ok(false);
        }
        sqlx::query("DELETE FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ? AND sequence = ?")
            .bind(namespace).bind(thread_id).bind(request_id).bind(sequence).execute(&mut **tx).await
            .map_err(|error| ClawError::Database(error.to_string()))?;
    }
    let (remaining,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ?)")
        .bind(namespace).bind(thread_id).bind(request_id).fetch_one(&mut **tx).await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    Ok(remaining == 0)
}

async fn delete_finished_ecc_bounded(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    namespace: &str,
    run_id: &str,
    budget: &mut crate::checkpoint::CollectionBudget,
) -> Result<bool, ClawError> {
    loop {
        let row: Option<(i64, i64, i64, String, String)> = sqlx::query_as(
            "SELECT rowid, max(length(CAST(cycle_id AS BLOB)), length(CAST(request_id AS BLOB)), length(CAST(snapshot_fingerprint AS BLOB)), length(CAST(signals AS BLOB)), length(CAST(corrections AS BLOB)), coalesce(length(CAST(candidate_reference AS BLOB)),0), coalesce(length(CAST(audit_reference AS BLOB)),0), coalesce(length(CAST(verdict_provenance AS BLOB)),0)), length(CAST(cycle_id AS BLOB)) + length(CAST(request_id AS BLOB)) + length(CAST(snapshot_fingerprint AS BLOB)) + length(CAST(signals AS BLOB)) + length(CAST(corrections AS BLOB)) + coalesce(length(CAST(candidate_reference AS BLOB)),0) + coalesce(length(CAST(audit_reference AS BLOB)),0) + coalesce(length(CAST(verdict_provenance AS BLOB)),0), stage, review_status FROM ecc_cycles WHERE namespace = ? AND run_id = ? ORDER BY rowid LIMIT 1",
        ).bind(namespace).bind(run_id).fetch_optional(&mut **tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((rowid, max_field, bytes, stage, review)) = row else {
            return Ok(true);
        };
        if !matches!(
            stage.as_str(),
            "observed" | "corrected" | "verified" | "closed"
        ) || !matches!(review.as_str(), "approved" | "rejected" | "not_required")
        {
            return Err(ClawError::Execution(
                "ECC cycle is not safe to collect".to_string(),
            ));
        }
        if !(0..=262_144).contains(&max_field) {
            return Err(ClawError::ResourceLimit(
                "ECC field exceeds 256 KiB".to_string(),
            ));
        }
        let bytes = usize::try_from(bytes)
            .map_err(|_| ClawError::Serialization("invalid ECC size".to_string()))?;
        if budget.actions == 0 || !budget.consume_bytes(bytes) {
            return Ok(false);
        }
        budget.actions -= 1;
        sqlx::query("DELETE FROM ecc_cycles WHERE rowid = ?")
            .bind(rowid)
            .execute(&mut **tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
    }
}

async fn delete_finished_dependency_work_bounded(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    owner: &crate::GraphOwner,
    budget: &mut crate::checkpoint::CollectionBudget,
) -> Result<bool, ClawError> {
    loop {
        let row: Option<(i64, i64, i64, String)> = sqlx::query_as("SELECT rowid, max(length(CAST(call_id AS BLOB)), length(CAST(resource AS BLOB))), length(CAST(call_id AS BLOB)) + length(CAST(resource AS BLOB)), status FROM runtime_dependency_work WHERE namespace = ? AND thread_id = ? AND request_id = ? ORDER BY rowid LIMIT 1")
            .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id)
            .fetch_optional(&mut **tx).await.map_err(|error| ClawError::Database(error.to_string()))?;
        let Some((rowid, max_field, bytes, status)) = row else {
            return Ok(true);
        };
        if status != "completed" {
            return Err(ClawError::Execution(
                "dependency work is not safe to collect".to_string(),
            ));
        }
        if !(0..=262_144).contains(&max_field) {
            return Err(ClawError::ResourceLimit(
                "dependency work field exceeds 256 KiB".to_string(),
            ));
        }
        let bytes = usize::try_from(bytes)
            .map_err(|_| ClawError::Serialization("invalid dependency work size".to_string()))?;
        if budget.actions == 0 || !budget.consume_bytes(bytes) {
            return Ok(false);
        }
        budget.actions -= 1;
        sqlx::query("DELETE FROM runtime_dependency_work WHERE rowid = ?")
            .bind(rowid)
            .execute(&mut **tx)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
    }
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
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO ecc_cycles ({ECC_CYCLE_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(namespace, run_id, request_id) DO UPDATE SET cycle_id = excluded.cycle_id, snapshot_fingerprint = excluded.snapshot_fingerprint, stage = excluded.stage, score = excluded.score, signals = excluded.signals, corrections = excluded.corrections, candidate_reference = COALESCE(excluded.candidate_reference, ecc_cycles.candidate_reference), audit_reference = COALESCE(excluded.audit_reference, ecc_cycles.audit_reference), review_status = CASE WHEN ecc_cycles.review_status IN ('approved', 'rejected') THEN ecc_cycles.review_status ELSE excluded.review_status END, observed_at = ecc_cycles.observed_at, corrected_at = excluded.corrected_at, verified_at = excluded.verified_at, closed_at = excluded.closed_at, updated_at = excluded.updated_at, verdict = COALESCE(excluded.verdict, ecc_cycles.verdict), verdict_source = COALESCE(excluded.verdict_source, ecc_cycles.verdict_source), verdict_provenance = COALESCE(excluded.verdict_provenance, ecc_cycles.verdict_provenance)"
    )))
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
    use claw_api::{EccReviewDecision, GovernanceDecision, Role, ecc_verdict, ecc_verdict_source};
    use std::sync::Arc;

    /// Helper to create an in-memory SessionManager for tests
    async fn test_manager() -> SessionManager {
        SessionManager::new("sqlite::memory:")
            .await
            .expect("failed to create in-memory session manager")
    }

    #[tokio::test]
    async fn request_receipt_marker_text_is_not_a_compacted_receipt() {
        let manager = test_manager().await;
        let text = format!("{ACK_TOMBSTONE_PREFIX}{}", "a".repeat(64));
        let record = manager
            .begin_request(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "marker-thread",
                    request_id: "marker-request",
                    trace_id: "marker-trace",
                    snapshot_fingerprint: "marker-snapshot",
                },
                &text,
            )
            .await
            .unwrap();
        let RequestStart::Created(record) = record else {
            panic!("new request was not created");
        };
        assert!(request_payload_matches(&record, &text, &[]));
        assert!(!request_payload_matches(&record, "different input", &[]));
    }

    #[test]
    fn explicit_request_input_preserves_legacy_and_rejects_unknown_versions() {
        let parts = vec![ContentPart::Text {
            text: "observation".into(),
        }];
        let legacy = serde_json::to_string(&parts).unwrap();
        assert_eq!(encode_request_input(&parts, None).unwrap(), legacy);
        assert_eq!(
            decode_request_input(&legacy).unwrap(),
            (parts.clone(), None, None)
        );
        let skills = vec![claw_api::SkillInvocation {
            skill: "inspect".into(),
            arguments: serde_json::json!({}),
        }];
        let encoded = encode_request_input(&parts, Some(&skills)).unwrap();
        assert_eq!(
            decode_request_input(&encoded).unwrap(),
            (parts.clone(), Some(skills.clone()), None)
        );
        assert_ne!(
            request_input_digest("inspect", &parts, Some(&skills)).unwrap(),
            request_input_digest("inspect", &parts, None).unwrap()
        );
        assert!(decode_request_input(&encoded.replace("\"version\":3", "\"version\":4")).is_err());
    }

    struct ClaimTestLimiter {
        inner: Arc<crate::storage_budget::StorageBudget>,
        pause_after_reserve: std::sync::atomic::AtomicBool,
        reserved: Notify,
        release: Notify,
        fail_receipt: std::sync::atomic::AtomicBool,
        settlement_entered: Arc<Notify>,
        settlement_release: Arc<Notify>,
        settlement_attempts: Arc<AtomicUsize>,
    }

    struct ClaimTestReservation {
        inner: Box<dyn claw_api::storage_budget::StorageReservation>,
        settlement_entered: Arc<Notify>,
        settlement_release: Arc<Notify>,
        settlement_attempts: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageReservation for ClaimTestReservation {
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
            _receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            if self.settlement_attempts.fetch_add(1, Ordering::AcqRel) == 0 {
                self.settlement_entered.notify_one();
                self.settlement_release.notified().await;
            }
            Err(ClawError::Busy {
                scope: "storage_accounting".to_string(),
                limit: 1,
                active: 1,
            })
        }

        async fn release_with_wal_receipt(
            &mut self,
            receipt: &claw_api::storage_budget::WalAllocationReceipt,
        ) -> Result<(), ClawError> {
            self.inner.release_with_wal_receipt(receipt).await
        }
    }

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageLimiter for ClaimTestLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            let guard = self.inner.reserve(demands).await?;
            if self.fail_receipt.swap(false, Ordering::AcqRel) {
                Ok(Box::new(ClaimTestReservation {
                    inner: guard,
                    settlement_entered: Arc::clone(&self.settlement_entered),
                    settlement_release: Arc::clone(&self.settlement_release),
                    settlement_attempts: Arc::clone(&self.settlement_attempts),
                }))
            } else {
                Ok(guard)
            }
        }

        async fn reserve_request_tail_and_write(
            &self,
            trace_id: &str,
            tail: claw_api::storage_budget::RequestWalTail,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            let guard = self
                .inner
                .reserve_request_tail_and_write(trace_id, tail, demands)
                .await?;
            if self.pause_after_reserve.swap(false, Ordering::AcqRel) {
                self.reserved.notify_one();
                self.release.notified().await;
            }
            if self.fail_receipt.swap(false, Ordering::AcqRel) {
                Ok(Box::new(ClaimTestReservation {
                    inner: guard,
                    settlement_entered: Arc::clone(&self.settlement_entered),
                    settlement_release: Arc::clone(&self.settlement_release),
                    settlement_attempts: Arc::clone(&self.settlement_attempts),
                }))
            } else {
                Ok(guard)
            }
        }

        async fn reserve_request_write(
            &self,
            trace_id: &str,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            self.inner.reserve_request_write(trace_id, demands).await
        }

        async fn replenish_request_tail_and_write(
            &self,
            trace_id: &str,
            tail: claw_api::storage_budget::RequestWalTail,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Option<Box<dyn claw_api::storage_budget::StorageReservation>>, ClawError>
        {
            self.inner
                .replenish_request_tail_and_write(trace_id, tail, demands)
                .await
        }

        async fn release_request_tail(&self, trace_id: &str) -> Result<(), ClawError> {
            self.inner.release_request_tail(trace_id).await
        }

        async fn request_tail_status(
            &self,
            trace_id: &str,
        ) -> Result<Option<claw_api::storage_budget::RequestWalTailStatus>, ClawError> {
            self.inner.request_tail_status(trace_id).await
        }
    }

    async fn managed_claim_fixture(
        limits: claw_api::budget::StorageLimits,
    ) -> (
        tempfile::TempDir,
        Arc<SessionManager>,
        Arc<ClaimTestLimiter>,
        claw_memory::sqlite_vfs::WalVfsDatabase,
        std::path::PathBuf,
    ) {
        use claw_api::storage_budget::{StorageLimiter, WalDatabase};

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory_path = root.join("memory.sqlite3");
        let graph_path = root.join("graph.sqlite3");
        std::fs::File::create(&graph_path).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let legacy = SessionManager::open(&memory_path).await.unwrap();
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&legacy.pool)
            .await
            .unwrap();
        legacy.close().await;
        let ledger = crate::storage_budget::StorageBudget::new(
            root,
            &memory_path,
            &graph_path,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let limiter = Arc::new(ClaimTestLimiter {
            inner: ledger,
            pause_after_reserve: std::sync::atomic::AtomicBool::new(false),
            reserved: Notify::new(),
            release: Notify::new(),
            fail_receipt: std::sync::atomic::AtomicBool::new(false),
            settlement_entered: Arc::new(Notify::new()),
            settlement_release: Arc::new(Notify::new()),
            settlement_attempts: Arc::new(AtomicUsize::new(0)),
        });
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory_path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&memory_path)))
            .await
            .unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        let binding_limiter: Arc<dyn StorageLimiter> = limiter.clone();
        let manager = Arc::new(
            SessionManager::from_shared_pool(pool, &limits, binding_limiter, Some(vfs.clone()))
                .await
                .unwrap(),
        );
        manager.bind_storage_limits(limits, 30).await.unwrap();
        (directory, manager, limiter, vfs, memory_path)
    }

    async fn claim_budget(
        limits: claw_api::budget::StorageLimits,
    ) -> (
        claw_api::budget::TaskBudget,
        claw_api::budget::WorkReservation,
        crate::budget::AdmissionBudget,
    ) {
        let resources = claw_api::budget::ResourceLimits {
            storage: limits,
            ..Default::default()
        };
        let budget =
            claw_api::budget::TaskBudget::new(resources, std::time::Instant::now()).unwrap();
        let slots = crate::budget::AdmissionBudget::new(1, 0).unwrap();
        let permit = Arc::new(slots.try_enter().unwrap().start().await.unwrap());
        let lifetime: Arc<dyn Send + Sync> = permit.clone();
        budget.attach_work_lifetime(lifetime).unwrap();
        let work = budget
            .try_begin_work(claw_api::budget::BudgetPhase::Ordinary)
            .unwrap();
        drop(permit);
        (budget, work, slots)
    }

    async fn issue_managed_claim(
        manager: &SessionManager,
        request_id: &str,
        trace_id: &str,
        budget: claw_api::budget::TaskBudget,
        work: claw_api::budget::WorkReservation,
    ) -> Result<RequestStart, RequestClaimError> {
        let checkpoint = budget.checkpoint().unwrap();
        let run_id = format!("agent:{trace_id}");
        manager
            .begin_request_with_task_budget(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "claim-thread",
                    request_id,
                    trace_id,
                    snapshot_fingerprint: "claim-snapshot",
                },
                "claim input",
                "default-agent",
                &run_id,
                &AgentToolProfile::all(),
                &[],
                None,
                None,
                None,
                &checkpoint,
                budget,
                work,
            )
            .await
    }

    async fn claim_history(manager: &SessionManager, request_id: &str) -> crate::GraphOwner {
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: "history".to_string(),
            request_id: request_id.to_string(),
            trace_id: format!("trace-{request_id}"),
        };
        manager
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: &owner.namespace,
                    thread_id: &owner.thread_id,
                    request_id: &owner.request_id,
                    trace_id: &owner.trace_id,
                    snapshot_fingerprint: "snapshot",
                },
                "input",
                "default-agent",
                &format!("run-{request_id}"),
            )
            .await
            .unwrap();
        owner
    }

    #[tokio::test]
    async fn stale_history_one_writer_wins_across_connections_and_replay() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.sqlite3");
        let first = SessionManager::open(&path).await.unwrap();
        let second = SessionManager::open(&path).await.unwrap();
        first.ensure_session("history", "original").await.unwrap();
        let left = claim_history(&first, "left").await;
        let right = claim_history(&second, "right").await;
        first.update_name("history", "renamed").await.unwrap();
        second.toggle_pin("history").await.unwrap();
        first.add_tag("history", "keep").await.unwrap();
        let a = [sample_message("first")];
        let b = [sample_message("second")];
        let (x, y) = tokio::join!(
            first.save_unmanaged_request_messages(&left, &a),
            second.save_unmanaged_request_messages(&right, &b),
        );
        let (winner, loser) = match (x, y) {
            (Ok(()), Err(ClawError::Execution(_))) => (a, right),
            (Err(ClawError::Execution(_)), Ok(())) => (b, left),
            result => panic!("expected one writer and one conflict, got {result:?}"),
        };
        first.close().await;
        second.close().await;
        let reopened = SessionManager::open(&path).await.unwrap();
        let replay = claim_history(&reopened, &loser.request_id).await;
        assert!(matches!(
            reopened.save_unmanaged_request_messages(&replay, &[]).await,
            Err(ClawError::Execution(_))
        ));
        let saved = reopened.get("history").await.unwrap().unwrap();
        assert_eq!(saved.messages, winner);
        assert_eq!(saved.name, "renamed");
        assert!(saved.pinned);
        assert_eq!(saved.tags, ["keep"]);
        reopened.close().await;
    }

    #[tokio::test]
    async fn stale_history_legacy_rows_and_recreated_empty_sessions() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.sqlite3");
        let legacy = SessionManager::open(&path).await.unwrap();
        legacy.ensure_session("history", "original").await.unwrap();
        let active = claim_history(&legacy, "legacy").await;
        for statement in [
            "ALTER TABLE sessions DROP COLUMN history_version",
            "ALTER TABLE runtime_requests DROP COLUMN history_version",
            "ALTER TABLE agents DROP COLUMN tool_profile",
            "ALTER TABLE ecc_cycles DROP COLUMN verdict",
            "ALTER TABLE ecc_cycles DROP COLUMN verdict_source",
            "ALTER TABLE ecc_cycles DROP COLUMN verdict_provenance",
        ] {
            sqlx::query(statement).execute(&legacy.pool).await.unwrap();
        }
        legacy.close().await;
        let (manager, peer) =
            tokio::join!(SessionManager::open(&path), SessionManager::open(&path));
        let manager = manager.unwrap();
        peer.unwrap().close().await;
        let old = claim_history(&manager, "old").await;
        assert_eq!(manager.claimed_history(&old).await.unwrap(), Some(vec![]));
        manager
            .save_unmanaged_request_messages(&active, &[sample_message("accepted")])
            .await
            .unwrap();
        manager.save_messages("history", &[]).await.unwrap();
        assert!(matches!(
            manager.save_unmanaged_request_messages(&old, &[]).await,
            Err(ClawError::Execution(_))
        ));
        let original = claim_history(&manager, "before-recreation").await;
        manager.delete("history").await.unwrap();
        manager
            .ensure_session("history", "replacement")
            .await
            .unwrap();
        assert_eq!(manager.claimed_history(&original).await.unwrap(), None);
        assert!(matches!(
            manager
                .save_unmanaged_request_messages(&original, &[sample_message("stale")])
                .await,
            Err(ClawError::Execution(_))
        ));
        assert!(
            manager
                .get("history")
                .await
                .unwrap()
                .unwrap()
                .messages
                .is_empty()
        );
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_messages_use_the_original_request_and_tail() {
        use claw_api::budget::BudgetPhase;
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, _vfs, _) = managed_claim_fixture(limits).await;
        manager
            .ensure_session("claim-thread", "messages")
            .await
            .unwrap();
        let (budget, claim_work, _slots) = claim_budget(limits).await;
        let recovery_work = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        issue_managed_claim(
            &manager,
            "messages-request",
            "messages-trace",
            budget,
            claim_work,
        )
        .await
        .unwrap();
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: "claim-thread".to_string(),
            request_id: "messages-request".to_string(),
            trace_id: "messages-trace".to_string(),
        };
        let mut other_owner = owner.clone();
        other_owner.request_id = "other-request".to_string();
        let wrong = [sample_message("must not be written")];
        assert!(matches!(
            manager
                .save_messages_for_request(&other_owner, &wrong, &recovery_work)
                .await,
            Err(ManagedEventError::NotCommitted(_))
        ));
        assert!(
            manager
                .get("claim-thread")
                .await
                .unwrap()
                .unwrap()
                .messages
                .is_empty()
        );

        let messages = [sample_message("durable original request")];
        manager
            .save_messages_for_request(&owner, &messages, &recovery_work)
            .await
            .unwrap();
        let saved = manager.get("claim-thread").await.unwrap().unwrap();
        assert_eq!(saved.messages.len(), 1);
        assert_eq!(saved.messages[0].content, "durable original request".into());
        let tail = limiter
            .request_tail_status("messages-trace")
            .await
            .unwrap()
            .unwrap();
        assert!(tail.in_flight.is_empty());
        assert!(tail.remaining.graph_bytes > 0);

        let edited = [sample_message("independent edit")];
        manager
            .save_messages("claim-thread", &edited)
            .await
            .unwrap();
        assert_eq!(
            manager.get("claim-thread").await.unwrap().unwrap().messages[0].content,
            "independent edit".into()
        );
    }

    #[tokio::test]
    async fn managed_control_rejects_a_non_cancelled_budget() {
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, _vfs, _) = managed_claim_fixture(limits).await;
        let (budget, claim_work, _slots) = claim_budget(limits).await;
        let checkpoint = budget.checkpoint().unwrap();
        issue_managed_claim(
            &manager,
            "control-reject",
            "control-reject-trace",
            budget,
            claim_work,
        )
        .await
        .unwrap();
        let control_slots = crate::budget::AdmissionBudget::new(1, 0).unwrap();
        let permit = Arc::new(control_slots.try_enter().unwrap().start().await.unwrap());
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: "claim-thread".to_string(),
            request_id: "control-reject".to_string(),
            trace_id: "control-reject-trace".to_string(),
        };
        assert!(matches!(
            manager
                .update_request_budget_for_control(&owner, &checkpoint, Arc::clone(&permit))
                .await,
            Err(ClawError::Config(_))
        ));
        let ordinary = RuntimeEvent {
            thread_id: "claim-thread".to_string(),
            request_id: "control-reject".to_string(),
            trace_id: "control-reject-trace".to_string(),
            run_id: Some("agent:control-reject-trace".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: "claim-snapshot".to_string(),
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::Accepted,
        };
        assert!(matches!(
            manager
                .persist_runtime_event_with_control(
                    "runtime",
                    RuntimeEventPersistence {
                        event: &ordinary,
                        messages: &[],
                        recovery_action: None,
                        ack_required: false,
                        ecc: None,
                    },
                    &permit,
                )
                .await,
            Err(ManagedEventError::NotCommitted(ClawError::Config(_)))
        ));
        assert!(
            limiter
                .request_tail_status("control-reject-trace")
                .await
                .unwrap()
                .unwrap()
                .in_flight
                .is_empty()
        );
        let record = manager
            .get_request("runtime", "claim-thread", "control-reject")
            .await
            .unwrap()
            .unwrap();
        assert!(!record.budget.unwrap().cancelled);
        let context_error = ClawError::ContextRecoveryRequired {
            trace_id: ordinary.trace_id.clone(),
            run_id: ordinary.run_id.clone().unwrap(),
            reason: "original confirmation is missing".into(),
        };
        for (state, error) in [
            (RunLifecycleState::Running, &context_error),
            (
                RunLifecycleState::RecoveryRequired,
                &ClawError::Tool("ordinary tool failure".into()),
            ),
        ] {
            let mut rejected = ordinary.clone();
            rejected.state = state;
            rejected.kind = RuntimeEventKind::Failed {
                error: claw_api::RuntimeErrorInfo::from_error(error),
            };
            assert!(matches!(
                manager
                    .persist_runtime_event_with_control(
                        "runtime",
                        RuntimeEventPersistence {
                            event: &rejected,
                            messages: &[],
                            recovery_action: None,
                            ack_required: false,
                            ecc: None,
                        },
                        &permit,
                    )
                    .await,
                Err(ManagedEventError::NotCommitted(ClawError::Config(_)))
            ));
        }
        let before = manager
            .get_request("runtime", "claim-thread", "control-reject")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.last_sequence, 0);
        let mut recovery = ordinary;
        recovery.state = RunLifecycleState::RecoveryRequired;
        recovery.kind = RuntimeEventKind::Failed {
            error: claw_api::RuntimeErrorInfo::from_error(&context_error),
        };
        manager
            .persist_runtime_event_with_control(
                "runtime",
                RuntimeEventPersistence {
                    event: &recovery,
                    messages: &[],
                    recovery_action: None,
                    ack_required: false,
                    ecc: None,
                },
                &permit,
            )
            .await
            .unwrap();
        let recovered = manager
            .get_request("runtime", "claim-thread", "control-reject")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            recovered.lifecycle_state,
            RunLifecycleState::RecoveryRequired
        );
        assert_eq!(recovered.last_sequence, 1);
        assert_eq!(recovered.error.unwrap().code, "context_recovery_required");
        assert!(recovered.recovery_action.is_none());
        assert_eq!(
            recovered.budget.unwrap().deadline_utc,
            checkpoint.deadline_utc
        );
    }

    #[tokio::test]
    async fn managed_event_commits_atomically_and_reuses_original_tail() {
        use claw_api::budget::BudgetPhase;
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, _vfs, _) = managed_claim_fixture(limits).await;
        let (budget, claim_work, _slots) = claim_budget(limits).await;
        let ordinary_work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        issue_managed_claim(
            &manager,
            "event-request",
            "event-trace",
            budget.clone(),
            claim_work,
        )
        .await
        .unwrap();
        let before = limiter
            .request_tail_status("event-trace")
            .await
            .unwrap()
            .unwrap();
        // Frozen contract: the claim seed per database.
        assert_eq!(before.remaining.memory_bytes, 256 * 1024);
        let mut cycle = sample_ecc_cycle("agent:event-trace", true);
        cycle.request_id = "event-request".to_string();
        let event = RuntimeEvent {
            thread_id: "claim-thread".to_string(),
            request_id: "event-request".to_string(),
            trace_id: "event-trace".to_string(),
            run_id: Some("agent:event-trace".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: "claim-snapshot".to_string(),
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::EccUpdated {
                cycle: Box::new(cycle.clone()),
            },
        };
        let persistence = || RuntimeEventPersistence {
            event: &event,
            messages: &[],
            recovery_action: None,
            ack_required: false,
            ecc: Some(&cycle),
        };
        assert!(
            manager
                .persist_runtime_event("runtime", persistence())
                .await
                .is_err()
        );
        manager
            .persist_runtime_event_with_work("runtime", persistence(), &ordinary_work)
            .await
            .unwrap();
        assert_eq!(
            limiter
                .request_tail_status("event-trace")
                .await
                .unwrap()
                .unwrap()
                .remaining,
            before.remaining
        );
        assert!(matches!(
            manager
                .persist_runtime_event_with_work("runtime", persistence(), &ordinary_work)
                .await,
            Err(ManagedEventError::NotCommitted(ClawError::Execution(_)))
        ));
        assert_eq!(
            manager
                .runtime_events_since("runtime", "claim-thread", "event-request", 0)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            manager
                .get_ecc_cycle("runtime", "agent:event-trace")
                .await
                .unwrap(),
            Some(cycle)
        );

        budget.cancel();
        let recovery_work = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        let completed = RuntimeEvent {
            sequence: 2,
            kind: RuntimeEventKind::ToolCompleted {
                action_id: "call-1".to_string(),
                tool_name: "read-only-tool".to_string(),
                output: "done".to_string(),
                is_error: false,
            },
            ..event
        };
        manager
            .persist_runtime_event_with_work(
                "runtime",
                RuntimeEventPersistence {
                    event: &completed,
                    messages: &[],
                    recovery_action: None,
                    ack_required: false,
                    ecc: None,
                },
                &recovery_work,
            )
            .await
            .unwrap();
        let after = limiter
            .request_tail_status("event-trace")
            .await
            .unwrap()
            .unwrap();
        assert!(after.in_flight.is_empty());
        // The approved accounting recharges the trace margin to its own
        // transaction growth ceiling (top_up as needed) and the settle refunds
        // the unused margin, so remaining is bounded by
        // wal_transaction_growth_bytes rather than by the pre-write value.
        assert!(after.remaining.memory_bytes <= limits.wal_transaction_growth_bytes);
        assert_eq!(after.remaining.graph_bytes, before.remaining.graph_bytes);
        assert_eq!(
            manager
                .runtime_events_since("runtime", "claim-thread", "event-request", 0)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn managed_ack_keeps_tail_until_dependency_has_finished() {
        use claw_api::budget::BudgetPhase;
        use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter, WalDatabase};
        use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, vfs, _) = managed_claim_fixture(limits).await;
        let (budget, claim_work, _slots) = claim_budget(limits).await;
        let recovery_work = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        issue_managed_claim(&manager, "ack-request", "ack-trace", budget, claim_work)
            .await
            .unwrap();
        let event = RuntimeEvent {
            thread_id: "claim-thread".to_string(),
            request_id: "ack-request".to_string(),
            trace_id: "ack-trace".to_string(),
            run_id: Some("agent:ack-trace".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: "claim-snapshot".to_string(),
            state: RunLifecycleState::CompletedPendingAck,
            kind: RuntimeEventKind::AckRequired,
        };
        manager
            .persist_runtime_event_with_work(
                "runtime",
                RuntimeEventPersistence {
                    event: &event,
                    messages: &[],
                    recovery_action: None,
                    ack_required: true,
                    ecc: None,
                },
                &recovery_work,
            )
            .await
            .unwrap();
        let controls = crate::budget::AdmissionBudget::new(1, 0).unwrap();
        let permit = controls.try_enter().unwrap().start().await.unwrap();
        let update = RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "claim-thread",
            request_id: "ack-request",
            lifecycle_state: RunLifecycleState::Completed,
            sequence: 1,
            messages: &[],
            ack_required: false,
            recovery_action: None,
        };
        assert!(
            manager
                .update_request_lifecycle_for_trace(update, "ack-trace")
                .await
                .is_err()
        );
        manager
            .acknowledge_request_with_control(update, "ack-trace", &permit)
            .await
            .unwrap();
        manager
            .delete_runtime_event_details_with_control(
                "runtime",
                "claim-thread",
                "ack-request",
                "ack-trace",
                &permit,
            )
            .await
            .unwrap();
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: "claim-thread".to_string(),
            request_id: "ack-request".to_string(),
            trace_id: "ack-trace".to_string(),
        };
        let demands = [StorageDemand {
            class: StorageClass::MemoryWal,
            bytes: limits.wal_transaction_growth_bytes,
        }];
        for status in ["prepared", "completed"] {
            let guard = limiter
                .reserve_request_write("ack-trace", &demands)
                .await
                .unwrap();
            let reservation =
                ManagedWalReservation::new(guard, WalDatabase::Memory, Some("ack-trace"))
                    .await
                    .unwrap();
            let mut connection =
                ManagedWalConnection::bind(manager.pool.clone(), vfs.clone(), reservation)
                    .await
                    .unwrap();
            let (connection_ref, _) = connection.parts().unwrap();
            sqlx::query("INSERT INTO runtime_dependency_work (namespace, thread_id, request_id, trace_id, call_id, resource, deadline_utc, status, updated_at) VALUES ('runtime', 'claim-thread', 'ack-request', 'ack-trace', 'call', 'provider', '2099-01-01T00:00:00Z', ?, '2026-01-01T00:00:00Z') ON CONFLICT(namespace, thread_id, request_id, call_id) DO UPDATE SET status = excluded.status")
                .bind(status)
                .execute(connection_ref)
                .await
                .unwrap();
            connection
                .finish(ManagedWalOutcome::Committed)
                .await
                .unwrap();
            let released = manager
                .release_acknowledged_tail_with_control(&owner, &permit)
                .await;
            if status == "prepared" {
                assert!(released.is_err());
                assert!(
                    limiter
                        .request_tail_status("ack-trace")
                        .await
                        .unwrap()
                        .is_some()
                );
            } else {
                released.unwrap();
                assert!(
                    limiter
                        .request_tail_status("ack-trace")
                        .await
                        .unwrap()
                        .is_none()
                );
                manager
                    .release_acknowledged_tail_with_control(&owner, &permit)
                    .await
                    .expect("a completed acknowledgment remains idempotent after release");
            }
        }
    }

    #[tokio::test]
    async fn managed_claim_cancelled_during_reservation_releases_only_after_worker_exits() {
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, _vfs, _path) = managed_claim_fixture(limits).await;
        let (budget, work, slots) = claim_budget(limits).await;
        limiter.pause_after_reserve.store(true, Ordering::Release);
        let waiting = {
            let manager = Arc::clone(&manager);
            let budget = budget.clone();
            tokio::spawn(async move {
                issue_managed_claim(&manager, "reserve-cancel", "reserve-trace", budget, work).await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), limiter.reserved.notified())
            .await
            .expect("the actual tail and first-write reservation must be recorded");
        assert!(
            limiter
                .inner
                .request_tail_status("reserve-trace")
                .await
                .unwrap()
                .is_some()
        );
        budget.cancel();
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(budget.active_work(), 1);
        assert_eq!(slots.snapshot().active, 1);
        assert!(slots.try_enter().is_err());
        limiter.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), async {
            while budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the owned claim must finish its no-write settlement");
        assert_eq!(slots.snapshot().active, 0);
        assert!(
            limiter
                .inner
                .request_tail_status("reserve-trace")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            manager
                .get_request("runtime", "claim-thread", "reserve-cancel")
                .await
                .unwrap()
                .is_none()
        );
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_claim_cancelled_after_insert_keeps_permit_until_commit() {
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, _vfs, _path) = managed_claim_fixture(limits).await;
        let hook = Arc::new(ManagedClaimWriteHook {
            inserted: Notify::new(),
            release: Notify::new(),
        });
        *manager.managed_claim_write_hook.lock().unwrap() = Some(Arc::clone(&hook));
        let (budget, work, slots) = claim_budget(limits).await;
        let waiting = {
            let manager = Arc::clone(&manager);
            let budget = budget.clone();
            tokio::spawn(async move {
                issue_managed_claim(&manager, "sql-cancel", "sql-trace", budget, work).await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), hook.inserted.notified())
            .await
            .expect("the claim insert must execute before cancellation");
        budget.cancel();
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        assert_eq!(budget.active_work(), 1);
        assert_eq!(slots.snapshot().active, 1);
        assert!(slots.try_enter().is_err());
        hook.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), async {
            while budget.active_work() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the SQLite worker must commit and settle before releasing work");
        let record = manager
            .get_request("runtime", "claim-thread", "sql-cancel")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.trace_id, "sql-trace");
        assert_eq!(record.lifecycle_state, RunLifecycleState::Accepted);
        assert!(
            limiter
                .inner
                .request_tail_status("sql-trace")
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(slots.snapshot().active, 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_claim_settlement_failure_retains_original_tail_and_inflight() {
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, manager, limiter, vfs, path) = managed_claim_fixture(limits).await;
        let (budget, work, slots) = claim_budget(limits).await;
        limiter.fail_receipt.store(true, Ordering::Release);
        let waiting = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                issue_managed_claim(
                    &manager,
                    "settlement-failure",
                    "settlement-trace",
                    budget,
                    work,
                )
                .await
            })
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            limiter.settlement_entered.notified(),
        )
        .await
        .expect("the committed claim must reach receipt settlement");
        let mut observer = sqlx::SqliteConnection::connect_with(
            &vfs.options(SqliteConnectOptions::new().filename(path)),
        )
        .await
        .unwrap();
        let persisted: String = sqlx::query_scalar(
            "SELECT trace_id FROM runtime_requests WHERE namespace = 'runtime' AND thread_id = 'claim-thread' AND request_id = 'settlement-failure'",
        )
        .fetch_one(&mut observer)
        .await
        .unwrap();
        assert_eq!(persisted, "settlement-trace");
        assert_eq!(slots.snapshot().active, 1);
        limiter.settlement_release.notify_one();
        let error = tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error,
            RequestClaimError::PersistenceIncomplete(ClawError::Execution(_))
        ));
        assert_eq!(limiter.settlement_attempts.load(Ordering::Acquire), 3);
        assert!(
            limiter
                .inner
                .request_tail_status("settlement-trace")
                .await
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            limiter.inner.release_request_tail("settlement-trace").await,
            Err(ClawError::Busy { ref scope, .. }) if scope == "request_tail_in_flight"
        ));
        assert_eq!(limiter.inner.status().await.unwrap().reservations, 2);
        assert_eq!(slots.snapshot().active, 0);
        observer.close().await.unwrap();
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_claim_race_replays_original_and_releases_only_losing_tail() {
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits::default();
        let (_directory, first, limiter, vfs, path) = managed_claim_fixture(limits).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(path)))
            .await
            .unwrap();
        let second_limiter: Arc<dyn StorageLimiter> = limiter.clone();
        let second = SessionManager::from_shared_pool(pool, &limits, second_limiter, Some(vfs))
            .await
            .unwrap();
        second.bind_storage_limits(limits, 30).await.unwrap();
        let (first_budget, first_work, first_slots) = claim_budget(limits).await;
        limiter.pause_after_reserve.store(true, Ordering::Release);
        let pending = {
            let first = Arc::clone(&first);
            tokio::spawn(async move {
                issue_managed_claim(&first, "same-key", "losing-trace", first_budget, first_work)
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), limiter.reserved.notified())
            .await
            .expect("the losing candidate must reserve before its SQL starts");
        let (winning_budget, winning_work, winning_slots) = claim_budget(limits).await;
        let winning = issue_managed_claim(
            &second,
            "same-key",
            "winning-trace",
            winning_budget,
            winning_work,
        )
        .await
        .unwrap();
        assert!(
            matches!(winning, RequestStart::Created(ref record) if record.trace_id == "winning-trace")
        );
        assert_eq!(winning_slots.snapshot().active, 0);
        assert_eq!(first_slots.snapshot().active, 1);
        limiter.release.notify_one();
        let replay = tokio::time::timeout(Duration::from_secs(10), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            matches!(replay, RequestStart::Existing(ref record) if record.trace_id == "winning-trace" && record.run_id == "agent:winning-trace")
        );
        assert!(
            limiter
                .inner
                .request_tail_status("losing-trace")
                .await
                .unwrap()
                .is_none()
        );
        let tail = limiter
            .inner
            .request_tail_status("winning-trace")
            .await
            .unwrap()
            .unwrap();
        // Frozen contract: the winning claim keeps exactly the per-database
        // seed min(wal_transaction_growth_bytes, 256 KiB); the loser's tail
        // registration was released with its losing candidate.
        assert_eq!(tail.remaining.memory_bytes, 256 * 1024);
        assert_eq!(tail.remaining.graph_bytes, 256 * 1024);
        assert_eq!(first_slots.snapshot().active, 0);
        first.close().await;
        second.close().await;
    }

    #[tokio::test]
    async fn managed_claim_rejects_tail_larger_than_shared_recovery_capacity() {
        use claw_api::storage_budget::StorageLimiter;

        let limits = claw_api::budget::StorageLimits {
            // Pin the shared tail cap below the frozen per-database 256 KiB
            // seed so the claim's own registration (256 KiB memory + 256 KiB
            // graph = 512 KiB committed) genuinely exceeds
            // min(32 MiB, wal_reserve_bytes) and the shared-cap rejection
            // really triggers (storage_budget
            // request_tail_shared_limit_respects_smaller_wal_reserve
            // precedent). The frozen seed itself is untouched.
            wal_reserve_bytes: 256 * 1024,
            ..Default::default()
        };
        let (_directory, manager, limiter, _vfs, _path) = managed_claim_fixture(limits).await;
        let (budget, work, slots) = claim_budget(limits).await;
        let error = issue_managed_claim(&manager, "small-cap", "small-cap-trace", budget, work)
            .await
            .unwrap_err();
        assert!(
            matches!(error, RequestClaimError::Rejected(ClawError::ResourceLimit(ref message)) if message.contains("request_tail_shared"))
        );
        assert!(
            limiter
                .inner
                .request_tail_status("small-cap-trace")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            manager
                .get_request("runtime", "claim-thread", "small-cap")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(slots.snapshot().active, 0);
        manager.close().await;
    }

    #[tokio::test]
    async fn managed_shared_pool_migrates_existing_schema_and_settles_reservations() {
        use claw_api::storage_budget::{
            StorageDemand, StorageLimiter, StorageReservation, WalDatabase,
        };
        use std::sync::atomic::AtomicBool;

        struct PauseOnceLimiter {
            inner: Arc<crate::storage_budget::StorageBudget>,
            armed: AtomicBool,
            entered: Notify,
            release: Notify,
        }

        #[async_trait::async_trait]
        impl StorageLimiter for PauseOnceLimiter {
            async fn reserve(
                &self,
                demands: &[StorageDemand],
            ) -> Result<Box<dyn StorageReservation>, ClawError> {
                if self.armed.swap(false, Ordering::AcqRel) {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                self.inner.reserve(demands).await
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory_path = root.join("memory.sqlite3");
        let graph_path = root.join("graph.sqlite3");
        std::fs::File::create(&graph_path).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }

        let legacy = SessionManager::open(&memory_path).await.unwrap();
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&legacy.pool)
            .await
            .unwrap();
        for statement in [
            "INSERT INTO sessions (id, name, created_at, updated_at, messages) VALUES ('old-thread', 'old name', 'old', 'old', '[]')",
            "INSERT INTO runtime_requests (namespace, thread_id, request_id, user_message, trace_id, snapshot_fingerprint, state, created_at, updated_at) VALUES ('runtime', 'old-thread', 'old-request', 'old message', 'old-trace', 'old-snapshot', 'accepted', 'old', 'old')",
            "ALTER TABLE sessions DROP COLUMN pinned",
            "ALTER TABLE runtime_requests DROP COLUMN runtime_error_json",
            "ALTER TABLE runtime_request_receipts DROP COLUMN runtime_error_json",
            "ALTER TABLE ecc_cycles DROP COLUMN verdict",
            "DROP INDEX idx_runtime_dependency_resource",
            "DROP INDEX idx_runtime_dependency_unfinished_resource",
            "CREATE INDEX idx_runtime_dependency_active_resource ON runtime_dependency_work(resource)",
        ] {
            sqlx::query(statement).execute(&legacy.pool).await.unwrap();
        }
        legacy.close().await;

        let limits = claw_api::budget::StorageLimits::default();
        let budget = crate::storage_budget::StorageBudget::new(
            root,
            &memory_path,
            &graph_path,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let blocker = Arc::new(PauseOnceLimiter {
            inner: Arc::clone(&budget),
            armed: AtomicBool::new(false),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory_path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();

        for iteration in 0..2 {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(vfs.options(SqliteConnectOptions::new().filename(&memory_path)))
                .await
                .unwrap();
            let limiter: Arc<dyn StorageLimiter> = blocker.clone();
            let manager = Arc::new(
                SessionManager::from_shared_pool(pool, &limits, limiter, Some(vfs.clone()))
                    .await
                    .unwrap(),
            );

            if iteration == 0 {
                blocker.armed.store(true, Ordering::Release);
                let waiting = {
                    let manager = Arc::clone(&manager);
                    tokio::spawn(async move { manager.bind_storage_limits(limits, 30).await })
                };
                tokio::time::timeout(Duration::from_secs(5), blocker.entered.notified())
                    .await
                    .expect("storage binding must reach its reservation");
                waiting.abort();
                assert!(waiting.await.unwrap_err().is_cancelled());
                assert!(manager.storage.get().is_none());
                blocker.release.notify_one();
                tokio::time::timeout(Duration::from_secs(10), async {
                    while manager.storage.get().is_none() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the real storage binding must finish after its waiter is cancelled");
            } else {
                manager.bind_storage_limits(limits, 30).await.unwrap();
            }
            assert_eq!(manager.storage.get().unwrap().limits, limits);
            let backup_path = root.join("memory-backups");
            manager
                .bind_storage_layout("graph-original", &backup_path)
                .await
                .unwrap();
            assert!(matches!(
                manager
                    .bind_storage_layout("graph-other", &backup_path)
                    .await,
                Err(ClawError::Config(_))
            ));
            let stored_graph: String = sqlx::query_scalar(
                "SELECT graph_database FROM runtime_storage_layout WHERE id = 1",
            )
            .fetch_one(&manager.pool)
            .await
            .unwrap();
            assert_eq!(stored_graph, "graph-original");

            let name: String =
                sqlx::query_scalar("SELECT name FROM sessions WHERE id = 'old-thread'")
                    .fetch_one(&manager.pool)
                    .await
                    .unwrap();
            let trace: String = sqlx::query_scalar(
                "SELECT trace_id FROM runtime_requests WHERE namespace = 'runtime' AND thread_id = 'old-thread' AND request_id = 'old-request'",
            )
            .fetch_one(&manager.pool)
            .await
            .unwrap();
            assert_eq!(name, "old name");
            assert_eq!(trace, "old-trace");
            for (table, column) in [
                ("sessions", "pinned"),
                ("runtime_requests", "runtime_error_json"),
                ("runtime_request_receipts", "runtime_error_json"),
                ("ecc_cycles", "verdict"),
            ] {
                let count: i64 =
                    sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
                        .bind(table)
                        .bind(column)
                        .fetch_one(&manager.pool)
                        .await
                        .unwrap();
                assert_eq!(count, 1, "{table}.{column} must be migrated");
            }
            let indexes: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND name LIKE 'idx_runtime_dependency_%' ORDER BY name",
            )
            .fetch_all(&manager.pool)
            .await
            .unwrap();
            assert_eq!(
                indexes,
                vec![
                    "idx_runtime_dependency_resource".to_string(),
                    "idx_runtime_dependency_unfinished_resource".to_string(),
                ]
            );
            assert_eq!(budget.status().await.unwrap().reservations, 0);
            manager.close().await;
        }
    }

    #[tokio::test]
    async fn managed_storage_binding_retains_reservation_when_settlement_fails() {
        use claw_api::storage_budget::{
            StorageDemand, StorageLimiter, StorageReservation, WalAllocation, WalAllocationReceipt,
            WalDatabase,
        };
        use std::sync::atomic::AtomicBool;

        struct FailReceiptLimiter {
            inner: Arc<crate::storage_budget::StorageBudget>,
            armed: AtomicBool,
            attempts: Arc<AtomicUsize>,
        }

        struct FailReceiptReservation {
            inner: Box<dyn StorageReservation>,
            attempts: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl StorageReservation for FailReceiptReservation {
            async fn commit(&mut self) -> Result<(), ClawError> {
                self.inner.commit().await
            }

            async fn release(&mut self) -> Result<(), ClawError> {
                self.inner.release().await
            }

            async fn wal_allocation(&mut self) -> Result<WalAllocation, ClawError> {
                self.inner.wal_allocation().await
            }

            async fn commit_with_wal_receipt(
                &mut self,
                _receipt: &WalAllocationReceipt,
            ) -> Result<(), ClawError> {
                self.attempts.fetch_add(1, Ordering::AcqRel);
                Err(ClawError::Busy {
                    scope: "storage_accounting".to_string(),
                    limit: 1,
                    active: 1,
                })
            }

            async fn release_with_wal_receipt(
                &mut self,
                receipt: &WalAllocationReceipt,
            ) -> Result<(), ClawError> {
                self.inner.release_with_wal_receipt(receipt).await
            }
        }

        #[async_trait::async_trait]
        impl StorageLimiter for FailReceiptLimiter {
            async fn reserve(
                &self,
                demands: &[StorageDemand],
            ) -> Result<Box<dyn StorageReservation>, ClawError> {
                let guard = self.inner.reserve(demands).await?;
                if self.armed.swap(false, Ordering::AcqRel) {
                    Ok(Box::new(FailReceiptReservation {
                        inner: guard,
                        attempts: Arc::clone(&self.attempts),
                    }))
                } else {
                    Ok(guard)
                }
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory_path = root.join("memory.sqlite3");
        let graph_path = root.join("graph.sqlite3");
        std::fs::File::create(&graph_path).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let legacy = SessionManager::open(&memory_path).await.unwrap();
        sqlx::query("PRAGMA journal_mode = WAL")
            .execute(&legacy.pool)
            .await
            .unwrap();
        legacy.close().await;

        let limits = claw_api::budget::StorageLimits::default();
        let budget = crate::storage_budget::StorageBudget::new(
            root,
            &memory_path,
            &graph_path,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let limiter = Arc::new(FailReceiptLimiter {
            inner: Arc::clone(&budget),
            armed: AtomicBool::new(false),
            attempts: Arc::new(AtomicUsize::new(0)),
        });
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &memory_path,
            WalDatabase::Memory,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&memory_path)))
            .await
            .unwrap();
        let binding_limiter: Arc<dyn StorageLimiter> = limiter.clone();
        let manager = SessionManager::from_shared_pool(pool, &limits, binding_limiter, Some(vfs))
            .await
            .unwrap();

        limiter.armed.store(true, Ordering::Release);
        let error = manager.bind_storage_limits(limits, 30).await.unwrap_err();
        assert!(claw_memory::sqlite::is_managed_wal_settlement_pending(
            &error
        ));
        assert_eq!(limiter.attempts.load(Ordering::Acquire), 3);
        assert!(manager.storage.get().is_none());
        let stored: String =
            sqlx::query_scalar("SELECT limits_json FROM runtime_storage_limits WHERE id = 1")
                .fetch_one(&manager.pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<claw_api::budget::StorageLimits>(&stored).unwrap(),
            limits
        );
        assert_eq!(budget.status().await.unwrap().reservations, 1);
        manager.close().await;
    }

    async fn retention_fixture() -> (
        tempfile::TempDir,
        SessionManager,
        crate::CheckpointManager,
        Arc<crate::SqliteCheckpointStore>,
    ) {
        retention_fixture_with_limits(claw_api::budget::StorageLimits::default()).await
    }

    async fn retention_fixture_with_limits(
        limits: claw_api::budget::StorageLimits,
    ) -> (
        tempfile::TempDir,
        SessionManager,
        crate::CheckpointManager,
        Arc<crate::SqliteCheckpointStore>,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("graph.sqlite3");
        std::fs::File::create(&database).unwrap();
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let checkpoints = crate::CheckpointManager::new(&url).await.unwrap();
        let store = Arc::new(crate::SqliteCheckpointStore::new(&url).await.unwrap());
        let graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        ));
        let backups = Arc::new(crate::StateBackupManager::new(
            directory.path().join("memory.sqlite3"),
            directory.path().join("backups"),
            3,
        ));
        let manager = test_manager().await;
        manager.bind_storage_limits(limits, 30).await.unwrap();
        manager
            .bind_retention(graph, store.clone(), backups)
            .unwrap();
        (directory, manager, checkpoints, store)
    }

    #[derive(Clone, Default)]
    struct ControlledRetentionLimiter {
        calls: Arc<AtomicUsize>,
        reject: bool,
        reserve_entered: Arc<tokio::sync::Notify>,
        reserve_release: Arc<tokio::sync::Notify>,
        commit_entered: Arc<tokio::sync::Notify>,
        commit_release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageLimiter for ControlledRetentionLimiter {
        async fn reserve(
            &self,
            demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.reject || call != 0 {
                return Err(ClawError::ResourceLimit("test storage limit".to_string()));
            }
            assert_eq!(demands.len(), 1);
            assert_eq!(
                demands[0].class,
                claw_api::storage_budget::StorageClass::MemoryWalRecovery
            );
            assert_eq!(demands[0].bytes, 8_912_896);
            self.reserve_entered.notify_one();
            self.reserve_release.notified().await;
            Ok(Box::new(self.clone()))
        }
    }

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageReservation for ControlledRetentionLimiter {
        async fn commit(&mut self) -> Result<(), ClawError> {
            self.commit_entered.notify_one();
            self.commit_release.notified().await;
            Ok(())
        }

        async fn release(&mut self) -> Result<(), ClawError> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct EventReservationCounts {
        reserved: AtomicUsize,
        committed: AtomicUsize,
        released: AtomicUsize,
    }

    #[derive(Clone)]
    struct EventReservationLimiter(Arc<EventReservationCounts>);

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageLimiter for EventReservationLimiter {
        async fn reserve(
            &self,
            _demands: &[claw_api::storage_budget::StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            self.0.reserved.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(self.clone()))
        }
    }

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageReservation for EventReservationLimiter {
        async fn commit(&mut self) -> Result<(), ClawError> {
            self.0.committed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn release(&mut self) -> Result<(), ClawError> {
            self.0.released.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn full_outstanding_claim_rolls_back_before_returning_busy() {
        let mgr = test_manager().await;
        let limits = claw_api::budget::StorageLimits {
            max_dedup_entries: 2,
            ..Default::default()
        };
        mgr.bind_storage_limits(limits, 30).await.unwrap();
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-busy",
                request_id: "original",
                trace_id: "original-trace",
                snapshot_fingerprint: "sha256:original",
            },
            "original message",
            "default-agent",
            "original-run",
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO runtime_request_receipts \
             (namespace, thread_id, request_id, payload_digest, trace_id, snapshot_fingerprint, \
              agent_id, run_id, lifecycle_state, last_sequence, accepted_at, completed_at, expires_at) \
             VALUES ('runtime', 'old-thread', 'old-request', 'digest', 'old-trace', 'sha256:old', \
                     'default-agent', 'old-run', 'completed', 0, 'old', 'old', 0)",
        )
        .execute(&mgr.pool)
        .await
        .unwrap();
        let counts = Arc::new(EventReservationCounts::default());
        mgr.bind_storage_limiter(Arc::new(EventReservationLimiter(Arc::clone(&counts))))
            .unwrap();

        let error = mgr
            .begin_request_with_agent_and_profile_and_input_bounded(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread-busy",
                    request_id: "second",
                    trace_id: "second-trace",
                    snapshot_fingerprint: "sha256:second",
                },
                "second message",
                "default-agent",
                "second-run",
                &AgentToolProfile::all(),
                &[],
                Some(1),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ClawError::Busy { ref scope, limit: 1, active: 1 }
                if scope == "runtime_outstanding"
        ));
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
        let receipts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_request_receipts WHERE request_id = 'old-request'",
        )
        .fetch_one(&mgr.pool)
        .await
        .unwrap();
        assert_eq!(
            receipts, 1,
            "the transaction must restore its receipt deletion"
        );
        assert!(
            mgr.get_request("runtime", "thread-busy", "second")
                .await
                .unwrap()
                .is_none()
        );
        let replay = mgr
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread-busy",
                    request_id: "original",
                    trace_id: "unused-new-trace",
                    snapshot_fingerprint: "sha256:original",
                },
                "original message",
                "default-agent",
                "unused-new-run",
            )
            .await
            .unwrap();
        assert!(matches!(
            replay,
            RequestStart::Existing(record)
                if record.trace_id == "original-trace" && record.run_id == "original-run"
        ));
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn tool_recovery_survives_restart_and_pages_without_clearing_isolation() {
        use crate::execution::{ToolRecoveryCheckpoint, ToolRecoveryStore};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.sqlite3");
        let manager = SessionManager::open(&path).await.unwrap();
        for (tool_name, isolated) in [("alpha", true), ("beta", true), ("alpha", false)] {
            manager
                .save_tool_recovery(&ToolRecoveryCheckpoint {
                    tool_name: tool_name.to_string(),
                    isolated,
                })
                .await
                .unwrap();
        }
        manager.close().await;
        let reopened = SessionManager::open(&path).await.unwrap();
        let first = reopened.tool_recovery_page(None, 1, 1024).await.unwrap();
        assert_eq!(first.records.len(), 1);
        assert_eq!(first.records[0].tool_name, "alpha");
        assert!(first.records[0].isolated);
        assert!(first.has_more);
        let second = reopened
            .tool_recovery_page(first.next_cursor.as_deref(), 1, 1024)
            .await
            .unwrap();
        assert_eq!(second.records.len(), 1);
        assert_eq!(second.records[0].tool_name, "beta");
        assert!(second.records[0].isolated);
        assert!(!second.has_more);
        assert!(reopened.tool_recovery_page(None, 1, 1).await.is_err());
        reopened.close().await;
    }

    #[tokio::test]
    async fn dependency_capacity_preserves_uncertain_work_and_migrates_old_index() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.sqlite3");
        let manager = SessionManager::open(&path).await.unwrap();
        manager
            .bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
            .await
            .unwrap();
        let budget = claw_api::budget::TaskBudget::new(
            claw_api::budget::ResourceLimits::default(),
            std::time::Instant::now(),
        )
        .unwrap()
        .checkpoint()
        .unwrap();
        let owners: Vec<_> = (0..9)
            .map(|index| crate::GraphOwner {
                namespace: "runtime".to_string(),
                thread_id: "thread".to_string(),
                request_id: format!("request-{index}"),
                trace_id: format!("trace-{index}"),
            })
            .collect();
        for owner in &owners {
            manager
                .begin_request_with_agent_and_profile_and_input_bounded_with_budget(
                    RequestIdentity {
                        namespace: &owner.namespace,
                        thread_id: &owner.thread_id,
                        request_id: &owner.request_id,
                        trace_id: &owner.trace_id,
                        snapshot_fingerprint: "snapshot",
                    },
                    "input",
                    "default-agent",
                    &format!("run-{}", owner.request_id),
                    &AgentToolProfile::all(),
                    &[],
                    None,
                    &budget,
                )
                .await
                .unwrap();
        }
        let resource = "provider:shared";
        manager
            .begin_dependency_work(&owners[0], "call", resource, &budget)
            .await
            .unwrap();
        manager
            .mark_dependency_uncertain(&owners[0], "call")
            .await
            .unwrap();
        sqlx::query("CREATE UNIQUE INDEX idx_runtime_dependency_active_resource ON runtime_dependency_work(resource) WHERE status IN ('prepared', 'uncertain')")
            .execute(&manager.pool)
            .await
            .unwrap();
        manager.close().await;
        drop(manager);

        let first = Arc::new(SessionManager::open(&path).await.unwrap());
        let second = Arc::new(SessionManager::open(&path).await.unwrap());
        first
            .bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
            .await
            .unwrap();
        let (old_index,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_runtime_dependency_active_resource'",
        )
        .fetch_one(&first.pool)
        .await
        .unwrap();
        assert_eq!(old_index, 0);
        let retained = first
            .dependency_work_for_resource(resource)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.owner, owners[0]);
        assert!(retained.uncertain);
        for owner in owners.iter().take(7).skip(1) {
            first
                .begin_dependency_work(owner, "call", resource, &budget)
                .await
                .unwrap();
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let mut tasks = Vec::new();
        for (manager, owner) in [
            (Arc::clone(&first), owners[7].clone()),
            (Arc::clone(&second), owners[8].clone()),
        ] {
            let barrier = Arc::clone(&barrier);
            let budget = budget.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let result = manager
                    .begin_dependency_work(&owner, "call", resource, &budget)
                    .await;
                (owner, result)
            }));
        }
        barrier.wait().await;
        let mut blocked = None;
        let mut accepted = 0;
        for task in tasks {
            let (owner, result) = task.await.unwrap();
            match result {
                Ok(()) => accepted += 1,
                Err(ClawError::Busy {
                    scope,
                    limit,
                    active,
                }) => {
                    assert_eq!(scope, "dependency_resource");
                    assert_eq!((limit, active), (8, 8));
                    blocked = Some(owner);
                }
                Err(error) => panic!("unexpected dependency reservation error: {error}"),
            }
        }
        assert_eq!(accepted, 1);
        let blocked = blocked.expect("one reservation must hit the limit");
        first
            .complete_dependency_work(&owners[1], "call")
            .await
            .unwrap();
        assert!(matches!(
            first.begin_dependency_work(&owners[1], "call", resource, &budget).await,
            Err(ClawError::Busy { ref scope, .. }) if scope == "dependency_call"
        ));
        first
            .begin_dependency_work(&blocked, "call", resource, &budget)
            .await
            .unwrap();
        let (active, uncertain): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), SUM(CASE WHEN status = 'uncertain' THEN 1 ELSE 0 END) FROM runtime_dependency_work WHERE resource = ? AND status != 'completed'",
        )
        .bind(resource)
        .fetch_one(&first.pool)
        .await
        .unwrap();
        assert_eq!((active, uncertain), (8, 1));

        let mut limited_budget = budget.clone();
        limited_budget.limits.active_tasks = 2;
        for index in 0..3 {
            let owner = crate::GraphOwner {
                namespace: "runtime".to_string(),
                thread_id: "thread".to_string(),
                request_id: format!("limited-{index}"),
                trace_id: format!("limited-trace-{index}"),
            };
            first
                .begin_request_with_agent_and_profile_and_input_bounded_with_budget(
                    RequestIdentity {
                        namespace: &owner.namespace,
                        thread_id: &owner.thread_id,
                        request_id: &owner.request_id,
                        trace_id: &owner.trace_id,
                        snapshot_fingerprint: "snapshot",
                    },
                    "input",
                    "default-agent",
                    &format!("run-{}", owner.request_id),
                    &AgentToolProfile::all(),
                    &[],
                    None,
                    &limited_budget,
                )
                .await
                .unwrap();
            let result = first
                .begin_dependency_work(&owner, "call", "provider:limited", &limited_budget)
                .await;
            if index < 2 {
                result.unwrap();
            } else {
                assert!(matches!(
                    result,
                    Err(ClawError::Busy { ref scope, limit: 2, active: 2 })
                        if scope == "dependency_resource"
                ));
            }
        }
        first.close().await;
        second.close().await;
    }

    #[tokio::test]
    async fn failed_event_reason_survives_reopening_the_request() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.sqlite3");
        let manager = SessionManager::open(&path).await.unwrap();
        manager
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace",
                    snapshot_fingerprint: "snapshot",
                },
                "input",
                "default-agent",
                "run",
            )
            .await
            .unwrap();
        let error = RuntimeErrorInfo {
            code: "busy".to_string(),
            message: "runtime is busy (storage_accounting: 1/1)".to_string(),
            retryable: true,
            recovery_required: false,
            audit_reference: None,
        };
        let event = RuntimeEvent {
            thread_id: "thread".to_string(),
            request_id: "request".to_string(),
            trace_id: "trace".to_string(),
            run_id: Some("run".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence: 1,
            snapshot_fingerprint: "snapshot".to_string(),
            state: RunLifecycleState::Failed,
            kind: RuntimeEventKind::Failed {
                error: error.clone(),
            },
        };
        manager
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
            .await
            .unwrap();
        manager.close().await;
        drop(manager);
        let reopened = SessionManager::open(&path).await.unwrap();
        let by_request = reopened
            .get_request("runtime", "thread", "request")
            .await
            .unwrap()
            .unwrap();
        let by_run = reopened
            .get_request_by_run("runtime", "run")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_request.error, Some(error.clone()));
        assert_eq!(by_run.error, Some(error));
        reopened.close().await;
    }

    #[tokio::test]
    async fn persisted_request_budget_cannot_clear_read_only() {
        let manager = test_manager().await;
        manager
            .bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
            .await
            .unwrap();
        let budget = claw_api::budget::TaskBudget::new(
            claw_api::budget::ResourceLimits::default(),
            std::time::Instant::now(),
        )
        .unwrap();
        budget.restrict_to_read_only();
        let tokens = crate::context::TokenEstimator::estimate_message(&sample_message("request"));
        let context = claw_api::budget::ContextBudgetSnapshot {
            context_window: 2048,
            output_reserve: 64,
            headroom: 256,
            system_tokens: 0,
            tool_schema_tokens: 0,
            input_parts_tokens: 0,
            conversation_tokens: tokens,
            conversation_messages: 1,
            protected_tokens: tokens,
            protected_messages: 1,
            selected_tokens: tokens,
            selected_messages: 1,
            request_upper_bound: 320 + tokens,
            outcome: claw_api::budget::ContextBudgetOutcome::Fits,
        };
        budget.record_agent_context_budget(context).unwrap();
        let checkpoint = budget.checkpoint().unwrap();
        manager
            .begin_request_with_agent_and_profile_and_input_bounded_with_budget(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace",
                    snapshot_fingerprint: "snapshot",
                },
                "request",
                "default-agent",
                "run",
                &AgentToolProfile::all(),
                &[],
                None,
                &checkpoint,
            )
            .await
            .unwrap();
        let mut relaxed = checkpoint.clone();
        relaxed.read_only = false;
        assert!(
            manager
                .update_request_budget("runtime", "thread", "request", &relaxed)
                .await
                .is_err()
        );
        let stored = manager
            .get_request("runtime", "thread", "request")
            .await
            .unwrap()
            .unwrap();
        let stored = stored.budget.unwrap();
        assert!(stored.read_only);
        assert_eq!(stored.agent_context_budget, Some(context));
        let mut malformed = stored.clone();
        malformed
            .agent_context_budget
            .as_mut()
            .unwrap()
            .request_upper_bound += 1;
        assert!(matches!(
            manager
                .update_request_budget("runtime", "thread", "request", &malformed)
                .await,
            Err(ClawError::Config(_))
        ));
        assert_eq!(
            manager
                .get_request("runtime", "thread", "request")
                .await
                .unwrap()
                .unwrap()
                .budget,
            Some(stored.clone())
        );
        sqlx::query("UPDATE runtime_requests SET budget_json=? WHERE namespace='runtime' AND thread_id='thread' AND request_id='request'")
            .bind(serde_json::to_string(&malformed).unwrap()).execute(&manager.pool).await.unwrap();
        assert!(matches!(
            manager.get_request("runtime", "thread", "request").await,
            Err(ClawError::Serialization(_))
        ));
        sqlx::query("UPDATE runtime_requests SET budget_json=? WHERE namespace='runtime' AND thread_id='thread' AND request_id='request'")
            .bind(serde_json::to_string(&stored).unwrap()).execute(&manager.pool).await.unwrap();
        assert_eq!(
            manager
                .get_request("runtime", "thread", "request")
                .await
                .unwrap()
                .unwrap()
                .budget,
            Some(stored)
        );
        manager.close().await;
    }

    pub(super) async fn retention_completed_request(
        manager: &SessionManager,
        index: usize,
    ) -> crate::GraphOwner {
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: format!("thread-{index}"),
            request_id: format!("request-{index}"),
            trace_id: format!("trace-{index}"),
        };
        manager
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: &owner.namespace,
                    thread_id: &owner.thread_id,
                    request_id: &owner.request_id,
                    trace_id: &owner.trace_id,
                    snapshot_fingerprint: "snapshot",
                },
                "request",
                "default-agent",
                &format!("agent:{}", owner.trace_id),
            )
            .await
            .unwrap();
        manager
            .update_request_lifecycle(RequestLifecycleUpdate {
                namespace: &owner.namespace,
                thread_id: &owner.thread_id,
                request_id: &owner.request_id,
                lifecycle_state: RunLifecycleState::Completed,
                sequence: 1,
                messages: &[],
                ack_required: false,
                recovery_action: None,
            })
            .await
            .unwrap();
        owner
    }

    pub(super) async fn retention_graph(
        store: &crate::SqliteCheckpointStore,
        owner: &crate::GraphOwner,
        phase: crate::ToolActionPhase,
    ) -> String {
        use crate::CheckpointStore;
        let run_id = format!("agent:{}:tool:call", owner.trace_id);
        let now = chrono::Utc::now();
        let action = claw_api::Action::new(
            "call",
            claw_api::ActionKind::Custom("test".to_string()),
            "test",
            serde_json::json!({}),
        );
        let checkpoint = crate::GraphCheckpoint {
            graph_version: crate::GRAPH_VERSION,
            run_id: run_id.clone(),
            thread_id: owner.trace_id.clone(),
            status: crate::RunStatus::Completed,
            current_node: crate::NodeId::Complete,
            sequence: 1,
            state: crate::GraphState {
                skill_plan: None,
                goal: "agent tool dispatch".to_string(),
                action,
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: Some("snapshot".to_string()),
                budget: None,
            },
            interrupt: None,
            updated_at: now,
            owner: Some(owner.clone()),
            collected: false,
        };
        let step = crate::GraphStep {
            run_id: run_id.clone(),
            sequence: 1,
            node: crate::NodeId::Complete,
            status: crate::RunStatus::Completed,
            action_id: "call".to_string(),
            idempotency_key: format!("{run_id}:call"),
            committed: true,
            created_at: now,
        };
        store.save(&checkpoint, &step, None).await.unwrap();
        store
            .save_action(&crate::ToolActionRecord {
                result_metadata: None,
                run_id: run_id.clone(),
                action_id: "call".to_string(),
                tool_name: "test".to_string(),
                idempotency_key: format!("{run_id}:call"),
                semantics: claw_api::ToolSemantics::default(),
                phase,
                output: Some(claw_api::ToolOutput::text("ok")),
                error: None,
                updated_at: now,
                recovery: None,
            })
            .await
            .unwrap();
        run_id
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
            content: content.to_string().into(),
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
                content: "hi there".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        mgr.save_messages(&session.id, &messages).await.unwrap();

        let fetched = mgr.get(&session.id).await.unwrap().unwrap();
        assert_eq!(fetched.messages.len(), 2);
        assert_eq!(fetched.messages[0].content, "hello".into());
        assert_eq!(fetched.messages[1].content, "hi there".into());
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
        assert_eq!(s.messages[0].content, "first".into());

        // Replace with new messages
        mgr.save_messages(
            &session.id,
            &[sample_message("second"), sample_message("third")],
        )
        .await
        .unwrap();
        let s = mgr.get(&session.id).await.unwrap().unwrap();
        assert_eq!(s.messages.len(), 2);
        assert_eq!(s.messages[0].content, "second".into());
        assert_eq!(s.messages[1].content, "third".into());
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
                content: "assistant reply".to_string().into(),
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
        assert_eq!(archived.messages[0].content, "retain me".into());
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ack_event_compaction_reserves_writer_before_reading() {
        use std::sync::atomic::AtomicBool;

        const THREAD: &str = "compaction-race-thread";
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("memory.sqlite3");
        let manager = SessionManager::open(&path).await.unwrap();
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
            .fetch_one(&manager.pool)
            .await
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        manager.ensure_session("peer", "before").await.unwrap();
        let identity = || RequestIdentity {
            namespace: "runtime",
            thread_id: THREAD,
            request_id: "compaction-race-request",
            trace_id: "compaction-race-trace",
            snapshot_fingerprint: "sha256:compaction-race",
        };
        let RequestStart::Created(original) = manager
            .begin_request(identity(), "original payload")
            .await
            .unwrap()
        else {
            panic!("the fixture must create its original request");
        };
        let event = RuntimeEvent {
            thread_id: THREAD.into(),
            request_id: original.request_id.clone(),
            trace_id: original.trace_id.clone(),
            run_id: Some(original.run_id.clone()),
            agent_id: Some(original.agent_id.clone()),
            sequence: 1,
            snapshot_fingerprint: original.snapshot_fingerprint.clone(),
            state: RunLifecycleState::CompletedPendingAck,
            kind: RuntimeEventKind::AckRequired,
        };
        manager
            .persist_runtime_event(
                "runtime",
                RuntimeEventPersistence {
                    event: &event,
                    messages: &[],
                    recovery_action: None,
                    ack_required: true,
                    ecc: None,
                },
            )
            .await
            .unwrap();
        manager
            .update_request_lifecycle(RequestLifecycleUpdate {
                namespace: "runtime",
                thread_id: THREAD,
                request_id: &original.request_id,
                lifecycle_state: RunLifecycleState::Completed,
                sequence: 1,
                messages: &[],
                ack_required: false,
                recovery_action: None,
            })
            .await
            .unwrap();

        assert_eq!(
            manager
                .runtime_events_since("runtime", THREAD, &original.request_id, 0)
                .await
                .unwrap()
                .len(),
            1
        );
        let mut peer = sqlx::SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&path)
                .busy_timeout(Duration::ZERO),
        )
        .await
        .unwrap();
        let (start, started) = tokio::sync::oneshot::channel();
        let (settled, settlement) = std::sync::mpsc::channel();
        let peer_worker = tokio::spawn(async move {
            let first = if matches!(
                tokio::time::timeout(Duration::from_secs(3), started).await,
                Ok(Ok(()))
            ) {
                match tokio::time::timeout(
                    Duration::from_secs(1),
                    sqlx::query("UPDATE sessions SET name = 'during' WHERE id = 'peer'")
                        .execute(&mut peer),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(sqlx::Error::Protocol("peer write timed out".into())),
                }
            } else {
                Err(sqlx::Error::Protocol(
                    "compaction read was not observed".into(),
                ))
            };
            let _ = settled.send(());
            (peer, first)
        });
        let reached = Arc::new(AtomicBool::new(false));
        let replied = Arc::new(AtomicBool::new(false));
        let mut connection = manager.pool.acquire().await.unwrap();
        {
            let reached = Arc::clone(&reached);
            let replied = Arc::clone(&replied);
            let mut start = Some(start);
            let mut steps = 0;
            connection
                .lock_handle()
                .await
                .unwrap()
                .set_progress_handler(1, move || {
                    steps += 1;
                    // With the pinned SQLite and compaction SQL, step 20 is in
                    // the first SELECT, after it has acquired its read snapshot.
                    if steps == 20 {
                        reached.store(true, Ordering::SeqCst);
                        if let Some(start) = start.take() {
                            let _ = start.send(());
                        }
                        replied.store(
                            settlement.recv_timeout(Duration::from_secs(2)).is_ok(),
                            Ordering::SeqCst,
                        );
                    }
                    true
                });
        }
        let cleanup = tokio::time::timeout(Duration::from_secs(5), async {
            SessionManager::delete_runtime_event_details_on_connection(
                &mut connection,
                "runtime",
                THREAD,
                &original.request_id,
                Some(&original.trace_id),
            )
            .await
            .map_err(MemoryWriteFailure::into_error)
        })
        .await;
        let peer_outcome = peer_worker.await;
        let (mut peer, first) = peer_outcome.expect("the peer must settle before assertions");
        assert!(
            matches!(&cleanup, Ok(Ok(()))),
            "compaction must remain bounded without a stale snapshot: {cleanup:?}; peer={first:?}"
        );
        connection
            .lock_handle()
            .await
            .unwrap()
            .remove_progress_handler();
        assert!(
            reached.load(Ordering::SeqCst),
            "the read boundary must be observed"
        );
        assert!(
            replied.load(Ordering::SeqCst),
            "the peer receipt must be bounded"
        );
        assert!(
            matches!(&first, Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("5")),
            "the competing writer must observe SQLite BUSY: {first:?}"
        );
        assert_eq!(manager.get("peer").await.unwrap().unwrap().name, "before");
        assert_eq!(
            sqlx::query("UPDATE sessions SET name = 'after' WHERE id = 'peer'")
                .execute(&mut peer)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
        assert_eq!(manager.get("peer").await.unwrap().unwrap().name, "after");
        let page = manager
            .runtime_events_page("runtime", THREAD, &original.request_id, 0, (64, 512 * 1024))
            .await
            .unwrap();
        assert!(page.events.is_empty());
        assert!(page.resync_required);
        let RequestStart::Existing(replay) = manager
            .begin_request(identity(), "original payload")
            .await
            .unwrap()
        else {
            panic!("compaction must preserve the original replay identity");
        };
        assert_eq!(replay.run_id, original.run_id);
        assert_eq!(replay.trace_id, original.trace_id);
        assert_eq!(replay.snapshot_fingerprint, original.snapshot_fingerprint);
        assert_eq!(replay.lifecycle_state, RunLifecycleState::Completed);
        assert!(!replay.ack_required);
        assert!(acknowledged_payload_digest(&replay.user_message).is_some());
        assert!(matches!(
            manager.begin_request(identity(), "different payload").await,
            Err(ClawError::IdempotencyConflict { .. })
        ));
        peer.close().await.unwrap();
        drop(connection);
        manager.close().await;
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
        let before_ack = mgr
            .delete_runtime_event_details("runtime", "compact-thread", "compact-request")
            .await;
        assert!(matches!(
            before_ack,
            Err(ClawError::Execution(ref message))
                if message.contains("only an acknowledged completed request")
        ));

        let pending_ack = mgr
            .get_request("runtime", "compact-thread", "compact-request")
            .await
            .unwrap()
            .expect("the unacknowledged request must remain intact");
        assert_eq!(
            pending_ack.lifecycle_state,
            RunLifecycleState::CompletedPendingAck
        );
        assert_eq!(pending_ack.last_sequence, 1);
        assert!(pending_ack.ack_required);
        assert_eq!(pending_ack.user_message, "a large request payload");
        assert_eq!(pending_ack.messages, vec![sample_message("large response")]);

        // The facade may receive the same ACK again after its in-memory run
        // control has been removed. Replaying the terminal projection and
        // compacting presentation details must leave the tombstone identity
        // unchanged so the original request can still be replayed.
        mgr.update_request_lifecycle(RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "compact-thread",
            request_id: "compact-request",
            lifecycle_state: RunLifecycleState::Completed,
            sequence: pending_ack.last_sequence,
            messages: &[],
            ack_required: false,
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
        assert_eq!(first_ack.lifecycle_state, RunLifecycleState::Completed);
        assert!(!first_ack.ack_required);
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

        let counts = Arc::new(EventReservationCounts::default());
        mgr.bind_storage_limiter(Arc::new(EventReservationLimiter(Arc::clone(&counts))))
            .unwrap();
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
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 2);

        let record = mgr
            .get_request("runtime", "thread-stale", "request-stale")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.last_sequence, 3);
        assert_eq!(record.lifecycle_state, RunLifecycleState::RecoveryRequired);
        let page = mgr
            .runtime_events_page(
                "runtime",
                "thread-stale",
                "request-stale",
                0,
                (64, 512 * 1024),
            )
            .await
            .unwrap();
        assert!(
            page.resync_required,
            "the missing history requires a snapshot"
        );
        assert!(page.events.is_empty());
        assert_eq!(page.next_sequence, 0);
        let persisted: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM runtime_events WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind("runtime")
        .bind("thread-stale")
        .bind("request-stale")
        .fetch_one(&mgr.pool)
        .await
        .unwrap();
        assert_eq!(persisted.0, 0, "stale events must never enter the ledger");
        assert!(matches!(
            mgr.runtime_events_since("runtime", "thread-stale", "request-stale", 0)
                .await,
            Err(ClawError::ResourceLimit(ref message))
                if message.contains("snapshot resynchronization")
        ));
    }

    #[tokio::test]
    async fn failed_event_commit_keeps_its_reservation() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .unwrap();
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1);
        let mgr = SessionManager::initialize(pool, None, None).await.unwrap();
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-event-failure",
                request_id: "request-event-failure",
                trace_id: "trace-event-failure",
                snapshot_fingerprint: "sha256:event-failure",
            },
            "event failure",
            "default-agent",
            "run-event-failure",
        )
        .await
        .unwrap();
        sqlx::query("CREATE TABLE test_event_parent (id INTEGER PRIMARY KEY)")
            .execute(&mgr.pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE test_event_child (parent_id INTEGER, \
             FOREIGN KEY(parent_id) REFERENCES test_event_parent(id) \
             DEFERRABLE INITIALLY DEFERRED)",
        )
        .execute(&mgr.pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER test_deferred_event_failure AFTER INSERT ON runtime_events \
             BEGIN INSERT INTO test_event_child (parent_id) VALUES (1); END",
        )
        .execute(&mgr.pool)
        .await
        .unwrap();
        let counts = Arc::new(EventReservationCounts::default());
        mgr.bind_storage_limiter(Arc::new(EventReservationLimiter(Arc::clone(&counts))))
            .unwrap();
        let event = RuntimeEvent {
            thread_id: "thread-event-failure".into(),
            request_id: "request-event-failure".into(),
            trace_id: "trace-event-failure".into(),
            run_id: Some("run-event-failure".into()),
            agent_id: Some("default-agent".into()),
            sequence: 1,
            snapshot_fingerprint: "sha256:event-failure".into(),
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::Accepted,
        };

        let error = mgr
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
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            ClawError::Execution(message)
                if message.contains("write outcome is uncertain")
                    && message.to_ascii_lowercase().contains("foreign key")
        ));
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn runtime_event_cannot_advance_a_different_trace() {
        let mgr = test_manager().await;
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-trace-check",
                request_id: "request-trace-check",
                trace_id: "original-trace",
                snapshot_fingerprint: "sha256:trace-check",
            },
            "trace check",
            "default-agent",
            "original-run",
        )
        .await
        .unwrap();
        let counts = Arc::new(EventReservationCounts::default());
        mgr.bind_storage_limiter(Arc::new(EventReservationLimiter(Arc::clone(&counts))))
            .unwrap();
        let mut event = RuntimeEvent {
            thread_id: "thread-trace-check".into(),
            request_id: "request-trace-check".into(),
            trace_id: "other-trace".into(),
            run_id: Some("original-run".into()),
            agent_id: Some("default-agent".into()),
            sequence: 1,
            snapshot_fingerprint: "sha256:trace-check".into(),
            state: RunLifecycleState::Running,
            kind: RuntimeEventKind::Accepted,
        };

        let error = mgr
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
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            ClawError::Execution(message) if message.contains("trace mismatch")
        ));
        let request = mgr
            .get_request("runtime", "thread-trace-check", "request-trace-check")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.trace_id, "original-trace");
        assert_eq!(request.last_sequence, 0);
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_events")
            .fetch_one(&mgr.pool)
            .await
            .unwrap();
        assert_eq!(events, 0);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);

        event.trace_id = "original-trace".into();
        mgr.persist_runtime_event(
            "runtime",
            RuntimeEventPersistence {
                event: &event,
                messages: &[],
                recovery_action: None,
                ack_required: false,
                ecc: None,
            },
        )
        .await
        .unwrap();
        let request = mgr
            .get_request("runtime", "thread-trace-check", "request-trace-check")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.last_sequence, 1);
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 2);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 1);
        assert_eq!(counts.released.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn lifecycle_update_requires_the_original_trace_when_supplied() {
        let mgr = test_manager().await;
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-lifecycle-trace",
                request_id: "request-lifecycle-trace",
                trace_id: "original-trace",
                snapshot_fingerprint: "sha256:lifecycle-trace",
            },
            "lifecycle trace check",
            "default-agent",
            "original-run",
        )
        .await
        .unwrap();
        let update = RequestLifecycleUpdate {
            namespace: "runtime",
            thread_id: "thread-lifecycle-trace",
            request_id: "request-lifecycle-trace",
            lifecycle_state: RunLifecycleState::Running,
            sequence: 1,
            messages: &[],
            ack_required: false,
            recovery_action: None,
        };

        let error = mgr
            .update_request_lifecycle_for_trace(update, "other-trace")
            .await
            .unwrap_err();
        assert!(matches!(
            &error,
            ClawError::Execution(message) if message.contains("trace mismatch")
        ));
        let original = mgr
            .get_request(
                "runtime",
                "thread-lifecycle-trace",
                "request-lifecycle-trace",
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(original.trace_id, "original-trace");
        assert_eq!(original.last_sequence, 0);

        let updated = mgr
            .update_request_lifecycle_for_trace(update, "original-trace")
            .await
            .unwrap();
        assert_eq!(updated.trace_id, "original-trace");
        assert_eq!(updated.last_sequence, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelling_blocked_event_write_keeps_its_reservation() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let mgr = SessionManager::initialize(pool, None, None).await.unwrap();
        mgr.begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "thread-blocked-event",
                request_id: "request-blocked-event",
                trace_id: "trace-blocked-event",
                snapshot_fingerprint: "sha256:blocked-event",
            },
            "blocked event",
            "default-agent",
            "run-blocked-event",
        )
        .await
        .unwrap();
        let mut connection = mgr.pool.acquire().await.unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let entered = std::sync::atomic::AtomicBool::new(false);
        {
            let mut handle = connection.lock_handle().await.unwrap();
            handle
                .create_collation("__claw_test_event_hold", move |left, right| {
                    if !entered.swap(true, Ordering::SeqCst) {
                        let _ = entered_tx.send(());
                        let _ = release_rx.lock().unwrap().recv();
                    }
                    left.cmp(right)
                })
                .unwrap();
        }
        sqlx::query(
            "CREATE TRIGGER test_hold_event BEFORE INSERT ON runtime_events \
             WHEN NEW.event COLLATE __claw_test_event_hold < 'z' BEGIN SELECT 1; END",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
        drop(connection);
        let counts = Arc::new(EventReservationCounts::default());
        mgr.bind_storage_limiter(Arc::new(EventReservationLimiter(Arc::clone(&counts))))
            .unwrap();
        let mgr = Arc::new(mgr);
        let writer = Arc::clone(&mgr);
        let task = tokio::spawn(async move {
            let event = RuntimeEvent {
                thread_id: "thread-blocked-event".into(),
                request_id: "request-blocked-event".into(),
                trace_id: "trace-blocked-event".into(),
                run_id: Some("run-blocked-event".into()),
                agent_id: Some("default-agent".into()),
                sequence: 1,
                snapshot_fingerprint: "sha256:blocked-event".into(),
                state: RunLifecycleState::Running,
                kind: RuntimeEventKind::Accepted,
            };
            writer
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
                .await
        });
        let entered =
            tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(5)))
                .await
                .unwrap();
        if let Err(error) = entered {
            let _ = release_tx.send(());
            task.abort();
            panic!("SQLite event writer did not enter the held operation: {error}");
        }

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(counts.reserved.load(Ordering::SeqCst), 1);
        assert_eq!(counts.committed.load(Ordering::SeqCst), 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
        release_tx.send(()).unwrap();
        let persisted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runtime_events")
            .fetch_one(&mgr.pool)
            .await
            .unwrap();
        assert_eq!(persisted, 0);
        assert_eq!(counts.released.load(Ordering::SeqCst), 0);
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
        mgr.bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
            .await
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("graph.sqlite3");
        std::fs::File::create(&database).unwrap();
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let checkpoints = crate::CheckpointManager::new(&url).await.unwrap();
        let store = Arc::new(crate::SqliteCheckpointStore::new(&url).await.unwrap());
        let graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        ));
        let backups = Arc::new(crate::StateBackupManager::new(
            directory.path().join("memory.sqlite3"),
            directory.path().join("backups"),
            3,
        ));
        mgr.bind_retention(graph, store.clone(), backups).unwrap();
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
        mgr.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_gate_precedes_and_outlives_reservation() {
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        let collectable = retention_completed_request(&manager, 0).await;
        let pending_ack = retention_completed_request(&manager, 1).await;
        sqlx::query(
            "UPDATE runtime_requests SET lifecycle_state = 'completed_pending_ack', ack_required = 1 WHERE thread_id = ? AND request_id = ?",
        )
        .bind(&pending_ack.thread_id)
        .bind(&pending_ack.request_id)
        .execute(&manager.pool)
        .await
        .unwrap();

        let manager = Arc::new(manager);
        let limiter = Arc::new(ControlledRetentionLimiter::default());
        manager.bind_storage_limiter(limiter.clone()).unwrap();
        let first_manager = Arc::clone(&manager);
        let first = tokio::spawn(async move {
            first_manager
                .maintain_runtime_retention_report("runtime", 30, 0, None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), limiter.reserve_entered.notified())
            .await
            .expect("first cleanup must reach the reservation");
        let operation_during_reservation = store.try_collection_lock().await.unwrap();
        let collection_free_during_reservation = operation_during_reservation.is_some();
        drop(operation_during_reservation);
        let during_reservation = tokio::time::timeout(
            Duration::from_secs(5),
            manager.maintain_runtime_retention_report("runtime", 30, 0, None),
        )
        .await
        .expect("a concurrent cleanup must not wait");
        limiter.reserve_release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), limiter.commit_entered.notified())
            .await
            .expect("first cleanup must reach reservation settlement");
        let operation_during_commit = store.try_collection_lock().await.unwrap();
        let collection_free_during_commit = operation_during_commit.is_some();
        drop(operation_during_commit);
        let during_commit = tokio::time::timeout(
            Duration::from_secs(5),
            manager.maintain_runtime_retention_report("runtime", 30, 0, None),
        )
        .await
        .expect("a concurrent cleanup must not wait for settlement");
        limiter.commit_release.notify_one();
        let first = first.await.unwrap().unwrap();

        assert!(
            collection_free_during_reservation,
            "collection lock must not be held while reserving storage"
        );
        assert!(
            collection_free_during_commit,
            "collection lock must not be held while settling storage"
        );
        assert!(matches!(during_reservation, Ok(outcome) if outcome.busy));
        assert!(matches!(during_commit, Ok(outcome) if outcome.busy));
        assert_eq!(limiter.calls.load(Ordering::SeqCst), 1);
        assert_eq!(first.deleted, 1);
        let remaining: Vec<(String, i64)> = sqlx::query_as(
            "SELECT thread_id, ack_required FROM runtime_requests WHERE namespace = 'runtime' ORDER BY thread_id",
        )
        .fetch_all(&manager.pool)
        .await
        .unwrap();
        assert_eq!(remaining, vec![(pending_ack.thread_id, 1)]);
        assert!(
            manager
                .get_request(
                    &collectable.namespace,
                    &collectable.thread_id,
                    &collectable.request_id
                )
                .await
                .unwrap()
                .is_some(),
            "collection must preserve the replay receipt"
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_gate_rechecks_collection_after_reservation() {
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        let owner = retention_completed_request(&manager, 0).await;
        let manager = Arc::new(manager);
        let limiter = Arc::new(ControlledRetentionLimiter::default());
        manager.bind_storage_limiter(limiter.clone()).unwrap();
        let first_manager = Arc::clone(&manager);
        let first = tokio::spawn(async move {
            first_manager
                .maintain_runtime_retention_report("runtime", 30, 0, None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), limiter.reserve_entered.notified())
            .await
            .expect("cleanup must reach the reservation");
        let competing = store.try_collection_lock().await.unwrap();
        let collection_was_available = competing.is_some();
        limiter.reserve_release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), limiter.commit_entered.notified())
            .await
            .expect("reservation must be settled even when collection is busy");
        let (remaining,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(&owner.namespace)
        .bind(&owner.thread_id)
        .bind(&owner.request_id)
        .fetch_one(&manager.pool)
        .await
        .unwrap();
        limiter.commit_release.notify_one();
        let outcome = first.await.unwrap().unwrap();
        drop(competing);

        assert!(collection_was_available);
        assert!(outcome.busy);
        assert_eq!(outcome.deleted, 0);
        assert_eq!(remaining, 1, "busy collection must not delete the request");
        assert_eq!(limiter.calls.load(Ordering::SeqCst), 1);
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_gate_collection_busy_skips_reservation_and_limits_still_fail() {
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        let owner = retention_completed_request(&manager, 0).await;
        let limiter = Arc::new(ControlledRetentionLimiter {
            reject: true,
            ..Default::default()
        });
        manager.bind_storage_limiter(limiter.clone()).unwrap();
        let operation = store.try_collection_lock().await.unwrap().unwrap();

        let busy = manager
            .maintain_runtime_retention_report("runtime", 30, 0, None)
            .await;
        drop(operation);
        let rejected = manager
            .maintain_runtime_retention_report("runtime", 30, 0, None)
            .await;

        assert!(matches!(busy, Ok(outcome) if outcome.busy));
        assert!(matches!(rejected, Err(ClawError::ResourceLimit(_))));
        assert_eq!(limiter.calls.load(Ordering::SeqCst), 1);
        assert!(
            manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_gate_reuses_supplied_guard() {
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        retention_completed_request(&manager, 0).await;
        let guard = manager
            .retention
            .get()
            .unwrap()
            .maintenance
            .try_start()
            .await
            .unwrap()
            .unwrap();
        let outcome = manager
            .maintain_runtime_retention_guarded("runtime", 30, 0, guard.clone())
            .await
            .unwrap();
        assert!(!outcome.busy);
        assert_eq!(outcome.deleted, 1);
        drop(guard);
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_bounds_acknowledged_graphs_with_the_request_rows() {
        use crate::CheckpointStore;
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        let mut runs = Vec::new();
        for index in 0..8 {
            let owner = retention_completed_request(&manager, index).await;
            let run_id = retention_graph(&store, &owner, crate::ToolActionPhase::Committed).await;
            manager
                .maintain_runtime_retention("runtime", 30, 2)
                .await
                .unwrap();
            runs.push((owner, run_id));
        }
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM runtime_requests")
            .fetch_one(&manager.pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
        for (index, (owner, run_id)) in runs.iter().enumerate() {
            assert_eq!(store.load(run_id).await.unwrap().is_some(), index >= 6);
            assert_eq!(
                store.load_action(run_id, "call").await.unwrap().is_some(),
                index >= 6
            );
            assert!(
                manager
                    .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                    .await
                    .unwrap()
                    .is_some(),
                "collected requests must remain replayable during the deduplication window"
            );
        }
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    pub(super) async fn reacquire_retention_locks(
        maintenance: &crate::file_lock::MaintenanceGate,
        store: &crate::SqliteCheckpointStore,
    ) -> (Arc<crate::file_lock::MaintenanceGuard>, std::fs::File) {
        // Acquiring a run lock does not synchronize the two independent file locks.
        loop {
            if let Some(maintenance_guard) = maintenance.try_start().await.unwrap()
                && let Some(operation_guard) = store.try_collection_lock().await.unwrap()
            {
                return (maintenance_guard, operation_guard);
            }
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn cancelled_retention_keeps_graph_locks_until_real_collection_finishes() {
        use crate::CheckpointStore;
        use claw_api::storage_budget::{
            StorageDemand, StorageLimiter, StorageReservation, WalDatabase,
        };
        use std::sync::atomic::AtomicBool;

        struct BlockingLimiter {
            inner: Arc<crate::storage_budget::StorageBudget>,
            armed: AtomicBool,
            entered: Notify,
            release: Notify,
            settlement_entered: Arc<Notify>,
            settlement_release: Arc<Notify>,
        }

        struct BlockingReservation {
            inner: Box<dyn StorageReservation>,
            settlement_entered: Arc<Notify>,
            settlement_release: Arc<Notify>,
        }

        #[async_trait::async_trait]
        impl StorageReservation for BlockingReservation {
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
                self.settlement_entered.notify_one();
                self.settlement_release.notified().await;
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
                let block = self.armed.swap(false, Ordering::AcqRel);
                if block {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                let reservation = self.inner.reserve(demands).await?;
                if block {
                    Ok(Box::new(BlockingReservation {
                        inner: reservation,
                        settlement_entered: Arc::clone(&self.settlement_entered),
                        settlement_release: Arc::clone(&self.settlement_release),
                    }))
                } else {
                    Ok(reservation)
                }
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let graph_path = root.join("graph.sqlite3");
        let memory_path = root.join("memory.sqlite3");
        std::fs::File::create(&graph_path).unwrap();
        std::fs::File::create(&memory_path).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let url = format!(
            "sqlite://{}",
            graph_path.to_string_lossy().replace('\\', "/")
        );
        let checkpoints = crate::CheckpointManager::new(&url).await.unwrap();
        let legacy_store = crate::SqliteCheckpointStore::new(&url).await.unwrap();
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: "thread-0".to_string(),
            request_id: "request-0".to_string(),
            trace_id: "trace-0".to_string(),
        };
        let run_id =
            retention_graph(&legacy_store, &owner, crate::ToolActionPhase::Committed).await;
        legacy_store.close().await;
        checkpoints.close().await;

        let limits = claw_api::budget::StorageLimits::default();
        let budget = crate::storage_budget::StorageBudget::new(
            root,
            &memory_path,
            &graph_path,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let blocker = Arc::new(BlockingLimiter {
            inner: Arc::clone(&budget),
            armed: AtomicBool::new(false),
            entered: Notify::new(),
            release: Notify::new(),
            settlement_entered: Arc::new(Notify::new()),
            settlement_release: Arc::new(Notify::new()),
        });
        let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
            &graph_path,
            WalDatabase::Graph,
            limits.wal_per_database_hard_bytes,
        )
        .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(vfs.options(SqliteConnectOptions::new().filename(&graph_path)))
            .await
            .unwrap();
        let limiter: Arc<dyn StorageLimiter> = blocker.clone();
        let store = Arc::new(
            crate::SqliteCheckpointStore::from_shared_pool(
                pool,
                &graph_path,
                &limits,
                limiter,
                Some(vfs.clone()),
            )
            .await
            .unwrap(),
        );
        let graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        ));
        let manager_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let manager = Arc::new(
            SessionManager::initialize(manager_pool, None, None)
                .await
                .unwrap(),
        );
        manager.bind_storage_limits(limits, 30).await.unwrap();
        manager
            .bind_retention(
                Arc::clone(&graph),
                Arc::clone(&store),
                Arc::new(crate::StateBackupManager::new(
                    memory_path,
                    root.join("backups"),
                    3,
                )),
            )
            .unwrap();
        assert_eq!(retention_completed_request(&manager, 0).await, owner);
        let prepared = serde_json::to_string(&GraphGc::Prepared {
            store_id: store.database_identity().unwrap().to_string(),
            run_ids: vec![run_id.clone()],
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
            .bind(prepared)
            .bind(&owner.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();

        let mut observer = sqlx::SqliteConnection::connect_with(
            &vfs.options(SqliteConnectOptions::new().filename(&graph_path)),
        )
        .await
        .unwrap();
        blocker.armed.store(true, Ordering::Release);
        let waiter = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.maintain_runtime_retention("runtime", 30, 10).await })
        };
        tokio::time::timeout(Duration::from_secs(5), blocker.entered.notified())
            .await
            .expect("graph collection must reach its real reservation");
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        let maintenance = manager.retention.get().unwrap().maintenance.clone();
        assert!(maintenance.try_start().await.unwrap().is_none());
        assert!(store.try_collection_lock().await.unwrap().is_none());
        let run_ids = vec![run_id.clone()];
        let mut run_waiter = Box::pin(graph.lock_runs(&run_ids));
        assert!(futures::poll!(run_waiter.as_mut()).is_pending());

        blocker.release.notify_one();
        tokio::time::timeout(
            Duration::from_secs(10),
            blocker.settlement_entered.notified(),
        )
        .await
        .expect("the real graph commit must reach receipt settlement");
        let graph_data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id = ?")
                .bind(&run_id)
                .fetch_one(&mut observer)
                .await
                .unwrap();
        let graph_checkpoint: crate::GraphCheckpoint = serde_json::from_slice(&graph_data).unwrap();
        assert!(graph_checkpoint.collected);
        assert_eq!(budget.status().await.unwrap().reservations, 1);
        assert!(maintenance.try_start().await.unwrap().is_none());
        assert!(store.try_collection_lock().await.unwrap().is_none());
        assert!(futures::poll!(run_waiter.as_mut()).is_pending());
        blocker.settlement_release.notify_one();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let run_guards = tokio::time::timeout_at(deadline, run_waiter)
            .await
            .expect("the run lock must release after the real graph write finishes");
        let (maintenance_guard, operation_guard) =
            tokio::time::timeout_at(deadline, reacquire_retention_locks(&maintenance, &store))
                .await
                .expect("the worker must release maintenance and operation locks");
        drop(run_guards);
        drop(maintenance_guard);
        drop(operation_guard);
        let _: i64 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&manager.pool)
            .await
            .unwrap();
        assert!(store.load(&run_id).await.unwrap().unwrap().collected);
        assert_eq!(budget.status().await.unwrap().reservations, 0);
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 10)
                .await
                .unwrap(),
            1
        );
        assert!(store.load(&run_id).await.unwrap().is_none());
        observer.close().await.unwrap();
        manager.close().await;
        store.close().await;
    }

    #[tokio::test]
    async fn retention_receipts_enforce_the_original_retry_window_and_capacity() {
        let limits = claw_api::budget::StorageLimits {
            max_dedup_entries: 2,
            ..claw_api::budget::StorageLimits::default()
        };
        let (_directory, manager, checkpoints, store) = retention_fixture_with_limits(limits).await;
        let first = retention_completed_request(&manager, 0).await;
        let second = retention_completed_request(&manager, 1).await;
        let (original_expiry,): (i64,) = sqlx::query_as(
            "SELECT dedupe_expires_at FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(&first.namespace)
        .bind(&first.thread_id)
        .bind(&first.request_id)
        .fetch_one(&manager.pool)
        .await
        .unwrap();
        manager
            .set_terminal_retention_days_for_new_requests(1)
            .unwrap();
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            2
        );
        let (receipt_expiry,): (i64,) = sqlx::query_as(
            "SELECT expires_at FROM runtime_request_receipts WHERE namespace = ? AND thread_id = ? AND request_id = ?",
        )
        .bind(&first.namespace)
        .bind(&first.thread_id)
        .bind(&first.request_id)
        .fetch_one(&manager.pool)
        .await
        .unwrap();
        assert_eq!(receipt_expiry, original_expiry);
        let identity = || RequestIdentity {
            namespace: &first.namespace,
            thread_id: &first.thread_id,
            request_id: &first.request_id,
            trace_id: "new-trace-must-not-run",
            snapshot_fingerprint: "snapshot",
        };
        let replay = manager
            .begin_request_with_agent(identity(), "request", "default-agent", "new-run")
            .await
            .unwrap();
        assert!(
            matches!(replay, RequestStart::Existing(record) if record.run_id == format!("agent:{}", first.trace_id))
        );
        assert!(matches!(
            manager
                .begin_request_with_agent(identity(), "different", "default-agent", "new-run")
                .await,
            Err(ClawError::IdempotencyConflict { .. })
        ));
        let third = || RequestIdentity {
            namespace: "runtime",
            thread_id: "thread-2",
            request_id: "request-2",
            trace_id: "trace-2",
            snapshot_fingerprint: "snapshot",
        };
        assert!(matches!(
            manager
                .begin_request_with_agent(third(), "request", "default-agent", "run-2")
                .await,
            Err(ClawError::ResourceLimit(_))
        ));
        sqlx::query("UPDATE runtime_request_receipts SET expires_at = ? WHERE namespace = ? AND thread_id = ? AND request_id = ?")
            .bind(chrono::Utc::now().timestamp() - 1)
            .bind(&first.namespace).bind(&first.thread_id).bind(&first.request_id)
            .execute(&manager.pool).await.unwrap();
        assert!(
            manager
                .begin_request_with_agent(identity(), "request", "default-agent", "new-run")
                .await
                .is_err()
        );
        assert!(matches!(
            manager
                .begin_request_with_agent(third(), "request", "default-agent", "run-2")
                .await
                .unwrap(),
            RequestStart::Created(_)
        ));
        assert!(
            manager
                .get_request(&second.namespace, &second.thread_id, &second.request_id)
                .await
                .unwrap()
                .is_some()
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_processes_no_more_than_sixteen_requests_per_batch() {
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        for index in 0..20 {
            retention_completed_request(&manager, index).await;
        }
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            16
        );
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 0)
                .await
                .unwrap(),
            4
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_recovers_committed_collection_and_refuses_missing_prepared_graph() {
        use crate::CheckpointStore;
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        let before_graph_commit = retention_completed_request(&manager, 0).await;
        let before_id = retention_graph(
            &store,
            &before_graph_commit,
            crate::ToolActionPhase::Committed,
        )
        .await;
        let prepared = serde_json::to_string(&GraphGc::Prepared {
            store_id: store.database_identity().unwrap().to_string(),
            run_ids: vec![before_id.clone()],
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
            .bind(prepared)
            .bind(&before_graph_commit.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 10)
                .await
                .unwrap(),
            1
        );
        assert!(store.load(&before_id).await.unwrap().is_none());
        let owner = retention_completed_request(&manager, 1).await;
        let run_id = retention_graph(&store, &owner, crate::ToolActionPhase::Committed).await;
        let run_ids = vec![run_id.clone()];
        let prepared = serde_json::to_string(&GraphGc::Prepared {
            store_id: store.database_identity().unwrap().to_string(),
            run_ids: run_ids.clone(),
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
            .bind(prepared)
            .bind(&owner.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();
        store.collect_owned_runs(&owner, &run_ids).await.unwrap();
        assert!(store.load(&run_id).await.unwrap().unwrap().collected);
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 10)
                .await
                .unwrap(),
            1
        );
        assert!(store.load(&run_id).await.unwrap().is_none());
        assert!(
            manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some(),
            "collected details must leave a replay receipt"
        );

        let already_purged = retention_completed_request(&manager, 2).await;
        let purged_id =
            retention_graph(&store, &already_purged, crate::ToolActionPhase::Committed).await;
        let purged_ids = vec![purged_id.clone()];
        store
            .collect_owned_runs(&already_purged, &purged_ids)
            .await
            .unwrap();
        let collected = serde_json::to_string(&GraphGc::Collected {
            store_id: store.database_identity().unwrap().to_string(),
            run_ids: purged_ids.clone(),
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
            .bind(collected)
            .bind(&already_purged.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();
        store
            .purge_collected_runs(&already_purged, &purged_ids)
            .await
            .unwrap();
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 10)
                .await
                .unwrap(),
            1
        );
        assert!(
            manager
                .get_request(
                    &already_purged.namespace,
                    &already_purged.thread_id,
                    &already_purged.request_id
                )
                .await
                .unwrap()
                .is_some(),
            "already purged graphs must leave a replay receipt"
        );

        let before_purge = retention_completed_request(&manager, 8).await;
        let before_purge_id =
            retention_graph(&store, &before_purge, crate::ToolActionPhase::Committed).await;
        let before_purge_ids = vec![before_purge_id.clone()];
        store
            .collect_owned_runs(&before_purge, &before_purge_ids)
            .await
            .unwrap();
        let collected = serde_json::to_string(&GraphGc::Collected {
            store_id: store.database_identity().unwrap().to_string(),
            run_ids: before_purge_ids,
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
            .bind(collected)
            .bind(&before_purge.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 30, 10)
                .await
                .unwrap(),
            1
        );
        assert!(store.load(&before_purge_id).await.unwrap().is_none());

        let missing = retention_completed_request(&manager, 3).await;
        let missing_id = format!("agent:{}:tool:missing", missing.trace_id);
        let prepared = serde_json::to_string(&GraphGc::Prepared {
            store_id: store.database_identity().unwrap().to_string(),
            run_ids: vec![missing_id],
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE thread_id = ?")
            .bind(prepared)
            .bind(&missing.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();
        assert!(
            manager
                .maintain_runtime_retention("runtime", 30, 10)
                .await
                .is_err()
        );
        assert!(
            manager
                .get_request(&missing.namespace, &missing.thread_id, &missing.request_id)
                .await
                .unwrap()
                .is_some()
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_preserves_uncertain_graph_actions() {
        use crate::CheckpointStore;
        let (_directory, manager, checkpoints, store) = retention_fixture().await;
        let owner = retention_completed_request(&manager, 3).await;
        let run_id = retention_graph(&store, &owner, crate::ToolActionPhase::Uncertain).await;
        assert!(
            manager
                .maintain_runtime_retention("runtime", 0, 0)
                .await
                .is_err()
        );
        assert!(
            manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .load_action(&run_id, "call")
                .await
                .unwrap()
                .unwrap()
                .phase,
            crate::ToolActionPhase::Uncertain
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_preserves_legacy_graphs_and_rejects_owner_changes() {
        use crate::CheckpointStore;
        let (directory, manager, checkpoints, store) = retention_fixture().await;
        let owner = retention_completed_request(&manager, 4).await;
        let run_id = retention_graph(&store, &owner, crate::ToolActionPhase::Committed).await;
        let mut checkpoint = store.load(&run_id).await.unwrap().unwrap();
        checkpoint.owner.as_mut().unwrap().request_id = "other-request".to_string();
        let step = crate::GraphStep {
            run_id: run_id.clone(),
            sequence: checkpoint.sequence,
            node: checkpoint.current_node,
            status: checkpoint.status,
            action_id: "call".to_string(),
            idempotency_key: format!("{run_id}:call"),
            committed: true,
            created_at: chrono::Utc::now(),
        };
        assert!(store.save(&checkpoint, &step, None).await.is_err());
        assert_eq!(
            store.load(&run_id).await.unwrap().unwrap().owner,
            Some(owner.clone())
        );

        checkpoint.owner = None;
        let url = format!(
            "sqlite://{}",
            directory
                .path()
                .join("graph.sqlite3")
                .to_string_lossy()
                .replace('\\', "/")
        );
        let mut connection = sqlx::SqliteConnection::connect(&url).await.unwrap();
        sqlx::query("UPDATE graph_runs SET owner_namespace = NULL, owner_trace_id = NULL, data = ? WHERE run_id = ?")
            .bind(serde_json::to_vec(&checkpoint).unwrap()).bind(&run_id).execute(&mut connection).await.unwrap();
        connection.close().await.unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = NULL WHERE thread_id = ?")
            .bind(&owner.thread_id)
            .execute(&manager.pool)
            .await
            .unwrap();
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 0, 0)
                .await
                .unwrap(),
            0
        );
        assert!(store.load(&run_id).await.unwrap().unwrap().owner.is_none());
        assert!(
            manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        manager.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_preserves_a_request_needed_by_a_memory_backup() {
        use crate::CheckpointStore;
        let directory = tempfile::tempdir().unwrap();
        let graph_path = directory.path().join("graph.sqlite3");
        let memory_path = directory.path().join("memory.sqlite3");
        std::fs::File::create(&graph_path).unwrap();
        let url = format!(
            "sqlite://{}",
            graph_path.to_string_lossy().replace('\\', "/")
        );
        let checkpoints = crate::CheckpointManager::new(&url).await.unwrap();
        let store = Arc::new(crate::SqliteCheckpointStore::new(&url).await.unwrap());
        let graph = Arc::new(crate::GraphRunner::new(
            Arc::new(crate::ExecutionKernel::with_tools(
                Vec::new(),
                claw_tools::PolicyGate::default(),
            )),
            store.clone(),
        ));
        let backup_dir = directory.path().join("backups");
        std::fs::create_dir(&backup_dir).unwrap();
        let backup_dir = std::fs::canonicalize(backup_dir).unwrap();
        let backups = Arc::new(crate::StateBackupManager::new(
            memory_path.clone(),
            backup_dir.clone(),
            3,
        ));
        let memory = claw_memory::SqliteMemory::open(&memory_path, 1)
            .await
            .unwrap();
        let manager = SessionManager::open(&memory_path).await.unwrap();
        manager
            .bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
            .await
            .unwrap();
        manager
            .bind_storage_layout(store.database_identity().unwrap(), &backup_dir)
            .await
            .unwrap();
        manager
            .bind_retention(graph, store.clone(), backups.clone())
            .unwrap();
        let owner = crate::GraphOwner {
            namespace: "runtime".to_string(),
            thread_id: "backup-thread".to_string(),
            request_id: "backup-request".to_string(),
            trace_id: "backup-trace".to_string(),
        };
        manager
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: &owner.namespace,
                    thread_id: &owner.thread_id,
                    request_id: &owner.request_id,
                    trace_id: &owner.trace_id,
                    snapshot_fingerprint: "snapshot",
                },
                "request",
                "default-agent",
                &format!("agent:{}", owner.trace_id),
            )
            .await
            .unwrap();
        backups.create(&memory).await.unwrap();
        backups
            .verify_memory_restore_layout(store.database_identity().unwrap())
            .await
            .unwrap();
        assert!(
            backups
                .verify_memory_restore_layout("another-graph")
                .await
                .is_err()
        );
        manager
            .update_request_lifecycle(RequestLifecycleUpdate {
                namespace: &owner.namespace,
                thread_id: &owner.thread_id,
                request_id: &owner.request_id,
                lifecycle_state: RunLifecycleState::Completed,
                sequence: 1,
                messages: &[],
                ack_required: false,
                recovery_action: None,
            })
            .await
            .unwrap();
        let run_id = retention_graph(&store, &owner, crate::ToolActionPhase::Committed).await;
        assert_eq!(
            manager
                .maintain_runtime_retention("runtime", 0, 0)
                .await
                .unwrap(),
            0
        );
        assert!(
            manager
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(store.load(&run_id).await.unwrap().is_some());
        manager.close().await;
        memory.close().await;
        store.close().await;
        checkpoints.close().await;
    }

    #[tokio::test]
    async fn retention_never_claims_a_request_from_another_graph_database() {
        use crate::CheckpointStore;
        let directory = tempfile::tempdir().unwrap();
        let graph_a = directory.path().join("graph-a.sqlite3");
        let graph_b = directory.path().join("graph-b.sqlite3");
        let memory_path = directory.path().join("shared-memory.sqlite3");
        std::fs::File::create(&graph_a).unwrap();
        std::fs::File::create(&graph_b).unwrap();
        let url_a = format!("sqlite://{}", graph_a.to_string_lossy().replace('\\', "/"));
        let url_b = format!("sqlite://{}", graph_b.to_string_lossy().replace('\\', "/"));
        let checkpoints_a = crate::CheckpointManager::new(&url_a).await.unwrap();
        let checkpoints_b = crate::CheckpointManager::new(&url_b).await.unwrap();
        let store_a = Arc::new(crate::SqliteCheckpointStore::new(&url_a).await.unwrap());
        let store_b = Arc::new(crate::SqliteCheckpointStore::new(&url_b).await.unwrap());
        let manager_a = SessionManager::open(&memory_path).await.unwrap();
        let manager_b = SessionManager::open(&memory_path).await.unwrap();
        for (manager, store, name) in [
            (&manager_a, &store_a, "backups-a"),
            (&manager_b, &store_b, "backups-b"),
        ] {
            manager
                .bind_storage_limits(claw_api::budget::StorageLimits::default(), 30)
                .await
                .unwrap();
            let graph = Arc::new(crate::GraphRunner::new(
                Arc::new(crate::ExecutionKernel::with_tools(
                    Vec::new(),
                    claw_tools::PolicyGate::default(),
                )),
                store.clone(),
            ));
            let backups = Arc::new(crate::StateBackupManager::new(
                memory_path.clone(),
                directory.path().join(name),
                3,
            ));
            manager
                .bind_retention(graph, store.clone(), backups)
                .unwrap();
        }
        let owner = retention_completed_request(&manager_b, 7).await;
        let run_id = retention_graph(&store_b, &owner, crate::ToolActionPhase::Committed).await;
        assert_eq!(
            manager_a
                .maintain_runtime_retention("runtime", 0, 0)
                .await
                .unwrap(),
            0
        );
        assert!(
            manager_b
                .get_request(&owner.namespace, &owner.thread_id, &owner.request_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(store_b.load(&run_id).await.unwrap().is_some());
        assert_eq!(
            manager_b
                .maintain_runtime_retention("runtime", 0, 0)
                .await
                .unwrap(),
            1
        );
        assert!(store_b.load(&run_id).await.unwrap().is_none());
        manager_a.close().await;
        manager_b.close().await;
        store_a.close().await;
        store_b.close().await;
        checkpoints_a.close().await;
        checkpoints_b.close().await;
    }

    #[tokio::test]
    async fn storage_layout_rejects_existing_foreign_tracking_without_binding() {
        let directory = tempfile::tempdir().unwrap();
        let manager = test_manager().await;
        manager
            .begin_request_with_agent(
                RequestIdentity {
                    namespace: "runtime",
                    thread_id: "thread",
                    request_id: "request",
                    trace_id: "trace",
                    snapshot_fingerprint: "snapshot",
                },
                "request",
                "default-agent",
                "run",
            )
            .await
            .unwrap();
        let foreign = serde_json::to_string(&GraphGc::Tracking {
            store_id: "other-graph".to_string(),
        })
        .unwrap();
        sqlx::query("UPDATE runtime_requests SET graph_gc = ? WHERE request_id = 'request'")
            .bind(foreign)
            .execute(&manager.pool)
            .await
            .unwrap();
        assert!(
            manager
                .bind_storage_layout("this-graph", directory.path())
                .await
                .is_err()
        );
        let (exists,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'runtime_storage_layout'")
            .fetch_one(&manager.pool).await.unwrap();
        assert_eq!(
            exists, 0,
            "failed layout binding must roll back its schema change"
        );
        manager.close().await;
    }
    #[tokio::test]
    async fn conditional_session_projection_preserves_new_messages_and_metadata() {
        let manager = test_manager().await;
        manager.ensure_session("context", "Context").await.unwrap();
        let original = [sample_message("original request")];
        manager.save_messages("context", &original).await.unwrap();
        let snapshot = manager.get("context").await.unwrap().unwrap();
        let appended = [
            sample_message("original request"),
            sample_message("new request"),
        ];
        manager.save_messages("context", &appended).await.unwrap();
        sqlx::query("UPDATE sessions SET updated_at = ? WHERE id = 'context'")
            .bind(&snapshot.updated_at)
            .execute(&manager.pool)
            .await
            .unwrap();
        assert!(
            !manager
                .save_messages_if_unchanged(&snapshot, &snapshot.messages)
                .await
                .unwrap()
        );
        assert!(
            !manager
                .save_messages_if_unchanged(&snapshot, &[])
                .await
                .unwrap()
        );
        assert_eq!(
            manager.get("context").await.unwrap().unwrap().messages,
            appended
        );

        let snapshot = manager.get("context").await.unwrap().unwrap();
        sqlx::query("UPDATE sessions SET name = ?, updated_at = ? WHERE id = ?")
            .bind("Renamed by another writer")
            .bind("2026-11-25T00:00:00Z")
            .bind("context")
            .execute(&manager.pool)
            .await
            .unwrap();
        assert!(
            !manager
                .save_messages_if_unchanged(&snapshot, &snapshot.messages)
                .await
                .unwrap()
        );
        assert!(
            !manager
                .save_messages_if_unchanged(&snapshot, &[])
                .await
                .unwrap()
        );
        let saved = manager.get("context").await.unwrap().unwrap();
        assert_eq!(saved.name, "Renamed by another writer");
        assert_eq!(saved.messages, appended);
        sqlx::query("UPDATE sessions SET agent_id = 'different-agent' WHERE id = 'context'")
            .execute(&manager.pool)
            .await
            .unwrap();
        assert!(
            !manager
                .save_messages_if_unchanged(&saved, &saved.messages)
                .await
                .unwrap()
        );
        manager.close().await;
    }

    #[tokio::test]
    async fn independent_session_writers_cannot_both_replace_the_same_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("context.sqlite3");
        let first = SessionManager::open(&database).await.unwrap();
        first.ensure_session("context", "Context").await.unwrap();
        first
            .save_messages("context", &[sample_message("original")])
            .await
            .unwrap();
        let second = SessionManager::open(&database).await.unwrap();
        let snapshot = first.get("context").await.unwrap().unwrap();
        let left = [sample_message("first projection")];
        let right = [sample_message("second projection")];
        let (left_result, right_result) = tokio::join!(
            first.save_messages_if_unchanged(&snapshot, &left),
            second.save_messages_if_unchanged(&snapshot, &right),
        );
        let (left_won, right_won) = (left_result.unwrap(), right_result.unwrap());
        assert_ne!(left_won, right_won);
        let saved = first.get("context").await.unwrap().unwrap();
        assert_eq!(
            saved.messages,
            if left_won {
                left.to_vec()
            } else {
                right.to_vec()
            }
        );
        first.close().await;
        second.close().await;
    }

    #[tokio::test]
    async fn conditional_session_projection_protects_pending_requests_and_ack() {
        let manager = test_manager().await;
        for (state, ack, recovery, allowed) in [
            (RunLifecycleState::Accepted, false, None, false),
            (RunLifecycleState::Running, false, None, false),
            (RunLifecycleState::WaitingConfirmation, false, None, false),
            (RunLifecycleState::Cancelling, false, None, false),
            (
                RunLifecycleState::RecoveryRequired,
                false,
                Some("query"),
                false,
            ),
            (RunLifecycleState::CompletedPendingAck, true, None, false),
            (RunLifecycleState::Failed, false, Some("reconcile"), false),
            (RunLifecycleState::Completed, false, None, true),
            (RunLifecycleState::Cancelled, false, None, true),
            (RunLifecycleState::Failed, false, None, true),
        ] {
            let thread = format!("context-{state:?}-{ack}-{allowed}");
            manager.ensure_session(&thread, "Context").await.unwrap();
            manager
                .begin_request_with_agent(
                    RequestIdentity {
                        namespace: "runtime",
                        thread_id: &thread,
                        request_id: "request",
                        trace_id: &thread,
                        snapshot_fingerprint: "context-snapshot",
                    },
                    "original request",
                    "default-agent",
                    &format!("run-{thread}"),
                )
                .await
                .unwrap();
            let original = [sample_message("original request")];
            manager.save_messages(&thread, &original).await.unwrap();
            let recovery_summary = recovery.map(|reason| claw_api::ActionSummary {
                run_id: format!("run-{thread}:tool:action"),
                action_id: "action".into(),
                tool_name: "microduck_motion".into(),
                reason: reason.into(),
            });
            manager
                .update_request_lifecycle(RequestLifecycleUpdate {
                    namespace: "runtime",
                    thread_id: &thread,
                    request_id: "request",
                    lifecycle_state: state,
                    sequence: 1,
                    messages: &original,
                    ack_required: ack,
                    recovery_action: recovery_summary.as_ref(),
                })
                .await
                .unwrap();
            let snapshot = manager.get(&thread).await.unwrap().unwrap();
            assert_eq!(
                manager
                    .save_messages_if_unchanged(&snapshot, &snapshot.messages)
                    .await
                    .unwrap(),
                allowed,
                "no-op state={state:?}, ack={ack}, recovery={recovery:?}"
            );
            let replacement = [sample_message("compressed history")];
            let applied = manager
                .save_messages_if_unchanged(&snapshot, &replacement)
                .await
                .unwrap();
            assert_eq!(
                applied, allowed,
                "state={state:?}, ack={ack}, recovery={recovery:?}"
            );
            assert_eq!(
                manager.get(&thread).await.unwrap().unwrap().messages,
                if allowed {
                    replacement.to_vec()
                } else {
                    original.to_vec()
                }
            );
        }
        manager.close().await;
    }

    #[tokio::test]
    async fn conditional_session_projection_retains_unfinished_dependency_evidence() {
        let manager = test_manager().await;
        manager.ensure_session("context", "Context").await.unwrap();
        let original = [sample_message("original request")];
        manager.save_messages("context", &original).await.unwrap();
        let snapshot = manager.get("context").await.unwrap().unwrap();
        for state in ["prepared", "uncertain", "completed"] {
            sqlx::query("INSERT OR REPLACE INTO runtime_dependency_work (namespace, thread_id, request_id, trace_id, call_id, resource, deadline_utc, status, updated_at) VALUES ('runtime', 'context', 'request', 'trace', 'call', 'provider', '2026-11-25T00:00:00Z', ?, '2026-11-25T00:00:00Z')")
                .bind(state).execute(&manager.pool).await.unwrap();
            assert_eq!(
                manager
                    .save_messages_if_unchanged(&snapshot, &snapshot.messages)
                    .await
                    .unwrap(),
                state == "completed",
                "no-op dependency state={state}"
            );
            assert_eq!(
                manager
                    .save_messages_if_unchanged(&snapshot, &[])
                    .await
                    .unwrap(),
                state == "completed"
            );
        }
        assert!(
            manager
                .get("context")
                .await
                .unwrap()
                .unwrap()
                .messages
                .is_empty()
        );
        manager.close().await;
    }

    #[tokio::test]
    async fn conditional_session_projection_uses_managed_wal_and_reports_receipt_failure() {
        let (_directory, manager, limiter, _vfs, _database) =
            managed_claim_fixture(claw_api::budget::StorageLimits::default()).await;
        manager.ensure_session("context", "Context").await.unwrap();
        manager
            .save_messages("context", &[sample_message("original")])
            .await
            .unwrap();
        let snapshot = manager.get("context").await.unwrap().unwrap();
        let replacement = [sample_message("compressed history")];
        assert!(
            manager
                .save_messages_if_unchanged(&snapshot, &replacement)
                .await
                .unwrap()
        );
        assert!(
            !manager
                .save_messages_if_unchanged(&snapshot, &[])
                .await
                .unwrap()
        );
        let saved = manager.get("context").await.unwrap().unwrap();
        let before = limiter.inner.status().await.unwrap();
        limiter.fail_receipt.store(true, Ordering::Release);
        let attempts = limiter.settlement_attempts.load(Ordering::Acquire);
        assert!(
            manager
                .save_messages_if_unchanged(&saved, &saved.messages)
                .await
                .unwrap()
        );
        assert!(limiter.fail_receipt.load(Ordering::Acquire));
        assert_eq!(
            limiter.settlement_attempts.load(Ordering::Acquire),
            attempts
        );
        let no_op = limiter.inner.status().await.unwrap();
        assert_eq!(no_op.reservations, before.reservations);
        assert_eq!(no_op.reserved_bytes, before.reserved_bytes);
        assert_eq!(
            manager.get("context").await.unwrap().unwrap().updated_at,
            saved.updated_at
        );
        limiter.settlement_release.notify_one();
        assert!(
            manager
                .save_messages_if_unchanged(&saved, &[])
                .await
                .is_err()
        );
        assert!(!limiter.fail_receipt.load(Ordering::Acquire));
        assert!(limiter.settlement_attempts.load(Ordering::Acquire) > 0);
        assert!(
            manager
                .get("context")
                .await
                .unwrap()
                .unwrap()
                .messages
                .is_empty()
        );
        let after = limiter.inner.status().await.unwrap();
        assert_eq!(after.reservations, before.reservations + 1);
        assert!(after.reserved_bytes > before.reserved_bytes);
        assert_eq!(after.reservation_records.unwrap().ordinary_wal_writes, 1);
        manager.close().await;
    }

    #[tokio::test]
    async fn conditional_session_projection_accepts_legacy_json_without_optional_fields() {
        let manager = test_manager().await;
        manager.ensure_session("context", "Context").await.unwrap();
        sqlx::query("UPDATE sessions SET messages = ? WHERE id = ?")
            .bind(r#"[ { "role": "User", "content": "original request" } ]"#)
            .bind("context")
            .execute(&manager.pool)
            .await
            .unwrap();
        let snapshot = manager.get("context").await.unwrap().unwrap();
        let (before_json,): (String,) =
            sqlx::query_as("SELECT messages FROM sessions WHERE id = 'context'")
                .fetch_one(&manager.pool)
                .await
                .unwrap();
        assert!(
            manager
                .save_messages_if_unchanged(&snapshot, &snapshot.messages)
                .await
                .unwrap()
        );
        let (after_json,): (String,) =
            sqlx::query_as("SELECT messages FROM sessions WHERE id = 'context'")
                .fetch_one(&manager.pool)
                .await
                .unwrap();
        assert_eq!(
            before_json, after_json,
            "a no-op must preserve legacy encoding"
        );
        let replacement = [sample_message("replacement")];
        assert!(
            manager
                .save_messages_if_unchanged(&snapshot, &replacement)
                .await
                .unwrap()
        );
        assert_eq!(
            manager.get("context").await.unwrap().unwrap().messages,
            replacement
        );
        manager.close().await;
    }
}
