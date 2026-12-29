//! Shared request budgets and storage limit data.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use futures::future::{FutureExt, Shared};
use futures::task::AtomicWaker;
use serde::{Deserialize, Serialize};

use crate::{RunBudget, RunBudgetDimension, RunBudgetExceeded, RunBudgetUsage};

/// Measure the actual JSON payload without allocating an encoded copy beyond its limit.
pub fn serialized_json_size<T: Serialize + ?Sized>(
    value: &T,
    limit: usize,
) -> crate::Result<usize> {
    struct Counter {
        bytes: usize,
        limit: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let total = self
                .bytes
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("serialized item exceeds byte limit"))?;
            if total > self.limit {
                return Err(std::io::Error::other("serialized item exceeds byte limit"));
            }
            self.bytes = total;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter { bytes: 0, limit };
    serde_json::to_writer(&mut counter, value)
        .map_err(|error| crate::ClawError::ResourceLimit(error.to_string()))?;
    Ok(counter.bytes)
}

/// Storage categories within the configured data volume.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct StorageLimits {
    pub volume_bytes: u64,
    pub memory_db_bytes: u64,
    pub graph_db_bytes: u64,
    /// Normal writes stop when the combined WAL size reaches this limit.
    pub wal_soft_bytes: u64,
    /// Extra combined WAL space reserved for cleanup and recovery.
    pub wal_reserve_bytes: u64,
    /// Maximum ordinary WAL use for either database.
    pub wal_per_database_soft_bytes: u64,
    /// Maximum WAL use, including recovery reservations, for either database.
    pub wal_per_database_hard_bytes: u64,
    /// Maximum cumulative positive WAL file growth in one SQLite transaction.
    pub wal_transaction_growth_bytes: u64,
    pub backup_temp_bytes: u64,
    /// Maximum backup read requests issued per second.
    pub backup_read_bytes_per_second: u64,
    /// Maximum backup write requests issued per second.
    pub backup_write_bytes_per_second: u64,
    /// Complete online backup deadline, including verification and publication.
    pub backup_deadline_ms: u64,
    /// Maximum backup IO burst.
    pub backup_burst_bytes: u64,
    pub logs_bytes: u64,
    pub reserve_bytes: u64,
    pub max_dedup_entries: usize,
}

impl Default for StorageLimits {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        Self {
            volume_bytes: 1024 * MIB,
            memory_db_bytes: 128 * MIB,
            graph_db_bytes: 128 * MIB,
            wal_soft_bytes: 32 * MIB,
            wal_reserve_bytes: 32 * MIB,
            wal_per_database_soft_bytes: 24 * MIB,
            wal_per_database_hard_bytes: 32 * MIB,
            wal_transaction_growth_bytes: 2 * MIB,
            backup_temp_bytes: 512 * MIB,
            backup_read_bytes_per_second: 4 * MIB,
            backup_write_bytes_per_second: 4 * MIB,
            backup_deadline_ms: 60_000,
            backup_burst_bytes: 256 * 1024,
            logs_bytes: 64 * MIB,
            reserve_bytes: 128 * MIB,
            max_dedup_entries: 65_536,
        }
    }
}

impl StorageLimits {
    /// Reject zero, overflowing or overcommitted storage limits.
    pub fn validate(&self) -> Result<(), String> {
        let ceiling = Self::default();
        let values = [
            self.memory_db_bytes,
            self.graph_db_bytes,
            self.wal_soft_bytes,
            self.wal_reserve_bytes,
            self.backup_temp_bytes,
            self.logs_bytes,
            self.reserve_bytes,
        ];
        let sum = values.into_iter().try_fold(0_u64, u64::checked_add);
        if self.volume_bytes == 0
            || self.volume_bytes > ceiling.volume_bytes
            || self.memory_db_bytes > ceiling.memory_db_bytes
            || self.graph_db_bytes > ceiling.graph_db_bytes
            || self.wal_soft_bytes > ceiling.wal_soft_bytes
            || self.wal_reserve_bytes > ceiling.wal_reserve_bytes
            || self.wal_per_database_soft_bytes == 0
            || self.wal_per_database_soft_bytes > ceiling.wal_per_database_soft_bytes
            || self.wal_per_database_hard_bytes <= self.wal_per_database_soft_bytes
            || self.wal_per_database_hard_bytes > ceiling.wal_per_database_hard_bytes
            || self.wal_transaction_growth_bytes == 0
            || self.wal_transaction_growth_bytes > ceiling.wal_transaction_growth_bytes
            || self.backup_temp_bytes > ceiling.backup_temp_bytes
            || self.backup_read_bytes_per_second == 0
            || self.backup_read_bytes_per_second > ceiling.backup_read_bytes_per_second
            || self.backup_write_bytes_per_second == 0
            || self.backup_write_bytes_per_second > ceiling.backup_write_bytes_per_second
            || self.backup_deadline_ms == 0
            || self.backup_deadline_ms > ceiling.backup_deadline_ms
            || self.backup_burst_bytes == 0
            || self.backup_burst_bytes > ceiling.backup_burst_bytes
            || self.logs_bytes > ceiling.logs_bytes
            || self.reserve_bytes > ceiling.reserve_bytes
            || self.max_dedup_entries > ceiling.max_dedup_entries
            || self.max_dedup_entries == 0
            || values.contains(&0)
            || sum.is_none_or(|sum| sum > self.volume_bytes)
        {
            return Err("storage limits must be positive and fit within the volume".to_string());
        }
        Ok(())
    }
}

/// Deployment inputs for an OS-enforced service group and system reserve.
/// These values describe limits; they do not install platform controls.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct OsMemoryLimits {
    pub full_group_bytes: u64,
    pub limited_group_bytes: u64,
    pub system_reserve_bytes: u64,
}

impl Default for OsMemoryLimits {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        Self {
            full_group_bytes: 256 * MIB,
            limited_group_bytes: 128 * MIB,
            system_reserve_bytes: 128 * MIB,
        }
    }
}

impl OsMemoryLimits {
    /// Validate the relationship between deployment profiles.
    pub fn validate(&self) -> Result<(), String> {
        if self.limited_group_bytes == 0
            || self.system_reserve_bytes == 0
            || self.limited_group_bytes > self.full_group_bytes
            || self
                .full_group_bytes
                .checked_add(self.system_reserve_bytes)
                .is_none()
        {
            return Err("invalid OS memory limits".to_string());
        }
        Ok(())
    }
}

/// Limits frozen at request admission.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceLimits {
    pub active_tasks: usize,
    pub waiting_tasks: usize,
    pub run: RunBudget,
    pub recovery_reserved_ms: u64,
    pub recovery_reserved_tools: usize,
    pub max_item_bytes: usize,
    pub max_retained_bytes: usize,
    pub event_page_rows: usize,
    pub event_page_bytes: usize,
    pub storage: StorageLimits,
    pub os_memory: OsMemoryLimits,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            active_tasks: 8,
            waiting_tasks: 16,
            run: RunBudget {
                max_provider_calls: 2,
                max_tool_calls: 12,
                max_tool_output_bytes: 256 * 1024,
                max_duration_ms: 35_000,
                ..RunBudget::default()
            },
            recovery_reserved_ms: 5_000,
            recovery_reserved_tools: 2,
            max_item_bytes: 256 * 1024,
            max_retained_bytes: 2 * 1024 * 1024,
            event_page_rows: 64,
            event_page_bytes: 512 * 1024,
            storage: StorageLimits::default(),
            os_memory: OsMemoryLimits::default(),
        }
    }
}

impl ResourceLimits {
    /// Validate the complete set before accepting work.
    pub fn validate(&self) -> Result<(), String> {
        self.run.validate()?;
        self.storage.validate()?;
        self.os_memory.validate()?;
        if self.active_tasks == 0
            || self.active_tasks > 8
            || self.waiting_tasks > 16
            || self.active_tasks.checked_add(self.waiting_tasks).is_none()
            || self.run.max_duration_ms > 35_000
            || self.run.max_provider_calls > 2
            || self.run.max_tool_calls > 12
            || self.run.max_tool_output_bytes > 256 * 1024
            || self
                .run
                .max_duration_ms
                .saturating_sub(self.recovery_reserved_ms)
                > 30_000
            || self
                .run
                .max_tool_calls
                .saturating_sub(self.recovery_reserved_tools)
                > 10
            || i64::try_from(self.run.max_duration_ms)
                .ok()
                .and_then(chrono::Duration::try_milliseconds)
                .is_none()
            || Instant::now()
                .checked_add(Duration::from_millis(self.run.max_duration_ms))
                .is_none()
            || self.recovery_reserved_ms == 0
            || self.recovery_reserved_ms >= self.run.max_duration_ms
            || self.recovery_reserved_tools == 0
            || self.recovery_reserved_tools >= self.run.max_tool_calls
            || self.max_item_bytes == 0
            || self.max_item_bytes > 256 * 1024
            || self.max_retained_bytes > 2 * 1024 * 1024
            || self.max_retained_bytes < self.max_item_bytes
            || self.max_retained_bytes < self.run.max_tool_output_bytes
            || self.event_page_rows == 0
            || self.event_page_rows > 64
            || self.event_page_bytes == 0
            || self.event_page_bytes > 512 * 1024
            || self.max_retained_bytes < self.event_page_bytes
        {
            return Err("invalid task resource limits".to_string());
        }
        Ok(())
    }
}

/// Whether work may use the recovery reservation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BudgetPhase {
    Ordinary,
    Recovery,
}

/// A durable view of the original deadline and consumed resources.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetCheckpoint {
    pub received_at_utc: DateTime<Utc>,
    pub deadline_utc: DateTime<Utc>,
    pub checkpointed_at_utc: DateTime<Utc>,
    pub limits: ResourceLimits,
    pub usage: RunBudgetUsage,
    pub retained_bytes: usize,
    /// Cancellation is durable and cannot be undone by restoring a checkpoint.
    #[serde(default)]
    pub cancelled: bool,
    /// A diagnostic request cannot gain permission to produce side effects.
    #[serde(default)]
    pub read_only: bool,
    /// Last primary Agent request estimate; absent in legacy or model-free runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_context_budget: Option<ContextBudgetSnapshot>,
}

/// Outcome of estimating one primary Agent request, before provider I/O.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContextBudgetOutcome {
    Fits,
    FixedInputExceedsWindow,
    ProtectedContextExceedsWindow,
    RequestExceedsWindow,
}

/// Bounded numeric accounting from the original Agent's context estimator.
/// This contains no prompt, payload or permission and does not renew the budget.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextBudgetSnapshot {
    pub context_window: usize,
    pub output_reserve: usize,
    pub headroom: usize,
    pub system_tokens: usize,
    pub tool_schema_tokens: usize,
    pub input_parts_tokens: usize,
    /// All original conversation messages, before request selection.
    pub conversation_tokens: usize,
    pub conversation_messages: usize,
    /// Pinned messages, latest User request and trailing atomic tool group.
    pub protected_tokens: usize,
    pub protected_messages: usize,
    /// Selected conversation messages, excluding the generated system prompt.
    pub selected_tokens: usize,
    pub selected_messages: usize,
    /// Fixed costs plus selected input, or the input that caused refusal.
    pub request_upper_bound: usize,
    pub outcome: ContextBudgetOutcome,
}

impl ContextBudgetSnapshot {
    /// Reject inconsistent or overflowing checkpoint metadata.
    pub fn validate(&self) -> Result<(), BudgetError> {
        let invalid = || BudgetError::Invalid("inconsistent Agent context budget".into());
        let fixed = [
            self.output_reserve,
            self.headroom,
            self.system_tokens,
            self.tool_schema_tokens,
            self.input_parts_tokens,
        ]
        .into_iter()
        .try_fold(0usize, usize::checked_add)
        .ok_or_else(invalid)?;
        if self.context_window == 0
            || self.protected_messages > self.conversation_messages
            || self.selected_messages > self.conversation_messages
            || self.protected_tokens > self.conversation_tokens
            || self.selected_tokens > self.conversation_tokens
            || (self.conversation_messages == 0) != (self.conversation_tokens == 0)
            || (self.protected_messages == 0) != (self.protected_tokens == 0)
            || (self.selected_messages == 0) != (self.selected_tokens == 0)
        {
            return Err(invalid());
        }
        let required = fixed
            .checked_add(self.protected_tokens)
            .ok_or_else(invalid)?;
        let selected = fixed
            .checked_add(self.selected_tokens)
            .ok_or_else(invalid)?;
        let (expected, valid) = match self.outcome {
            ContextBudgetOutcome::FixedInputExceedsWindow => (
                fixed,
                fixed > self.context_window && self.selected_messages == 0,
            ),
            ContextBudgetOutcome::ProtectedContextExceedsWindow => (
                required,
                fixed <= self.context_window
                    && required > self.context_window
                    && self.selected_messages == 0,
            ),
            ContextBudgetOutcome::Fits | ContextBudgetOutcome::RequestExceedsWindow => (
                selected,
                self.selected_tokens >= self.protected_tokens
                    && self.selected_messages >= self.protected_messages
                    && required <= self.context_window
                    && (selected <= self.context_window)
                        == (self.outcome == ContextBudgetOutcome::Fits),
            ),
        };
        if valid && expected == self.request_upper_bound {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}

/// Current consumption and outstanding retained bytes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetSnapshot {
    pub usage: RunBudgetUsage,
    pub available_provider_calls: u32,
    pub reserved_tools: usize,
    pub available_ordinary_tools: usize,
    pub available_recovery_tools: usize,
    pub reserved_recovery_ms: u64,
    pub ordinary_remaining_ms: u64,
    pub total_remaining_ms: u64,
    pub retained_bytes: usize,
    pub available_bytes: usize,
    pub available_output_bytes: usize,
    pub active_work: usize,
    pub retained_work: usize,
}

/// A malformed budget or an exhausted dimension.
#[derive(Debug, thiserror::Error)]
pub enum BudgetError {
    #[error("invalid budget: {0}")]
    Invalid(String),
    #[error("wall clock moved backwards since the budget checkpoint")]
    ClockRollback,
    #[error("task was cancelled")]
    Cancelled,
    #[error("diagnostic task permits only read-only tools")]
    ReadOnly,
    #[error("item exceeds byte limit: requested {requested}, limit {limit}")]
    ItemBytes { requested: usize, limit: usize },
    #[error("retained bytes exceed limit: requested {requested}, limit {limit}")]
    RetainedBytes { requested: usize, limit: usize },
    #[error(transparent)]
    Exceeded(#[from] RunBudgetExceeded),
}

#[derive(Debug)]
struct BudgetState {
    limits: ResourceLimits,
    received_at: Instant,
    received_at_utc: DateTime<Utc>,
    deadline_utc: DateTime<Utc>,
    last_checkpoint_us: AtomicI64,
    provider_calls: AtomicUsize,
    tool_calls: AtomicUsize,
    output_bytes: AtomicUsize,
    reflection_rounds: AtomicUsize,
    compactions: AtomicUsize,
    retained_bytes: AtomicUsize,
    #[cfg(test)] // 仅 adopt_retained_bytes（测试专用）读取；生产构造仍校验 retained 上限
    unclaimed_retained_bytes: AtomicUsize,
    active_work: AtomicUsize,
    retained_work: AtomicUsize,
    work_settled: AtomicWaker,
    work_owners: Mutex<WorkOwners>,
    agent_context_budget: Mutex<Option<ContextBudgetSnapshot>>,
}

type CancellationSignal = (oneshot::Sender<()>, Shared<oneshot::Receiver<()>>);

#[derive(Debug, Default)]
struct WorkOwners {
    lifetime: Option<Weak<dyn Send + Sync>>,
    work: Vec<Weak<WorkState>>,
    settlement: Option<Shared<WorkSettlement>>,
    cancellation: Option<CancellationSignal>,
}

#[derive(Debug)]
struct WorkSettlement {
    budget: Weak<BudgetState>,
}

impl std::future::Future for WorkSettlement {
    type Output = ();

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let Some(budget) = self.budget.upgrade() else {
            return std::task::Poll::Ready(());
        };
        budget.work_settled.register(context.waker());
        if budget.active_work.load(Ordering::Acquire) & WORK_COUNT_MASK == 0 {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    }
}

// The high bit and the work count share one atomic so cancellation and work
// admission have an unambiguous order, even when they happen concurrently.
const CANCELLED_BIT: usize = 1usize << (usize::BITS - 1);
const READ_ONLY_BIT: usize = CANCELLED_BIT >> 1;
const WORK_COUNT_MASK: usize = READ_ONLY_BIT - 1;

/// All clones refer to the same counters and monotonic deadline.
#[derive(Debug, Clone)]
pub struct TaskBudget {
    state: Arc<BudgetState>,
}

impl TaskBudget {
    /// Create a budget using the trusted reception instant.
    pub fn new(limits: ResourceLimits, received_at: Instant) -> Result<Self, BudgetError> {
        let utc_now = Utc::now();
        let now = Instant::now();
        let elapsed = now.checked_duration_since(received_at).ok_or_else(|| {
            BudgetError::Invalid("reception instant is in the future".to_string())
        })?;
        let elapsed = chrono::Duration::from_std(elapsed)
            .map_err(|_| BudgetError::Invalid("reception time is out of range".to_string()))?;
        let received_at_utc = utc_now
            .checked_sub_signed(elapsed)
            .ok_or_else(|| BudgetError::Invalid("reception time is out of range".to_string()))?;
        Self::build(
            limits,
            received_at,
            received_at_utc,
            utc_now,
            RunBudgetUsage::default(),
            0,
        )
    }

    fn build(
        limits: ResourceLimits,
        received_at: Instant,
        received_at_utc: DateTime<Utc>,
        now_utc: DateTime<Utc>,
        usage: RunBudgetUsage,
        retained: usize,
    ) -> Result<Self, BudgetError> {
        limits.validate().map_err(BudgetError::Invalid)?;
        let millis = i64::try_from(limits.run.max_duration_ms)
            .map_err(|_| BudgetError::Invalid("duration is out of range".to_string()))?;
        let duration = chrono::Duration::try_milliseconds(millis)
            .ok_or_else(|| BudgetError::Invalid("duration is out of range".to_string()))?;
        let deadline_utc = received_at_utc
            .checked_add_signed(duration)
            .ok_or_else(|| BudgetError::Invalid("deadline is out of range".to_string()))?;
        if received_at
            .checked_add(Duration::from_millis(limits.run.max_duration_ms))
            .is_none()
            || usage.provider_calls > limits.run.max_provider_calls
            || usage.tool_calls > limits.run.max_tool_calls
            || usage.tool_output_bytes > limits.run.max_tool_output_bytes
            || usage.reflection_rounds > limits.run.max_reflection_rounds
            || usage.compactions > limits.run.max_compactions
            || retained > limits.max_retained_bytes
        {
            return Err(BudgetError::Invalid(
                "checkpoint usage exceeds its limits".to_string(),
            ));
        }
        Ok(Self {
            state: Arc::new(BudgetState {
                limits,
                received_at,
                received_at_utc,
                deadline_utc,
                last_checkpoint_us: AtomicI64::new(now_utc.timestamp_micros()),
                provider_calls: AtomicUsize::new(usage.provider_calls as usize),
                tool_calls: AtomicUsize::new(usage.tool_calls),
                output_bytes: AtomicUsize::new(usage.tool_output_bytes),
                reflection_rounds: AtomicUsize::new(usage.reflection_rounds as usize),
                compactions: AtomicUsize::new(usage.compactions as usize),
                retained_bytes: AtomicUsize::new(retained),
                #[cfg(test)]
                unclaimed_retained_bytes: AtomicUsize::new(retained),
                active_work: AtomicUsize::new(0),
                retained_work: AtomicUsize::new(0),
                work_settled: AtomicWaker::new(),
                work_owners: Mutex::new(WorkOwners::default()),
                agent_context_budget: Mutex::new(None),
            }),
        })
    }

    /// Restore consumed counters without extending the original deadline.
    ///
    /// A live process must retain the original shared value; restoring from a
    /// checkpoint requires the previous process to have exited and any external
    /// work to remain isolated until its ownership has been reconciled.
    pub fn from_checkpoint(
        checkpoint: BudgetCheckpoint,
        now: Instant,
        now_utc: DateTime<Utc>,
    ) -> Result<Self, BudgetError> {
        if now_utc < checkpoint.checkpointed_at_utc
            || checkpoint.checkpointed_at_utc < checkpoint.received_at_utc
        {
            return Err(BudgetError::ClockRollback);
        }
        checkpoint.limits.validate().map_err(BudgetError::Invalid)?;
        let elapsed_wall = now_utc
            .signed_duration_since(checkpoint.received_at_utc)
            .to_std()
            .map_err(|_| BudgetError::ClockRollback)?;
        let elapsed = elapsed_wall.max(Duration::from_millis(checkpoint.usage.elapsed_ms));
        let elapsed = elapsed.min(Duration::from_millis(checkpoint.limits.run.max_duration_ms));
        let received_at = now
            .checked_sub(elapsed)
            .ok_or_else(|| BudgetError::Invalid("monotonic time is out of range".to_string()))?;
        let budget = Self::build(
            checkpoint.limits,
            received_at,
            checkpoint.received_at_utc,
            now_utc,
            checkpoint.usage,
            checkpoint.retained_bytes,
        )?;
        if budget.state.deadline_utc != checkpoint.deadline_utc {
            return Err(BudgetError::Invalid(
                "checkpoint deadline does not match its limits".to_string(),
            ));
        }
        if checkpoint.cancelled {
            budget.cancel();
        }
        if checkpoint.read_only {
            budget.restrict_to_read_only();
        }
        if let Some(context) = checkpoint.agent_context_budget {
            budget.record_agent_context_budget(context)?;
        }
        Ok(budget)
    }

    /// Snapshot the original deadline and current counters for durable storage.
    pub fn checkpoint(&self) -> Result<BudgetCheckpoint, BudgetError> {
        let agent_context_budget = self.agent_context_budget()?;
        let (now_instant, now) = loop {
            let previous = self.state.last_checkpoint_us.load(Ordering::Acquire);
            let now_instant = Instant::now();
            let now = Utc::now();
            let micros = now.timestamp_micros();
            if micros < previous {
                return Err(BudgetError::ClockRollback);
            }
            if self
                .state
                .last_checkpoint_us
                .compare_exchange_weak(previous, micros, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break (now_instant, now);
            }
        };
        let elapsed = duration_ms(now_instant.saturating_duration_since(self.state.received_at));
        let wall_elapsed = now
            .signed_duration_since(self.state.received_at_utc)
            .num_milliseconds();
        if wall_elapsed < 0 || u64::try_from(wall_elapsed).unwrap_or(0).saturating_add(1) < elapsed
        {
            return Err(BudgetError::ClockRollback);
        }
        let mut snapshot = self.snapshot();
        snapshot.usage.elapsed_ms = elapsed;
        Ok(BudgetCheckpoint {
            received_at_utc: self.state.received_at_utc,
            deadline_utc: self.state.deadline_utc,
            checkpointed_at_utc: now,
            limits: self.state.limits.clone(),
            usage: snapshot.usage,
            retained_bytes: snapshot.retained_bytes,
            cancelled: self.is_cancelled(),
            read_only: self.is_read_only(),
            agent_context_budget,
        })
    }

    /// Record the latest primary request without consuming resources or extending time.
    pub fn record_agent_context_budget(
        &self,
        snapshot: ContextBudgetSnapshot,
    ) -> Result<(), BudgetError> {
        snapshot.validate()?;
        *self
            .state
            .agent_context_budget
            .lock()
            .map_err(|_| BudgetError::Invalid("Agent context budget lock is poisoned".into()))? =
            Some(snapshot);
        Ok(())
    }

    /// Read existing accounting without rebuilding a request or checkpointing clocks.
    pub fn agent_context_budget(&self) -> Result<Option<ContextBudgetSnapshot>, BudgetError> {
        self.state
            .agent_context_budget
            .lock()
            .map(|snapshot| *snapshot)
            .map_err(|_| BudgetError::Invalid("Agent context budget lock is poisoned".into()))
    }

    /// Remaining time in the selected phase; zero means no new work may start.
    #[must_use]
    pub fn remaining(&self, phase: BudgetPhase) -> Duration {
        self.remaining_at(phase, Instant::now())
    }

    fn remaining_at(&self, phase: BudgetPhase, now: Instant) -> Duration {
        if phase == BudgetPhase::Ordinary && self.is_cancelled() {
            return Duration::ZERO;
        }
        let limit = match phase {
            BudgetPhase::Ordinary => {
                self.state.limits.run.max_duration_ms - self.state.limits.recovery_reserved_ms
            }
            BudgetPhase::Recovery => self.state.limits.run.max_duration_ms,
        };
        Duration::from_millis(limit)
            .saturating_sub(now.saturating_duration_since(self.state.received_at))
    }

    fn ensure_time(&self, phase: BudgetPhase) -> Result<(), BudgetError> {
        if self.remaining(phase).is_zero() {
            return Err(RunBudgetExceeded {
                dimension: RunBudgetDimension::Duration,
                limit: match phase {
                    BudgetPhase::Ordinary => {
                        self.state.limits.run.max_duration_ms
                            - self.state.limits.recovery_reserved_ms
                    }
                    BudgetPhase::Recovery => self.state.limits.run.max_duration_ms,
                },
                used: elapsed_ms(self.state.received_at),
            }
            .into());
        }
        Ok(())
    }

    /// Charge one provider attempt against the shared ordinary budget.
    pub fn charge_provider(&self) -> Result<(), BudgetError> {
        self.ensure_time(BudgetPhase::Ordinary)?;
        charge(
            &self.state.provider_calls,
            1,
            self.state.limits.run.max_provider_calls as usize,
            RunBudgetDimension::ProviderCalls,
        )
    }

    /// Charge one tool attempt, reserving the configured tail for recovery.
    pub fn charge_tool(&self, phase: BudgetPhase) -> Result<(), BudgetError> {
        self.ensure_time(phase)?;
        let limit = match phase {
            BudgetPhase::Ordinary => {
                self.state.limits.run.max_tool_calls - self.state.limits.recovery_reserved_tools
            }
            BudgetPhase::Recovery => self.state.limits.run.max_tool_calls,
        };
        charge(
            &self.state.tool_calls,
            1,
            limit,
            RunBudgetDimension::ToolCalls,
        )
    }

    /// Charge cumulative tool output bytes.
    pub fn charge_output(&self, bytes: usize) -> Result<(), BudgetError> {
        charge(
            &self.state.output_bytes,
            bytes,
            self.state.limits.run.max_tool_output_bytes,
            RunBudgetDimension::ToolOutputBytes,
        )
    }

    /// Charge a reflection round without resetting child budgets.
    pub fn charge_reflection(&self) -> Result<(), BudgetError> {
        self.ensure_time(BudgetPhase::Ordinary)?;
        charge(
            &self.state.reflection_rounds,
            1,
            self.state.limits.run.max_reflection_rounds as usize,
            RunBudgetDimension::ReflectionRounds,
        )
    }

    /// Charge a context compaction against the parent budget.
    pub fn charge_compaction(&self) -> Result<(), BudgetError> {
        self.ensure_time(BudgetPhase::Ordinary)?;
        charge(
            &self.state.compactions,
            1,
            self.state.limits.run.max_compactions as usize,
            RunBudgetDimension::Compactions,
        )
    }

    /// Check the independent limit for one network or tool item.
    pub fn check_item_bytes(&self, bytes: usize) -> Result<(), BudgetError> {
        if bytes > self.state.limits.max_item_bytes {
            return Err(BudgetError::ItemBytes {
                requested: bytes,
                limit: self.state.limits.max_item_bytes,
            });
        }
        Ok(())
    }

    /// Hold shared parent capacity until the real owner drops the guard.
    pub fn reserve_bytes(&self, bytes: usize) -> Result<ByteReservation, BudgetError> {
        self.ensure_time(BudgetPhase::Recovery)?;
        let limit = self.state.limits.max_retained_bytes;
        self.state
            .retained_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|next| *next <= limit)
            })
            .map_err(|used| BudgetError::RetainedBytes {
                requested: used.saturating_add(bytes),
                limit,
            })?;
        Ok(ByteReservation {
            state: Arc::clone(&self.state),
            bytes,
        })
    }

    /// Reattach checkpointed capacity to verified work ownership.
    ///
    /// Only a trusted host may use this after associating the capacity with the
    /// old work. Timeout or a disconnected caller is not evidence of release.
    /// In-process continuation must keep the original `TaskBudget` clone.
    #[cfg(test)] // 生产代码未调用，仅本文件测试使用
    pub fn adopt_retained_bytes(&self, bytes: usize) -> Result<ByteReservation, BudgetError> {
        if bytes == 0 {
            return Err(BudgetError::Invalid(
                "cannot adopt zero retained bytes".to_string(),
            ));
        }
        self.state
            .unclaimed_retained_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |unclaimed| {
                unclaimed.checked_sub(bytes)
            })
            .map_err(|_| {
                BudgetError::Invalid(
                    "retained bytes were already claimed or exceed the checkpoint".to_string(),
                )
            })?;
        Ok(ByteReservation {
            state: Arc::clone(&self.state),
            bytes,
        })
    }

    /// Track work without admission checks, for compatibility with old callers.
    /// New production callers must use [`Self::try_begin_work`].
    #[cfg(test)] // 生产代码未调用（无准入检查的兼容入口），仅本文件测试使用
    #[must_use]
    pub fn begin_work(&self) -> WorkReservation {
        let mut owners = match self.state.work_owners.lock() {
            Ok(owners) => owners,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.state.active_work.fetch_add(1, Ordering::AcqRel);
        let work = self.work_reservation(None, BudgetPhase::Ordinary);
        owners.work.retain(|work| work.strong_count() != 0);
        owners.work.push(Arc::downgrade(&work.state));
        if self.is_cancelled() {
            work.mark_retained();
        }
        work
    }

    /// Associate future work with an active admission permit without retaining
    /// that permit merely because the budget itself is still reachable.
    /// A new permit cannot replace an old one while any work remains active.
    pub fn attach_work_lifetime(&self, lifetime: Arc<dyn Send + Sync>) -> Result<(), BudgetError> {
        let mut owners = self
            .state
            .work_owners
            .lock()
            .map_err(|_| BudgetError::Invalid("work lifetime lock is poisoned".to_string()))?;
        if self.active_work() != 0 {
            return Err(BudgetError::Invalid(
                "cannot replace the lifetime of active work".to_string(),
            ));
        }
        owners.lifetime = Some(Arc::downgrade(&lifetime));
        Ok(())
    }

    /// Whether the trusted host's attached admission permit is still held.
    #[must_use]
    pub fn has_work_lifetime(&self) -> bool {
        self.state
            .work_owners
            .lock()
            .ok()
            .and_then(|owners| owners.lifetime.as_ref().and_then(Weak::upgrade))
            .is_some()
    }

    /// Cancel ordinary work without releasing work that is still running.
    pub fn cancel(&self) {
        self.state
            .active_work
            .fetch_or(CANCELLED_BIT, Ordering::AcqRel);
        let mut owners = match self.state.work_owners.lock() {
            Ok(owners) => owners,
            Err(poisoned) => poisoned.into_inner(),
        };
        owners.work.retain(|weak| {
            let Some(work) = weak.upgrade() else {
                return false;
            };
            if work.phase == BudgetPhase::Ordinary {
                work.mark_retained();
            }
            true
        });
        let cancellation = owners.cancellation.take();
        drop(owners);
        if let Some((sender, _)) = cancellation {
            let _ = sender.send(());
        }
    }

    /// Wait for explicit cancellation across all clones. Deadlines are phase-specific.
    pub async fn wait_cancelled(&self) {
        let cancelled = {
            let mut owners = self
                .state
                .work_owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Check under the registration lock so cancellation cannot miss a new waiter.
            if self.is_cancelled() {
                return;
            }
            let (_, receiver) = owners.cancellation.get_or_insert_with(|| {
                let (sender, receiver) = oneshot::channel();
                (sender, receiver.shared())
            });
            receiver.clone()
        };
        let _ = cancelled.await;
    }

    /// Return whether ordinary work has been cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.state.active_work.load(Ordering::Acquire) & CANCELLED_BIT != 0
    }

    /// Permanently restrict subsequent tool claims to read-only operations.
    pub fn restrict_to_read_only(&self) {
        self.state
            .active_work
            .fetch_or(READ_ONLY_BIT, Ordering::AcqRel);
    }

    /// Whether the host has restricted this task to diagnostics.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.state.active_work.load(Ordering::Acquire) & READ_ONLY_BIT != 0
    }

    /// Admit actual work atomically with respect to cancellation.
    pub fn try_begin_work(&self, phase: BudgetPhase) -> Result<WorkReservation, BudgetError> {
        self.try_begin_tool_work(phase, true)
    }

    /// Claim a tool with its trusted semantics, atomically with restrictions.
    pub fn try_begin_tool_work(
        &self,
        phase: BudgetPhase,
        read_only: bool,
    ) -> Result<WorkReservation, BudgetError> {
        if phase == BudgetPhase::Ordinary && self.is_cancelled() {
            return Err(BudgetError::Cancelled);
        }
        self.ensure_time(phase)?;
        let mut owners = self
            .state
            .work_owners
            .lock()
            .map_err(|_| BudgetError::Invalid("work lifetime lock is poisoned".to_string()))?;
        let lifetime = match owners.lifetime.as_ref() {
            Some(owner) => Some(owner.upgrade().ok_or_else(|| {
                BudgetError::Invalid("work admission permit is no longer held".to_string())
            })?),
            None => None,
        };
        self.ensure_time(phase)?;
        self.state
            .active_work
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if (phase == BudgetPhase::Ordinary && state & CANCELLED_BIT != 0)
                    || (!read_only && state & READ_ONLY_BIT != 0)
                    || state & WORK_COUNT_MASK == WORK_COUNT_MASK
                {
                    None
                } else {
                    Some(state + 1)
                }
            })
            .map_err(|state| {
                if phase == BudgetPhase::Ordinary && state & CANCELLED_BIT != 0 {
                    BudgetError::Cancelled
                } else if !read_only && state & READ_ONLY_BIT != 0 {
                    BudgetError::ReadOnly
                } else {
                    BudgetError::Invalid("too many active work items".to_string())
                }
            })?;
        let work = self.work_reservation(lifetime, phase);
        owners.work.retain(|work| work.strong_count() != 0);
        owners.work.push(Arc::downgrade(&work.state));
        Ok(work)
    }

    fn work_reservation(
        &self,
        lifetime: Option<Arc<dyn Send + Sync>>,
        phase: BudgetPhase,
    ) -> WorkReservation {
        WorkReservation {
            state: Arc::new(WorkState {
                budget: Arc::clone(&self.state),
                retained: AtomicBool::new(false),
                lifetime,
                phase,
            }),
        }
    }

    /// Number of real work items still held by their owners.
    #[must_use]
    pub fn active_work(&self) -> usize {
        self.state.active_work.load(Ordering::Acquire) & WORK_COUNT_MASK
    }

    /// Wait until real work and its admission lifetimes have been released.
    /// Callers share one notification; abandoning a wait never cancels work.
    /// The caller remains responsible for its own shutdown deadline.
    pub async fn wait_for_work_settlement(&self) -> Result<(), BudgetError> {
        loop {
            let settlement = {
                let mut owners = self.state.work_owners.lock().map_err(|_| {
                    BudgetError::Invalid("work lifetime lock is poisoned".to_string())
                })?;
                if self.active_work() == 0 {
                    return Ok(());
                }
                if owners
                    .settlement
                    .as_ref()
                    .is_some_and(|settlement| settlement.peek().is_some())
                {
                    owners.settlement = None;
                }
                owners
                    .settlement
                    .get_or_insert_with(|| {
                        WorkSettlement {
                            budget: Arc::downgrade(&self.state),
                        }
                        .shared()
                    })
                    .clone()
            };
            settlement.await;
        }
    }

    /// Read the shared counters and the remaining reservations.
    #[must_use]
    pub fn snapshot(&self) -> BudgetSnapshot {
        let limits = &self.state.limits;
        let tools = self.state.tool_calls.load(Ordering::Acquire);
        let retained = self.state.retained_bytes.load(Ordering::Acquire);
        let recovery_available = limits.run.max_tool_calls.saturating_sub(tools);
        let providers =
            u32::try_from(self.state.provider_calls.load(Ordering::Acquire)).unwrap_or(u32::MAX);
        let output = self.state.output_bytes.load(Ordering::Acquire);
        let total_remaining_ms = duration_ms(self.remaining(BudgetPhase::Recovery));
        BudgetSnapshot {
            usage: RunBudgetUsage {
                provider_calls: providers,
                tool_calls: tools,
                tool_output_bytes: output,
                reflection_rounds: u32::try_from(
                    self.state.reflection_rounds.load(Ordering::Acquire),
                )
                .unwrap_or(u32::MAX),
                compactions: u32::try_from(self.state.compactions.load(Ordering::Acquire))
                    .unwrap_or(u32::MAX),
                elapsed_ms: elapsed_ms(self.state.received_at),
            },
            available_provider_calls: limits.run.max_provider_calls.saturating_sub(providers),
            reserved_tools: recovery_available.min(limits.recovery_reserved_tools),
            available_ordinary_tools: (limits.run.max_tool_calls - limits.recovery_reserved_tools)
                .saturating_sub(tools),
            available_recovery_tools: recovery_available,
            reserved_recovery_ms: limits.recovery_reserved_ms.min(total_remaining_ms),
            ordinary_remaining_ms: duration_ms(self.remaining(BudgetPhase::Ordinary)),
            total_remaining_ms,
            retained_bytes: retained,
            available_bytes: limits.max_retained_bytes.saturating_sub(retained),
            available_output_bytes: limits.run.max_tool_output_bytes.saturating_sub(output),
            active_work: self.active_work(),
            retained_work: self.state.retained_work.load(Ordering::Acquire),
        }
    }
}

fn elapsed_ms(received_at: Instant) -> u64 {
    duration_ms(received_at.elapsed())
}
fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn charge(
    counter: &AtomicUsize,
    amount: usize,
    limit: usize,
    dimension: RunBudgetDimension,
) -> Result<(), BudgetError> {
    let result = counter.try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
        used.checked_add(amount).filter(|next| *next <= limit)
    });
    match result {
        Ok(_) => Ok(()),
        Err(used) => Err(RunBudgetExceeded {
            dimension,
            limit: limit as u64,
            used: used.saturating_add(amount) as u64,
        }
        .into()),
    }
}

/// Reservation that remains occupied until its owner really releases the bytes.
#[derive(Debug)]
pub struct ByteReservation {
    state: Arc<BudgetState>,
    bytes: usize,
}

struct WorkState {
    budget: Arc<BudgetState>,
    retained: AtomicBool,
    lifetime: Option<Arc<dyn Send + Sync>>,
    phase: BudgetPhase,
}

impl WorkState {
    fn mark_retained(&self) {
        if !self.retained.swap(true, Ordering::AcqRel) {
            self.budget.retained_work.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl std::fmt::Debug for WorkState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkState")
            .field("retained", &self.retained)
            .finish_non_exhaustive()
    }
}

impl Drop for WorkState {
    fn drop(&mut self) {
        if self.retained.load(Ordering::Acquire) {
            self.budget.retained_work.fetch_sub(1, Ordering::AcqRel);
        }
        drop(self.lifetime.take());
        let previous = self.budget.active_work.fetch_sub(1, Ordering::AcqRel);
        if previous & WORK_COUNT_MASK == 1 {
            self.budget.work_settled.wake();
        }
    }
}

/// Shared ownership of one real work item, including after caller timeout.
#[derive(Debug, Clone)]
pub struct WorkReservation {
    state: Arc<WorkState>,
}

impl WorkReservation {
    /// Mark that the caller stopped waiting while the work may still exist.
    pub fn mark_retained(&self) {
        self.state.mark_retained();
    }
}

impl Drop for ByteReservation {
    fn drop(&mut self) {
        self.state
            .retained_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::task::{Context, Wake, Waker};

    fn sample_context_budget() -> ContextBudgetSnapshot {
        ContextBudgetSnapshot {
            context_window: 4096,
            output_reserve: 512,
            headroom: 256,
            system_tokens: 64,
            tool_schema_tokens: 128,
            input_parts_tokens: 0,
            conversation_tokens: 420,
            conversation_messages: 3,
            protected_tokens: 100,
            protected_messages: 1,
            selected_tokens: 200,
            selected_messages: 2,
            request_upper_bound: 1160,
            outcome: ContextBudgetOutcome::Fits,
        }
    }

    #[test]
    fn context_budget_roundtrip_keeps_original_counters_and_deadline() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        assert_eq!(budget.agent_context_budget().unwrap(), None);
        budget.charge_provider().unwrap();
        budget.charge_tool(BudgetPhase::Ordinary).unwrap();
        let before = budget.checkpoint().unwrap();
        let checkpoint_clock = budget.state.last_checkpoint_us.load(Ordering::Acquire);
        let context = sample_context_budget();
        budget.clone().record_agent_context_budget(context).unwrap();
        for _ in 0..2 {
            assert_eq!(budget.agent_context_budget().unwrap(), Some(context));
        }
        assert_eq!(
            budget.state.last_checkpoint_us.load(Ordering::Acquire),
            checkpoint_clock
        );
        assert_eq!(
            budget.snapshot().usage.provider_calls,
            before.usage.provider_calls
        );
        assert_eq!(budget.snapshot().usage.tool_calls, before.usage.tool_calls);
        assert_eq!(budget.active_work(), 0);
        budget.cancel();
        budget.restrict_to_read_only();
        let checkpoint = budget.checkpoint().unwrap();
        let encoded = serde_json::to_value(&checkpoint).unwrap();
        let restored = TaskBudget::from_checkpoint(
            serde_json::from_value(encoded.clone()).unwrap(),
            Instant::now(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(restored.agent_context_budget().unwrap(), Some(context));
        assert_eq!(restored.state.deadline_utc, before.deadline_utc);
        assert_eq!(
            restored.snapshot().usage.provider_calls,
            before.usage.provider_calls
        );
        assert!(restored.is_cancelled() && restored.is_read_only());
        let mut legacy = encoded;
        legacy
            .as_object_mut()
            .unwrap()
            .remove("agent_context_budget");
        let legacy = TaskBudget::from_checkpoint(
            serde_json::from_value(legacy).unwrap(),
            Instant::now(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(legacy.agent_context_budget().unwrap(), None);
        assert_eq!(legacy.state.deadline_utc, before.deadline_utc);
        assert!(legacy.is_cancelled() && legacy.is_read_only());
        assert!(serialized_json_size(&context, 1024).is_ok());
    }

    #[test]
    fn context_budget_rejects_invalid_and_overflowing_metadata() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let context = sample_context_budget();
        budget.record_agent_context_budget(context).unwrap();
        let checkpoint = budget.checkpoint().unwrap();
        for fault in [
            "total",
            "protected",
            "count",
            "outcome",
            "fixed_overflow",
            "input_overflow",
        ] {
            let mut invalid = context;
            match fault {
                "total" => invalid.request_upper_bound += 1,
                "protected" => invalid.protected_tokens = invalid.conversation_tokens + 1,
                "count" => invalid.selected_messages = 0,
                "outcome" => invalid.outcome = ContextBudgetOutcome::RequestExceedsWindow,
                "fixed_overflow" => invalid.output_reserve = usize::MAX,
                _ => {
                    invalid.conversation_tokens = usize::MAX;
                    invalid.protected_tokens = usize::MAX;
                }
            }
            assert!(
                budget.record_agent_context_budget(invalid).is_err(),
                "{fault}"
            );
            assert_eq!(budget.agent_context_budget().unwrap(), Some(context));
            let mut damaged = checkpoint.clone();
            damaged.agent_context_budget = Some(invalid);
            assert!(
                TaskBudget::from_checkpoint(damaged, Instant::now(), Utc::now()).is_err(),
                "{fault}"
            );
        }
        for (window, outcome, upper_bound) in [
            (900, ContextBudgetOutcome::FixedInputExceedsWindow, 960),
            (
                1000,
                ContextBudgetOutcome::ProtectedContextExceedsWindow,
                1060,
            ),
            (1100, ContextBudgetOutcome::RequestExceedsWindow, 1160),
        ] {
            let mut refusal = context;
            refusal.context_window = window;
            refusal.outcome = outcome;
            refusal.request_upper_bound = upper_bound;
            if outcome != ContextBudgetOutcome::RequestExceedsWindow {
                refusal.selected_tokens = 0;
                refusal.selected_messages = 0;
            }
            refusal.validate().unwrap();
        }
    }

    #[derive(Default)]
    struct SettlementWake(AtomicUsize);

    impl Wake for SettlementWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    #[test]
    fn cancellation_wakes_all_clones_and_is_visible_to_late_waiters() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let other = budget.clone();
        let signals = [
            Arc::new(SettlementWake::default()),
            Arc::new(SettlementWake::default()),
        ];
        let wakers = signals.clone().map(Waker::from);
        let mut waiters = [
            Box::pin(budget.wait_cancelled()),
            Box::pin(other.wait_cancelled()),
        ];
        for (waiter, waker) in waiters.iter_mut().zip(&wakers) {
            assert!(
                waiter
                    .as_mut()
                    .poll(&mut Context::from_waker(waker))
                    .is_pending()
            );
        }
        assert!(other.wait_cancelled().now_or_never().is_none());
        other.cancel();
        assert!(
            signals
                .iter()
                .all(|signal| signal.0.load(Ordering::Acquire) > 0)
        );
        for waiter in waiters {
            assert_eq!(waiter.now_or_never(), Some(()));
        }
        assert_eq!(budget.wait_cancelled().now_or_never(), Some(()));
    }

    #[test]
    fn work_settlement_waits_for_all_owners_and_wakes_every_waiter() {
        struct Lifetime(Arc<AtomicBool>);
        impl Drop for Lifetime {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let released = Arc::new(AtomicBool::new(false));
        let lifetime = Arc::new(Lifetime(Arc::clone(&released)));
        budget.attach_work_lifetime(lifetime.clone()).unwrap();
        let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        let retained_owner = work.clone();
        drop(lifetime);
        budget.cancel();
        let recovery = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        let signals = [
            Arc::new(SettlementWake::default()),
            Arc::new(SettlementWake::default()),
        ];
        let wakers = signals.clone().map(Waker::from);
        let mut first = Box::pin(budget.wait_for_work_settlement());
        let mut second = Box::pin(budget.wait_for_work_settlement());
        assert!(
            first
                .as_mut()
                .poll(&mut Context::from_waker(&wakers[0]))
                .is_pending()
        );
        assert!(
            second
                .as_mut()
                .poll(&mut Context::from_waker(&wakers[1]))
                .is_pending()
        );
        drop(work);
        drop(recovery);
        assert_eq!(budget.active_work(), 1);
        assert!(!released.load(Ordering::Acquire));
        assert!(
            signals
                .iter()
                .all(|signal| signal.0.load(Ordering::Acquire) == 0)
        );
        drop(retained_owner);
        assert!(released.load(Ordering::Acquire));
        assert_eq!(budget.snapshot().active_work, 0);
        assert_eq!(budget.snapshot().retained_work, 0);
        assert!(
            signals
                .iter()
                .all(|signal| signal.0.load(Ordering::Acquire) > 0)
        );
        assert!(matches!(
            first.as_mut().poll(&mut Context::from_waker(&wakers[0])),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(matches!(
            second.as_mut().poll(&mut Context::from_waker(&wakers[1])),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(budget.is_cancelled());
    }

    #[test]
    fn work_settlement_survives_an_abandoned_wait_and_a_new_work_generation() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let signal = Arc::new(SettlementWake::default());
        let waker = Waker::from(Arc::clone(&signal));
        let mut context = Context::from_waker(&waker);
        let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        let mut abandoned = Box::pin(budget.wait_for_work_settlement());
        assert!(abandoned.as_mut().poll(&mut context).is_pending());
        drop(abandoned);
        assert_eq!(budget.active_work(), 1);
        assert!(!budget.is_cancelled());
        let mut replacement = Box::pin(budget.wait_for_work_settlement());
        let mut lagging = Box::pin(budget.wait_for_work_settlement());
        assert!(replacement.as_mut().poll(&mut context).is_pending());
        assert!(lagging.as_mut().poll(&mut context).is_pending());
        drop(work);
        assert!(signal.0.load(Ordering::Acquire) > 0);
        assert!(matches!(
            replacement.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
        drop(replacement);
        let new_work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        assert!(
            lagging.as_mut().poll(&mut context).is_pending(),
            "an earlier completion must not settle newly admitted real work"
        );
        let mut next = Box::pin(budget.wait_for_work_settlement());
        assert!(next.as_mut().poll(&mut context).is_pending());
        drop(new_work);
        assert!(matches!(
            lagging.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(matches!(
            next.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
    }

    #[test]
    fn work_settlement_handles_release_before_subscription_without_new_admission() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        let mut waiting = Box::pin(budget.wait_for_work_settlement());
        drop(work);
        budget.cancel();
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            waiting.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
        assert!(budget.is_cancelled());
        assert_eq!(budget.active_work(), 0);
        assert_eq!(budget.snapshot().usage.provider_calls, 0);
        assert_eq!(budget.snapshot().usage.tool_calls, 0);
    }

    #[test]
    fn zero_item_limit_is_rejected_before_a_task_budget_is_created() {
        let limits = ResourceLimits {
            max_item_bytes: 0,
            ..Default::default()
        };
        assert!(limits.validate().is_err());
        assert!(matches!(
            TaskBudget::new(limits, Instant::now()),
            Err(BudgetError::Invalid(_))
        ));
    }

    #[test]
    fn per_database_and_backup_limits_reject_zero_and_excess() {
        let defaults = StorageLimits::default();
        let invalid = [
            StorageLimits {
                wal_per_database_soft_bytes: 0,
                ..defaults
            },
            StorageLimits {
                wal_per_database_hard_bytes: defaults.wal_per_database_soft_bytes,
                ..defaults
            },
            StorageLimits {
                wal_per_database_hard_bytes: defaults.wal_per_database_hard_bytes + 1,
                ..defaults
            },
            StorageLimits {
                wal_transaction_growth_bytes: 0,
                ..defaults
            },
            StorageLimits {
                wal_transaction_growth_bytes: defaults.wal_transaction_growth_bytes + 1,
                ..defaults
            },
            StorageLimits {
                backup_read_bytes_per_second: 0,
                ..defaults
            },
            StorageLimits {
                backup_write_bytes_per_second: 0,
                ..defaults
            },
            StorageLimits {
                backup_deadline_ms: 0,
                ..defaults
            },
            StorageLimits {
                backup_burst_bytes: 0,
                ..defaults
            },
            StorageLimits {
                backup_read_bytes_per_second: defaults.backup_read_bytes_per_second + 1,
                ..defaults
            },
            StorageLimits {
                backup_deadline_ms: defaults.backup_deadline_ms + 1,
                ..defaults
            },
        ];
        for limits in invalid {
            assert!(limits.validate().is_err(), "accepted {limits:?}");
        }
        let tighter = StorageLimits {
            backup_write_bytes_per_second: 1,
            ..defaults
        };
        assert!(tighter.validate().is_ok());
    }

    #[test]
    fn configured_limits_cannot_expand_the_approved_ceilings() {
        let defaults = ResourceLimits::default();
        let mut invalid = Vec::new();
        let mut value = defaults.clone();
        value.active_tasks = 9;
        invalid.push(value);
        let mut value = defaults.clone();
        value.waiting_tasks = 17;
        invalid.push(value);
        let mut value = defaults.clone();
        value.run.max_duration_ms = 35_001;
        invalid.push(value);
        let mut value = defaults.clone();
        value.run.max_provider_calls = 3;
        invalid.push(value);
        let mut value = defaults.clone();
        value.run.max_tool_calls = 13;
        invalid.push(value);
        let mut value = defaults.clone();
        value.run.max_tool_output_bytes = 256 * 1024 + 1;
        invalid.push(value);
        let mut value = defaults.clone();
        value.max_item_bytes = 256 * 1024 + 1;
        invalid.push(value);
        let mut value = defaults.clone();
        value.max_retained_bytes = 2 * 1024 * 1024 + 1;
        invalid.push(value);
        let mut value = defaults.clone();
        value.event_page_rows = 65;
        invalid.push(value);
        let mut value = defaults.clone();
        value.event_page_bytes = 512 * 1024 + 1;
        invalid.push(value);
        let mut value = defaults.clone();
        value.recovery_reserved_ms = 4_999;
        invalid.push(value);
        let mut value = defaults.clone();
        value.recovery_reserved_tools = 1;
        invalid.push(value);
        for value in invalid {
            assert!(value.validate().is_err(), "accepted {value:?}");
        }
        let mut tighter = defaults;
        tighter.active_tasks = 1;
        tighter.waiting_tasks = 0;
        tighter.run.max_duration_ms = 20_000;
        tighter.run.max_tool_calls = 6;
        assert!(tighter.validate().is_ok());
    }

    #[test]
    fn defaults_fit_volume_and_reject_invalid_limits() {
        let mut limits = ResourceLimits::default();
        limits.validate().unwrap();
        assert_eq!(limits.active_tasks, 8);
        assert_eq!(limits.waiting_tasks, 16);
        assert_eq!(limits.run.max_duration_ms, 35_000);
        assert_eq!(limits.storage.volume_bytes, 1024 * 1024 * 1024);
        assert_eq!(limits.storage.wal_soft_bytes, 32 * 1024 * 1024);
        assert_eq!(limits.storage.wal_reserve_bytes, 32 * 1024 * 1024);
        assert_eq!(limits.os_memory.full_group_bytes, 256 * 1024 * 1024);
        assert_eq!(limits.os_memory.limited_group_bytes, 128 * 1024 * 1024);
        assert_eq!(limits.os_memory.system_reserve_bytes, 128 * 1024 * 1024);
        limits.storage.volume_bytes -= 1;
        assert!(limits.validate().is_err());
        limits.storage = StorageLimits::default();
        limits.storage.graph_db_bytes = u64::MAX;
        assert!(limits.validate().is_err());
        limits.storage = StorageLimits::default();
        limits.os_memory.limited_group_bytes = limits.os_memory.full_group_bytes + 1;
        assert!(limits.validate().is_err());
        limits.os_memory = OsMemoryLimits::default();
        limits.recovery_reserved_tools = limits.run.max_tool_calls;
        assert!(limits.validate().is_err());
    }

    #[test]
    fn clones_share_attempts_and_recovery_reservation() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let child = budget.clone();
        budget.charge_provider().unwrap();
        child.charge_provider().unwrap();
        assert!(budget.charge_provider().is_err());
        for _ in 0..10 {
            child.charge_tool(BudgetPhase::Ordinary).unwrap();
        }
        assert!(budget.charge_tool(BudgetPhase::Ordinary).is_err());
        for _ in 0..2 {
            budget.charge_tool(BudgetPhase::Recovery).unwrap();
        }
        assert!(child.charge_tool(BudgetPhase::Recovery).is_err());
        assert_eq!(budget.snapshot().usage.tool_calls, 12);
    }

    #[test]
    fn checkpoint_does_not_reset_time_or_usage() {
        let start = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
        let budget = TaskBudget::new(ResourceLimits::default(), start).unwrap();
        budget.charge_provider().unwrap();
        budget.charge_tool(BudgetPhase::Ordinary).unwrap();
        let checkpoint = budget.checkpoint().unwrap();
        let now = checkpoint.checkpointed_at_utc + chrono::Duration::seconds(5);
        let restored =
            TaskBudget::from_checkpoint(checkpoint.clone(), Instant::now(), now).unwrap();
        assert!(restored.remaining(BudgetPhase::Recovery) <= Duration::from_secs(20));
        assert!(restored.remaining(BudgetPhase::Ordinary) <= Duration::from_secs(15));
        assert_eq!(restored.snapshot().usage.provider_calls, 1);
        assert_eq!(restored.snapshot().usage.tool_calls, 1);
        assert!(matches!(
            TaskBudget::from_checkpoint(
                checkpoint.clone(),
                Instant::now(),
                checkpoint.checkpointed_at_utc - chrono::Duration::seconds(1)
            ),
            Err(BudgetError::ClockRollback)
        ));
        let mut invalid = checkpoint;
        invalid.deadline_utc += chrono::Duration::seconds(1);
        assert!(TaskBudget::from_checkpoint(invalid, Instant::now(), now).is_err());
    }

    #[test]
    fn ordinary_deadline_preserves_recovery_time_and_byte_guards() {
        let start = Instant::now().checked_sub(Duration::from_secs(31)).unwrap();
        let budget = TaskBudget::new(ResourceLimits::default(), start).unwrap();
        assert_eq!(budget.remaining(BudgetPhase::Ordinary), Duration::ZERO);
        assert!(budget.charge_provider().is_err());
        budget.charge_tool(BudgetPhase::Recovery).unwrap();
        let guard = budget.reserve_bytes(100).unwrap();
        let other = budget.clone();
        assert_eq!(other.snapshot().retained_bytes, 100);
        drop(budget);
        assert_eq!(other.snapshot().retained_bytes, 100);
        drop(guard);
        assert_eq!(other.snapshot().retained_bytes, 0);
        assert!(other.check_item_bytes(256 * 1024 + 1).is_err());
    }

    #[test]
    fn retained_input_output_and_event_page_share_the_parent_limit() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let input = budget.reserve_bytes(256 * 1024).unwrap();
        let output = budget.reserve_bytes(256 * 1024).unwrap();
        let page = budget.reserve_bytes(512 * 1024).unwrap();
        assert_eq!(budget.snapshot().retained_bytes, 1024 * 1024);
        let rest = budget.reserve_bytes(1024 * 1024).unwrap();
        assert!(matches!(
            budget.reserve_bytes(1),
            Err(BudgetError::RetainedBytes { .. })
        ));
        assert_eq!(budget.snapshot().available_bytes, 0);
        drop((input, output, page, rest));
        assert_eq!(budget.snapshot().retained_bytes, 0);
    }

    #[test]
    fn concurrent_provider_charges_cannot_exceed_the_limit() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let threads: Vec<_> = (0..12)
            .map(|_| {
                let budget = budget.clone();
                std::thread::spawn(move || budget.charge_provider().is_ok())
            })
            .collect();
        assert_eq!(
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .filter(|ok| *ok)
                .count(),
            2
        );
    }

    #[test]
    fn concurrent_checkpoints_do_not_report_false_clock_rollback() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let threads: Vec<_> = (0..12)
            .map(|_| {
                let budget = budget.clone();
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        budget.checkpoint().unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn restored_retained_bytes_require_unique_adoption() {
        let old = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let original = old.reserve_bytes(100).unwrap();
        let checkpoint = old.checkpoint().unwrap();
        let restored = TaskBudget::from_checkpoint(
            checkpoint.clone(),
            Instant::now(),
            checkpoint.checkpointed_at_utc,
        )
        .unwrap();
        assert_eq!(restored.snapshot().retained_bytes, 100);
        assert!(restored.adopt_retained_bytes(101).is_err());
        let first = restored.adopt_retained_bytes(60).unwrap();
        assert!(restored.adopt_retained_bytes(60).is_err());
        let second = restored.adopt_retained_bytes(40).unwrap();
        assert!(restored.adopt_retained_bytes(1).is_err());
        drop(first);
        assert_eq!(restored.snapshot().retained_bytes, 40);
        drop(second);
        assert_eq!(restored.snapshot().retained_bytes, 0);
        drop(original);
    }

    #[test]
    fn timed_out_work_remains_held_until_the_last_owner_drops() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let worker = budget.begin_work();
        let caller = worker.clone();
        assert_eq!(budget.active_work(), 1);
        caller.mark_retained();
        caller.mark_retained();
        drop(caller);
        assert_eq!(budget.snapshot().active_work, 1);
        assert_eq!(budget.snapshot().retained_work, 1);
        drop(worker);
        assert_eq!(budget.active_work(), 0);
        assert_eq!(budget.snapshot().retained_work, 0);
    }

    #[test]
    fn cancellation_survives_restore_and_keeps_existing_work() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let active = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        budget.cancel();
        assert!(budget.is_cancelled());
        assert_eq!(budget.remaining(BudgetPhase::Ordinary), Duration::ZERO);
        assert!(matches!(
            budget.try_begin_work(BudgetPhase::Ordinary),
            Err(BudgetError::Cancelled)
        ));
        assert_eq!(budget.active_work(), 1);
        assert_eq!(budget.snapshot().retained_work, 1);
        budget.cancel();
        active.mark_retained();
        assert_eq!(budget.snapshot().retained_work, 1);
        let recovery = budget.try_begin_work(BudgetPhase::Recovery).unwrap();
        assert_eq!(budget.snapshot().retained_work, 1);
        let checkpoint = budget.checkpoint().unwrap();
        let restored = TaskBudget::from_checkpoint(
            checkpoint.clone(),
            Instant::now(),
            checkpoint.checkpointed_at_utc,
        )
        .unwrap();
        assert!(restored.is_cancelled());
        assert!(restored.try_begin_work(BudgetPhase::Ordinary).is_err());
        drop(active);
        assert_eq!(budget.snapshot().retained_work, 0);
        drop(recovery);
        assert_eq!(budget.active_work(), 0);
    }

    #[test]
    fn cancellation_and_admission_use_one_atomic_state() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let other = budget.clone();
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            receive.recv().unwrap();
            other.try_begin_work(BudgetPhase::Ordinary).is_err()
        });
        budget.cancel();
        send.send(()).unwrap();
        assert!(worker.join().unwrap());
        assert_eq!(budget.active_work(), 0);
    }

    #[test]
    fn cancellation_marks_every_work_item_admitted_concurrently() {
        for _ in 0..128 {
            let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
            let worker_budget = budget.clone();
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let worker_barrier = barrier.clone();
            let worker = std::thread::spawn(move || {
                worker_barrier.wait();
                worker_budget.try_begin_work(BudgetPhase::Ordinary)
            });
            barrier.wait();
            budget.cancel();
            if let Ok(work) = worker.join().unwrap() {
                assert_eq!(budget.snapshot().active_work, 1);
                assert_eq!(budget.snapshot().retained_work, 1);
                drop(work);
            }
            assert_eq!(budget.snapshot().active_work, 0);
            assert_eq!(budget.snapshot().retained_work, 0);
        }
    }

    #[test]
    fn work_retains_admission_and_prevents_rebinding_until_it_exits() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        assert!(!budget.has_work_lifetime());
        let permit = Arc::new(());
        let weak = Arc::downgrade(&permit);
        budget.attach_work_lifetime(permit.clone()).unwrap();
        assert!(budget.has_work_lifetime());
        let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
        drop(permit);
        assert!(weak.upgrade().is_some());
        assert!(budget.attach_work_lifetime(Arc::new(())).is_err());
        drop(work);
        assert!(weak.upgrade().is_none());
        assert!(!budget.has_work_lifetime());
        assert!(budget.try_begin_work(BudgetPhase::Ordinary).is_err());
        let next = Arc::new(());
        budget.attach_work_lifetime(next.clone()).unwrap();
        assert!(budget.try_begin_work(BudgetPhase::Ordinary).is_ok());
    }

    #[test]
    fn read_only_restriction_survives_checkpoint_and_blocks_effect_claims() {
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        budget.restrict_to_read_only();
        assert!(matches!(
            budget.try_begin_tool_work(BudgetPhase::Ordinary, false),
            Err(BudgetError::ReadOnly)
        ));
        let read = budget
            .try_begin_tool_work(BudgetPhase::Ordinary, true)
            .unwrap();
        assert_eq!(budget.active_work(), 1);
        drop(read);
        let restored =
            TaskBudget::from_checkpoint(budget.checkpoint().unwrap(), Instant::now(), Utc::now())
                .unwrap();
        assert!(restored.is_read_only());
        assert!(matches!(
            restored.try_begin_tool_work(BudgetPhase::Recovery, false),
            Err(BudgetError::ReadOnly)
        ));
        assert_eq!(restored.active_work(), 0);
    }

    #[test]
    fn storage_categories_cannot_exceed_the_deployment_ceiling() {
        let mut limits = StorageLimits::default();
        limits.logs_bytes += 1;
        limits.backup_temp_bytes -= 1;
        assert!(limits.validate().is_err());
        let mut limits = StorageLimits::default();
        limits.logs_bytes /= 2;
        assert!(limits.validate().is_ok());
    }
}
