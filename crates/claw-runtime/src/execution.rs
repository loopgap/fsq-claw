//! Execution kernel for authorized, observable tool dispatch.

use crate::budget::wait_for_permit;
use chrono::{DateTime, Utc};
use claw_api::budget::{BudgetPhase, ResourceLimits, TaskBudget, WorkReservation};
use claw_api::{
    ActionPlan, ClawError, ExecutionEvent, ExecutionRequest, ExecutionResult, ExecutionState,
    ExecutionStep, PolicyDecision, Tool, ToolActionQuery, ToolCompletionEvidence,
    ToolExecutionContext, ToolLocalWorkLifetime, ToolPolicyHint,
};
use claw_tools::{PolicyGate, ToolProfile, ToolRegistry};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, RwLock, Semaphore, broadcast, watch};

const SAFETY_ACTION_LANE_CAPACITY: usize = 1;
const RECOVERY_STABLE_TIME: Duration = Duration::from_secs(60);
const RECOVERY_MAX_PROBE_GAP: Duration = Duration::from_secs(10);

/// Runtime profile for deployment-specific defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeProfile {
    #[default]
    PcAgent,
    EmbeddedAgent,
}

impl RuntimeProfile {
    /// Ordinary runs share this profile ceiling across the host and its agent leases.
    pub(crate) fn max_concurrent_runs(self, configured: usize) -> usize {
        match self {
            Self::PcAgent => configured.max(1),
            Self::EmbeddedAgent => 1,
        }
    }

    /// Convert into a tool profile.
    #[must_use]
    pub fn tool_profile(self) -> ToolProfile {
        match self {
            Self::PcAgent => ToolProfile::PcAgent,
            Self::EmbeddedAgent => ToolProfile::EmbeddedAgent,
        }
    }
}

/// A single execution run session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSession {
    pub trace_id: String,
    pub goal: String,
    pub steps: Vec<ExecutionStep>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub recovery_actions: Vec<String>,
    #[serde(skip, default = "Instant::now")]
    pub last_activity: Instant,
    /// Monotonic tick used as BTreeMap key for O(log n) LRU eviction.
    #[serde(skip)]
    last_activity_tick: u64,
}

impl RunSession {
    /// Create a new run session.
    #[must_use]
    pub fn new(trace_id: impl Into<String>, goal: impl Into<String>, tick: u64) -> Self {
        Self {
            trace_id: trace_id.into(),
            goal: goal.into(),
            steps: Vec::new(),
            started_at: Utc::now(),
            completed_at: None,
            recovery_actions: Vec::new(),
            last_activity: Instant::now(),
            last_activity_tick: tick,
        }
    }
}

/// Basic execution metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelMetrics {
    pub sessions: usize,
    pub active_sessions: usize,
    pub completed_steps: usize,
    pub failed_steps: usize,
}

/// Health snapshot for the execution kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelHealth {
    pub healthy: bool,
    pub status: String,
    pub active_sessions: usize,
}

struct PhysicalResource {
    slot: Arc<Semaphore>,
    unresolved: StdMutex<Option<ToolExecutionContext>>,
    safety_slot: Arc<Semaphore>,
    unresolved_safety: StdMutex<Option<ToolExecutionContext>>,
}

/// The registered tool and read/write class select one bounded permit lane.
type ToolSlots = Arc<DashMap<(String, bool), Arc<Semaphore>>>;

struct ToolHealth {
    isolated: AtomicBool,
    isolation_persisted: AtomicBool,
    active: AtomicUsize,
    probes: AtomicU64,
    failures: AtomicU64,
    timeouts: AtomicU64,
    restored: AtomicU64,
    healthy: StdMutex<Option<(Instant, Instant)>>,
    unresolved_effect: StdMutex<Option<ToolExecutionContext>>,
    effect_slot: Arc<Semaphore>,
}

impl Default for ToolHealth {
    fn default() -> Self {
        Self {
            isolated: AtomicBool::new(false),
            isolation_persisted: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            probes: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            restored: AtomicU64::new(0),
            healthy: StdMutex::new(None),
            unresolved_effect: StdMutex::new(None),
            effect_slot: Arc::new(Semaphore::new(1)),
        }
    }
}

impl ToolHealth {
    fn isolate(&self) {
        match self.healthy.lock() {
            Ok(mut healthy) => {
                self.isolated.store(true, Ordering::Release);
                *healthy = None;
            }
            Err(_) => self.isolated.store(true, Ordering::Release),
        }
    }

    fn probe_succeeded(&self, now: Instant) {
        let Ok(mut healthy) = self.healthy.lock() else {
            return;
        };
        match *healthy {
            Some((start, last))
                if now.saturating_duration_since(last) <= RECOVERY_MAX_PROBE_GAP =>
            {
                *healthy = Some((start, now));
                if now.saturating_duration_since(start) >= RECOVERY_STABLE_TIME
                    && self.isolation_persisted.load(Ordering::Acquire)
                {
                    self.isolated.store(false, Ordering::Release);
                    self.restored.fetch_add(1, Ordering::AcqRel);
                    *healthy = None;
                }
            }
            _ => *healthy = Some((now, now)),
        }
    }
}

struct ActiveToolWork(Arc<ToolHealth>);

impl ActiveToolWork {
    fn new(health: Arc<ToolHealth>) -> Self {
        health.active.fetch_add(1, Ordering::AcqRel);
        Self(health)
    }
}

impl Drop for ActiveToolWork {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Directly observed tool-fault and recovery counts for this kernel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolRecoveryStatus {
    pub isolated_tools: usize,
    pub isolated_physical_resources: usize,
    /// Nonphysical effectful tools whose previous action remains unresolved.
    pub isolated_effect_tools: usize,
    pub physical_unavailable: bool,
    /// Global quarantine of new non-safety side effects.
    pub effects_unavailable: bool,
    pub probes: u64,
    pub failures: u64,
    pub timeouts: u64,
    pub restored: u64,
}

/// Durable isolation state for a registered optional tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolRecoveryCheckpoint {
    pub tool_name: String,
    pub isolated: bool,
}

/// Host-owned persistence for tool isolation transitions.
#[async_trait::async_trait]
pub trait ToolRecoveryStore: Send + Sync {
    async fn save_tool_recovery(&self, checkpoint: &ToolRecoveryCheckpoint)
    -> claw_api::Result<()>;
}

struct RetainOnDrop {
    work: Option<WorkReservation>,
    cancelled: Arc<AtomicBool>,
}

impl RetainOnDrop {
    fn completed(&mut self) {
        self.work.take();
    }

    fn retained(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(work) = &self.work {
            work.mark_retained();
        }
    }
}

impl Drop for RetainOnDrop {
    fn drop(&mut self) {
        self.retained();
    }
}

impl PhysicalResource {
    fn new() -> Self {
        Self {
            slot: Arc::new(Semaphore::new(1)),
            unresolved: StdMutex::new(None),
            safety_slot: Arc::new(Semaphore::new(1)),
            unresolved_safety: StdMutex::new(None),
        }
    }

    fn unresolved_for(&self, safety: bool) -> &StdMutex<Option<ToolExecutionContext>> {
        if safety {
            &self.unresolved_safety
        } else {
            &self.unresolved
        }
    }
}

/// Owned global, per-tool and physical permits for one dispatch.
pub(crate) struct ToolPermit {
    prepared: claw_tools::PreparedTool,
    _global: Option<OwnedSemaphorePermit>,
    _per_tool: OwnedSemaphorePermit,
    _physical: Option<OwnedSemaphorePermit>,
    _effect: Option<OwnedSemaphorePermit>,
    physical: Option<Arc<PhysicalResource>>,
    health: Option<Arc<ToolHealth>>,
    effectful: bool,
    safety_action: bool,
    _active: Option<ActiveToolWork>,
    expected_recovery: Option<crate::graph::ToolRecoverySnapshot>,
}

impl ToolPermit {
    pub(crate) fn expect_recovery(&mut self, snapshot: crate::graph::ToolRecoverySnapshot) {
        self.expected_recovery = Some(snapshot);
    }

    fn mark_started(&self, identity: &ToolExecutionContext) -> claw_api::Result<()> {
        if self.effectful {
            // Hold the stop state until the ordinary write's identity is published.
            let _stop_state = if let Some(resource) = &self.physical
                && !self.safety_action
            {
                let state = resource.unresolved_safety.lock().map_err(|_| {
                    ClawError::ResourceLimit("physical resource state unavailable".to_string())
                })?;
                if state.is_some() {
                    return Err(ClawError::ResourceLimit(
                        "physical resource is isolated by an unresolved stop".to_string(),
                    ));
                }
                Some(state)
            } else {
                None
            };
            let state = if let Some(resource) = &self.physical {
                resource.unresolved_for(self.safety_action)
            } else if let Some(health) = &self.health {
                &health.unresolved_effect
            } else {
                return Err(ClawError::ResourceLimit(
                    "tool resource state unavailable".to_string(),
                ));
            };
            let mut unresolved = state.lock().map_err(|_| {
                ClawError::ResourceLimit("execution resource state unavailable".to_string())
            })?;
            if unresolved.is_some() {
                return Err(ClawError::ResourceLimit(
                    "execution resource is isolated".to_string(),
                ));
            }
            *unresolved = Some(identity.clone());
        }
        Ok(())
    }
}

/// Kernel that owns tool authorization, dispatch, sessions, and events.
#[derive(Clone)]
pub struct ExecutionKernel {
    registry: Arc<ToolRegistry>,
    policy: PolicyGate,
    admission: Arc<crate::budget::AdmissionBudget>,
    sessions: Arc<DashMap<String, RunSession>>,
    events: broadcast::Sender<ExecutionEvent>,
    dispatch_count: Arc<AtomicU64>,
    max_sessions: usize,
    session_expiry: Duration,
    /// Monotonically increasing tick for LRU ordering.
    next_tick: Arc<AtomicU64>,
    /// Auxiliary BTreeMap for O(log n) LRU eviction: `tick → trace_id`.
    lru_index: Arc<std::sync::RwLock<BTreeMap<u64, String>>>,
    /// Rejects new work before shutdown starts draining in-flight dispatches.
    accepting: Arc<AtomicBool>,
    /// Read guards span complete dispatches; shutdown takes the write guard.
    dispatch_gate: Arc<RwLock<()>>,
    tool_global_slots: Arc<Semaphore>,
    tool_slots: ToolSlots,
    tool_wait_slots: Arc<Semaphore>,
    tool_resources: Arc<HashMap<String, String>>,
    physical_resources: Arc<HashMap<String, Arc<PhysicalResource>>>,
    physical_unavailable: Arc<AtomicBool>,
    effects_unavailable: Arc<StdMutex<bool>>,
    recovery_query_slots: Arc<Semaphore>,
    tool_health: Arc<HashMap<String, Arc<ToolHealth>>>,
    recovery_store: Arc<StdMutex<Option<Weak<dyn ToolRecoveryStore>>>>,
    /// One reserved lane for actions whose only purpose is reducing physical
    /// risk (for example, a robot stop).  Ordinary tools never acquire this
    /// semaphore, so a saturated normal lane cannot starve a safety action.
    safety_action_slots: Arc<Semaphore>,
    safety_wait_slots: Arc<Semaphore>,
    /// Per-tool permits for the reserved safety lane.  The map is populated
    /// from the fixed registry at construction time; it is never keyed by
    /// request IDs and therefore cannot grow with dispatch volume.
    safety_tool_slots: Arc<DashMap<String, Arc<Semaphore>>>,
    /// The last kernel clone closes this sender, allowing the cleanup task to
    /// exit instead of surviving as an unowned detached task.
    _cleanup_stop: watch::Sender<()>,
}

impl ExecutionKernel {
    pub(crate) async fn prepare_tool(
        &self,
        request: &ExecutionRequest,
        run_id: Option<&str>,
    ) -> claw_api::Result<claw_tools::PreparedTool> {
        self.registry.prepare_tool(request, run_id).await
    }

    pub(crate) fn selected_policy_decision(
        &self,
        tool: &claw_tools::PreparedTool,
        arguments: &serde_json::Value,
    ) -> PolicyDecision {
        self.policy.evaluate(tool.tool().as_ref(), arguments)
    }
    pub(crate) fn binding_fingerprint(&self) -> claw_api::Result<(String, String)> {
        Ok((self.policy.fingerprint()?, self.registry.fingerprint()?))
    }
    /// Create a kernel from a registry and policy.
    #[must_use]
    pub fn new(registry: ToolRegistry, policy: PolicyGate) -> Self {
        Self::with_session_expiry(registry, policy, 3600, 1000)
    }

    /// Create a kernel with custom session expiry and max sessions.
    #[must_use]
    pub fn with_session_expiry(
        registry: ToolRegistry,
        policy: PolicyGate,
        session_expiry_secs: u64,
        max_sessions: usize,
    ) -> Self {
        let (events, _) = broadcast::channel(256);
        let sessions = Arc::new(DashMap::new());
        let lru_index = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        let next_tick = Arc::new(AtomicU64::new(1));
        let (cleanup_stop, mut cleanup_rx) = watch::channel(());
        let default_tool_limit = policy.default_limits().max_concurrency.max(1);
        let tool_slots = Arc::new(DashMap::new());
        let safety_tool_slots = Arc::new(DashMap::new());
        let mut tool_resources = HashMap::new();
        let mut physical_resources = HashMap::new();
        let mut tool_health = HashMap::new();
        let mut invalid_resource = false;
        for name in registry.names() {
            if let Some(tool) = registry.get(&name) {
                tool_health.insert(name.clone(), Arc::new(ToolHealth::default()));
                for read_only in [false, true] {
                    tool_slots.insert(
                        (name.clone(), read_only),
                        Arc::new(Semaphore::new(tool.limits().max_concurrency.max(1))),
                    );
                }
                // Keep a fixed one-entry-per-registered-tool safety lane.  A
                // concrete invocation decides whether it uses this lane from
                // ToolSemantics, while preallocation prevents request-driven
                // semaphore-map growth.
                safety_tool_slots
                    .insert(name, Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)));
                if let Some(resource) = tool.physical_resource() {
                    if resource.trim().is_empty() {
                        invalid_resource = true;
                    } else {
                        let resource = resource.to_string();
                        physical_resources
                            .entry(resource.clone())
                            .or_insert_with(|| Arc::new(PhysicalResource::new()));
                        tool_resources.insert(tool.name().to_string(), resource);
                    }
                }
            }
        }

        // Spawn background cleanup task only when a Tokio runtime is active.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let sessions_bg = Arc::clone(&sessions);
            let lru_bg = Arc::clone(&lru_index);
            handle.spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(60));
                interval.tick().await; // skip first immediate tick
                loop {
                    tokio::select! {
                        _ = interval.tick() => {}
                        changed = cleanup_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            continue;
                        }
                    }
                    let now = Instant::now();

                    // Phase 1: remove time-expired sessions
                    {
                        if let Ok(mut lru) = lru_bg.write() {
                            sessions_bg.retain(|_, s: &mut RunSession| {
                                let expired = now.duration_since(s.last_activity)
                                    >= Duration::from_secs(session_expiry_secs);
                                if expired {
                                    lru.remove(&s.last_activity_tick);
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                    }

                    // Phase 2: evict oldest-by-activity sessions if over capacity.
                    {
                        if let Ok(mut lru) = lru_bg.write() {
                            while sessions_bg.len() > max_sessions {
                                let victim_tick = match lru.keys().next().copied() {
                                    Some(t) => t,
                                    None => break,
                                };
                                if let Some(victim_id) = lru.remove(&victim_tick) {
                                    sessions_bg.remove(&victim_id);
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }
            });
        }

        Self {
            registry: Arc::new(registry),
            policy,
            admission: Arc::new(
                crate::budget::AdmissionBudget::new(
                    ResourceLimits::default().active_tasks,
                    ResourceLimits::default().waiting_tasks,
                )
                .unwrap_or_else(|_| crate::budget::AdmissionBudget::closed()),
            ),
            sessions,
            events,
            dispatch_count: Arc::new(AtomicU64::new(0)),
            max_sessions,
            session_expiry: Duration::from_secs(session_expiry_secs),
            next_tick,
            lru_index,
            accepting: Arc::new(AtomicBool::new(true)),
            dispatch_gate: Arc::new(RwLock::new(())),
            tool_global_slots: Arc::new(Semaphore::new(default_tool_limit)),
            tool_slots,
            tool_wait_slots: Arc::new(Semaphore::new(ResourceLimits::default().waiting_tasks)),
            tool_resources: Arc::new(tool_resources),
            physical_resources: Arc::new(physical_resources),
            physical_unavailable: Arc::new(AtomicBool::new(invalid_resource)),
            effects_unavailable: Arc::new(StdMutex::new(false)),
            recovery_query_slots: Arc::new(Semaphore::new(1)),
            tool_health: Arc::new(tool_health),
            recovery_store: Arc::new(StdMutex::new(None)),
            safety_action_slots: Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)),
            safety_wait_slots: Arc::new(Semaphore::new(1)),
            safety_tool_slots,
            _cleanup_stop: cleanup_stop,
        }
    }

    /// Create a kernel from a list of tools.
    #[must_use]
    pub fn with_tools(tools: Vec<Arc<dyn Tool>>, policy: PolicyGate) -> Self {
        Self::new(ToolRegistry::with_tools(tools), policy)
    }

    /// Create a kernel with the default tools for a runtime profile.
    #[must_use]
    pub fn for_profile(profile: RuntimeProfile, policy: PolicyGate) -> Self {
        Self::for_profile_with_tools(profile, policy, Vec::new())
    }

    /// Create a profile kernel with additional application tools.
    #[must_use]
    pub fn for_profile_with_tools(
        profile: RuntimeProfile,
        policy: PolicyGate,
        tools: Vec<Arc<dyn Tool>>,
    ) -> Self {
        // Application tools never grant themselves host capabilities. The
        // profile or host must authorize every capability explicitly.
        let policy =
            policy.with_capabilities(profile.tool_profile().capabilities().iter().copied());
        let mut registry = claw_tools::default_registry(profile.tool_profile());
        for tool in tools {
            // An application tool that collides with a built-in must not abort
            // the process. Keep the built-in registration and report the
            // application tool as unavailable.
            if let Err(error) = registry.register_arc(tool) {
                tracing::error!(
                    %error,
                    "application tool rejected; that tool is unavailable in this kernel"
                );
            }
        }
        Self::for_profile_with_registry(profile, policy, registry)
    }

    /// Create a profile kernel from an already assembled registry.
    #[must_use]
    pub fn for_profile_with_registry(
        profile: RuntimeProfile,
        policy: PolicyGate,
        registry: ToolRegistry,
    ) -> Self {
        match profile {
            RuntimeProfile::PcAgent => Self::new(registry, policy),
            RuntimeProfile::EmbeddedAgent => {
                use claw_config::constants::{
                    EMBEDDED_MAX_SESSIONS, EMBEDDED_MAX_TOOL_CONCURRENCY,
                    EMBEDDED_SESSION_EXPIRY_SECS,
                };
                Self::with_session_expiry(
                    registry,
                    policy,
                    EMBEDDED_SESSION_EXPIRY_SECS,
                    EMBEDDED_MAX_SESSIONS,
                )
                .with_tool_concurrency_ceiling(EMBEDDED_MAX_TOOL_CONCURRENCY)
            }
        }
    }

    /// Apply a deployment hard ceiling to global and per-tool permits.
    #[must_use]
    pub fn with_tool_concurrency_ceiling(mut self, ceiling: usize) -> Self {
        let ceiling = ceiling.max(1);
        let global = self.tool_global_slots.available_permits();
        self.tool_global_slots = Arc::new(Semaphore::new(ceiling.min(global.max(1)).max(1)));
        let capped = Arc::new(DashMap::new());
        for entry in self.tool_slots.iter() {
            capped.insert(
                entry.key().clone(),
                Arc::new(Semaphore::new(
                    ceiling.min(entry.value().available_permits().max(1)),
                )),
            );
        }
        self.tool_slots = capped;
        self.safety_action_slots = Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY));
        self.safety_wait_slots = Arc::new(Semaphore::new(1));
        let safety_capped = Arc::new(DashMap::new());
        for name in self.registry.names() {
            safety_capped.insert(name, Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)));
        }
        self.safety_tool_slots = safety_capped;
        self
    }

    /// Share the trusted host's admission boundary with all kernel clones.
    #[must_use]
    pub fn with_admission(mut self, admission: Arc<crate::budget::AdmissionBudget>) -> Self {
        self.admission = admission;
        self
    }

    /// Return the admission boundary used by direct and graph dispatch.
    #[must_use]
    pub fn admission_budget(&self) -> Arc<crate::budget::AdmissionBudget> {
        Arc::clone(&self.admission)
    }

    /// Block new non-safety side effects until the host reconciles durable state.
    /// Reads, probes, and policy-authorized safety actions remain available.
    /// This quarantine is sticky for this kernel's lifetime.
    pub fn restore_global_effect_quarantine(&self) {
        match self.effects_unavailable.lock() {
            Ok(mut unavailable) => *unavailable = true,
            Err(poisoned) => *poisoned.into_inner() = true,
        }
    }

    /// Attach host-owned persistence without creating a reference cycle.
    pub fn set_tool_recovery_store(
        &self,
        store: Weak<dyn ToolRecoveryStore>,
    ) -> claw_api::Result<()> {
        let mut configured = self.recovery_store.lock().map_err(|_| {
            ClawError::ResourceLimit("tool recovery store state unavailable".to_string())
        })?;
        *configured = Some(store);
        Ok(())
    }

    /// Restore one stored isolation state before admitting requests.
    pub fn restore_tool_recovery(
        &self,
        checkpoint: &ToolRecoveryCheckpoint,
    ) -> claw_api::Result<()> {
        let health = self.tool_health.get(&checkpoint.tool_name).ok_or_else(|| {
            ClawError::ResourceLimit("unknown tool in recovery checkpoint".to_string())
        })?;
        if checkpoint.isolated {
            health.isolate();
            health.isolation_persisted.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Isolate a tool found in an unfinished durable action until its state is saved.
    pub fn restore_unfinished_tool(&self, name: &str) -> claw_api::Result<()> {
        let health = self.tool_health.get(name).ok_or_else(|| {
            ClawError::ResourceLimit("unknown tool in unfinished action".to_string())
        })?;
        health.isolate();
        Ok(())
    }

    async fn persist_tool_recovery(&self, name: &str, isolated: bool) -> claw_api::Result<()> {
        let store = self
            .recovery_store
            .lock()
            .map_err(|_| {
                ClawError::ResourceLimit("tool recovery store state unavailable".to_string())
            })?
            .as_ref()
            .map(|store| {
                store.upgrade().ok_or_else(|| {
                    ClawError::ResourceLimit("tool recovery store unavailable".to_string())
                })
            })
            .transpose()?;
        if let Some(store) = store {
            store
                .save_tool_recovery(&ToolRecoveryCheckpoint {
                    tool_name: name.to_string(),
                    isolated,
                })
                .await?;
        }
        Ok(())
    }

    async fn persist_tool_isolation(
        &self,
        name: &str,
        budget: &TaskBudget,
    ) -> claw_api::Result<()> {
        let health = self
            .tool_health
            .get(name)
            .cloned()
            .ok_or_else(|| ClawError::Tool(format!("tool '{name}' not found")))?;
        if health.isolation_persisted.load(Ordering::Acquire) {
            return Ok(());
        }
        let remaining = budget.remaining(BudgetPhase::Recovery);
        if remaining.is_zero() {
            return Err(ClawError::ResourceLimit(
                "isolation persistence budget expired".to_string(),
            ));
        }
        let permit = Arc::clone(&self.recovery_query_slots)
            .try_acquire_owned()
            .map_err(|_| ClawError::ResourceLimit("isolation persistence is busy".to_string()))?;
        let work = budget
            .try_begin_work(BudgetPhase::Recovery)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        let mut waiting = RetainOnDrop {
            work: Some(work.clone()),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let kernel = self.clone();
        let name = name.to_string();
        let worker_health = Arc::clone(&health);
        let worker = tokio::spawn(async move {
            let _permit = permit;
            let _work = work;
            kernel.persist_tool_recovery(&name, true).await?;
            worker_health
                .isolation_persisted
                .store(true, Ordering::Release);
            Ok::<(), ClawError>(())
        });
        match tokio::time::timeout(remaining, worker).await {
            Ok(Ok(result)) => {
                waiting.completed();
                result
            }
            Ok(Err(error)) => {
                waiting.completed();
                Err(ClawError::Execution(format!(
                    "isolation persistence worker failed: {error}"
                )))
            }
            Err(_) => {
                waiting.retained();
                Err(ClawError::Timeout(
                    "isolation persistence timed out".to_string(),
                ))
            }
        }
    }

    pub(crate) fn tool_isolation_persisted(&self, name: &str) -> bool {
        self.tool_health.get(name).is_none_or(|health| {
            !health.isolated.load(Ordering::Acquire)
                || health.isolation_persisted.load(Ordering::Acquire)
        })
    }

    pub(crate) async fn ensure_admission(
        &self,
        budget: &TaskBudget,
        phase: BudgetPhase,
    ) -> claw_api::Result<Option<Arc<crate::budget::ActivePermit>>> {
        if budget.has_work_lifetime() {
            return Ok(None);
        }
        let waiting = self.admission.try_enter()?;
        let remaining = budget.remaining(phase);
        if remaining.is_zero() {
            return Err(ClawError::ResourceLimit(
                "task budget expired before admission".to_string(),
            ));
        }
        let active = wait_for_permit(budget, phase, waiting.start())
            .await
            .ok_or_else(|| {
                ClawError::ResourceLimit(
                    "task budget expired or cancelled while waiting for admission".to_string(),
                )
            })??;
        let active = Arc::new(active);
        budget
            .attach_work_lifetime(Arc::clone(&active) as Arc<dyn Send + Sync>)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        Ok(Some(active))
    }

    /// Subscribe to execution events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ExecutionEvent> {
        self.events.subscribe()
    }

    /// Evaluate an invocation before prompting the user or dispatching it.
    #[must_use]
    pub fn policy_decision(
        &self,
        tool_name: &str,
        arguments: &serde_json::Value,
    ) -> PolicyDecision {
        if !self.accepting.load(Ordering::SeqCst) {
            return PolicyDecision::Deny {
                reason: "execution kernel is shutting down".to_string(),
            };
        }
        self.registry.get(tool_name).map_or_else(
            || PolicyDecision::Deny {
                reason: format!("tool '{tool_name}' not found"),
            },
            |tool| self.policy.evaluate(tool.as_ref(), arguments),
        )
    }

    fn emit(&self, event: ExecutionEvent) {
        let _ = self.events.send(event);
    }

    /// Get registered tool names.
    #[must_use]
    pub fn tool_names(&self) -> Vec<String> {
        self.registry.names()
    }

    /// Look up a registered tool by name.
    #[must_use]
    pub fn get_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.registry.get(name)
    }

    pub(crate) fn tool_registration_source(&self, name: &str) -> Option<&str> {
        self.registry.registration_source(name)
    }

    /// Resolve the concrete recovery semantics for one invocation from the
    /// host-owned registry.  This is intentionally runtime-only metadata; it
    /// never exposes tool arguments or execution output to presentation layers.
    #[must_use]
    pub(crate) fn tool_semantics_for(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> claw_api::ToolSemantics {
        self.registry
            .get(name)
            .map_or_else(claw_api::ToolSemantics::default, |tool| {
                tool.semantics_for(arguments)
            })
    }

    pub(crate) fn recovery_snapshot_for(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Option<crate::graph::ToolRecoverySnapshot> {
        self.registry
            .get(name)
            .map(|tool| crate::graph::ToolRecoverySnapshot {
                physical_resource: self.tool_resources.get(name).cloned(),
                safety_action: tool.semantics_for(arguments).safety_action,
                capabilities: tool.recovery_capabilities_for(arguments),
                prepared_at: Utc::now(),
            })
    }

    /// Restore isolation from a durable action before accepting physical work.
    ///
    /// A legacy action without a trusted snapshot blocks all physical resources.
    /// Unknown or conflicting resource identities also fail closed.
    pub fn restore_resource_quarantine(
        &self,
        run_id: &str,
        request: &ExecutionRequest,
        snapshot: Option<&crate::graph::ToolRecoverySnapshot>,
    ) -> claw_api::Result<()> {
        let Some(snapshot) = snapshot else {
            self.physical_unavailable.store(true, Ordering::Release);
            if !self.tool_resources.contains_key(&request.action.name)
                && self.registry.get(&request.action.name).is_some_and(|tool| {
                    let semantics = tool.semantics_for(&request.action.arguments);
                    semantics.external_side_effect
                        && !semantics.read_only
                        && !semantics.safety_action
                })
            {
                let health = self.tool_health.get(&request.action.name).ok_or_else(|| {
                    ClawError::ResourceLimit("unknown tool in recovery record".to_string())
                })?;
                let identity = self.registry.execution_context(request, Some(run_id));
                let mut unresolved = health.unresolved_effect.lock().map_err(|_| {
                    ClawError::ResourceLimit("tool resource state unavailable".to_string())
                })?;
                if unresolved
                    .as_ref()
                    .is_some_and(|previous| previous != &identity)
                {
                    return Err(ClawError::ResourceLimit(
                        "conflicting tool recovery records".to_string(),
                    ));
                }
                *unresolved = Some(identity);
            }
            return Ok(());
        };
        if self.tool_resources.get(&request.action.name) != snapshot.physical_resource.as_ref() {
            self.physical_unavailable.store(true, Ordering::Release);
            return Err(ClawError::ResourceLimit(
                "physical resource registration changed".to_string(),
            ));
        }
        let Some(resource_id) = &snapshot.physical_resource else {
            if self.registry.get(&request.action.name).is_some_and(|tool| {
                let semantics = tool.semantics_for(&request.action.arguments);
                semantics.external_side_effect && !semantics.read_only && !semantics.safety_action
            }) {
                let health = self.tool_health.get(&request.action.name).ok_or_else(|| {
                    ClawError::ResourceLimit("unknown tool in recovery record".to_string())
                })?;
                let identity = self.registry.execution_context(request, Some(run_id));
                let mut unresolved = health.unresolved_effect.lock().map_err(|_| {
                    ClawError::ResourceLimit("tool resource state unavailable".to_string())
                })?;
                if unresolved
                    .as_ref()
                    .is_some_and(|previous| previous != &identity)
                {
                    return Err(ClawError::ResourceLimit(
                        "conflicting tool recovery records".to_string(),
                    ));
                }
                *unresolved = Some(identity);
            }
            return Ok(());
        };
        let Some(resource) = self.physical_resources.get(resource_id) else {
            self.physical_unavailable.store(true, Ordering::Release);
            return Err(ClawError::ResourceLimit(
                "unknown physical resource in recovery record".to_string(),
            ));
        };
        let identity = self.registry.execution_context(request, Some(run_id));
        let mut unresolved = resource
            .unresolved_for(snapshot.safety_action)
            .lock()
            .map_err(|_| {
                self.physical_unavailable.store(true, Ordering::Release);
                ClawError::ResourceLimit("physical resource state unavailable".to_string())
            })?;
        if unresolved
            .as_ref()
            .is_some_and(|previous| previous != &identity)
        {
            self.physical_unavailable.store(true, Ordering::Release);
            return Err(ClawError::ResourceLimit(
                "conflicting physical recovery records".to_string(),
            ));
        }
        *unresolved = Some(identity);
        Ok(())
    }

    pub(crate) fn release_reconciled_resource(
        &self,
        run_id: &str,
        request: &ExecutionRequest,
        snapshot: &crate::graph::ToolRecoverySnapshot,
    ) -> claw_api::Result<()> {
        self.release_resource(request, Some(run_id), snapshot)
    }

    fn release_resource(
        &self,
        request: &ExecutionRequest,
        run_id: Option<&str>,
        snapshot: &crate::graph::ToolRecoverySnapshot,
    ) -> claw_api::Result<()> {
        let Some(resource_id) = &snapshot.physical_resource else {
            let Some(health) = self.tool_health.get(&request.action.name) else {
                return Err(ClawError::ResourceLimit(
                    "unknown tool in recovery record".to_string(),
                ));
            };
            let identity = self.registry.execution_context(request, run_id);
            let mut unresolved = health.unresolved_effect.lock().map_err(|_| {
                ClawError::ResourceLimit("tool resource state unavailable".to_string())
            })?;
            if unresolved.as_ref() != Some(&identity) {
                return Err(ClawError::ResourceLimit(
                    "tool recovery identity mismatch".to_string(),
                ));
            }
            *unresolved = None;
            return Ok(());
        };
        let resource = self.physical_resources.get(resource_id).ok_or_else(|| {
            ClawError::ResourceLimit("unknown physical resource in recovery record".to_string())
        })?;
        let identity = self.registry.execution_context(request, run_id);
        let mut unresolved = resource
            .unresolved_for(snapshot.safety_action)
            .lock()
            .map_err(|_| {
                ClawError::ResourceLimit("physical resource state unavailable".to_string())
            })?;
        if unresolved.as_ref() != Some(&identity) {
            return Err(ClawError::ResourceLimit(
                "physical recovery identity mismatch".to_string(),
            ));
        }
        *unresolved = None;
        Ok(())
    }

    pub(crate) fn charge_recovery_query(&self, budget: &TaskBudget) -> claw_api::Result<()> {
        budget
            .charge_tool(BudgetPhase::Recovery)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))
    }

    pub(crate) fn can_query_original_action(
        &self,
        request: &ExecutionRequest,
        snapshot: &crate::graph::ToolRecoverySnapshot,
    ) -> bool {
        let Some(tool) = self.registry.get(&request.action.name) else {
            return false;
        };
        let current = tool.recovery_capabilities_for(&request.action.arguments);
        let Some(window) = snapshot.capabilities.query.as_ref() else {
            return false;
        };
        let age = Utc::now()
            .signed_duration_since(snapshot.prepared_at)
            .num_milliseconds();
        !window.scope.trim().is_empty()
            && window.retention_ms > 0
            && age >= 0
            && u64::try_from(age).unwrap_or(u64::MAX) <= window.retention_ms
            && snapshot.capabilities.query_independent
            && current.query_independent
            && current.query.as_ref() == Some(window)
            && matches!(
                snapshot.capabilities.local_work,
                ToolLocalWorkLifetime::FutureOwnsWork
            )
            && matches!(current.local_work, ToolLocalWorkLifetime::FutureOwnsWork)
            && self.tool_resources.get(&request.action.name) == snapshot.physical_resource.as_ref()
    }

    pub(crate) async fn query_original_action(
        &self,
        run_id: &str,
        request: &ExecutionRequest,
        snapshot: &crate::graph::ToolRecoverySnapshot,
        budget: &TaskBudget,
    ) -> claw_api::Result<ToolActionQuery> {
        let Some(tool) = self.registry.get(&request.action.name) else {
            return Ok(ToolActionQuery::Unknown);
        };
        if !self.can_query_original_action(request, snapshot) {
            return Ok(ToolActionQuery::Unknown);
        }
        let remaining = budget.remaining(BudgetPhase::Recovery);
        if remaining.is_zero() {
            return Err(ClawError::ResourceLimit(
                "recovery budget expired".to_string(),
            ));
        }
        let permit = Arc::clone(&self.recovery_query_slots)
            .try_acquire_owned()
            .map_err(|_| ClawError::ResourceLimit("recovery query busy".to_string()))?;
        let identity = self.registry.execution_context(request, Some(run_id));
        let worker_identity = identity.clone();
        let work = budget
            .try_begin_work(BudgetPhase::Recovery)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        let mut waiting = RetainOnDrop {
            work: Some(work.clone()),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let worker = tokio::spawn(async move {
            let _permit = permit;
            let _work = work;
            tool.query_action(&worker_identity).await
        });
        match tokio::time::timeout(remaining, worker).await {
            Ok(Ok(result)) => {
                waiting.completed();
                match result? {
                    ToolActionQuery::Pending { identity: found } if found == identity => {
                        Ok(ToolActionQuery::Pending { identity: found })
                    }
                    ToolActionQuery::Finished {
                        identity: found,
                        output,
                    } if found == identity => Ok(ToolActionQuery::Finished {
                        identity: found,
                        output,
                    }),
                    _ => Ok(ToolActionQuery::Unknown),
                }
            }
            Ok(Err(error)) => {
                waiting.completed();
                Err(ClawError::Execution(format!(
                    "recovery query worker failed: {error}"
                )))
            }
            Err(_) => {
                waiting.retained();
                Err(ClawError::Timeout(
                    "recovery query timed out; work may still run".to_string(),
                ))
            }
        }
    }

    /// Return counters observed by the kernel's real execution and probe paths.
    #[must_use]
    pub fn recovery_status(&self) -> ToolRecoveryStatus {
        let mut status = ToolRecoveryStatus {
            physical_unavailable: self.physical_unavailable.load(Ordering::Acquire),
            effects_unavailable: self.effects_unavailable.lock().map_or(true, |value| *value),
            ..ToolRecoveryStatus::default()
        };
        for health in self.tool_health.values() {
            status.isolated_tools += usize::from(health.isolated.load(Ordering::Acquire));
            if health.effect_slot.available_permits() > 0
                && health
                    .unresolved_effect
                    .lock()
                    .map_or(true, |value| value.is_some())
            {
                status.isolated_effect_tools += 1;
            }
            status.probes = status
                .probes
                .saturating_add(health.probes.load(Ordering::Acquire));
            status.failures = status
                .failures
                .saturating_add(health.failures.load(Ordering::Acquire));
            status.timeouts = status
                .timeouts
                .saturating_add(health.timeouts.load(Ordering::Acquire));
            status.restored = status
                .restored
                .saturating_add(health.restored.load(Ordering::Acquire));
        }
        for resource in self.physical_resources.values() {
            if resource
                .unresolved
                .lock()
                .map_or(true, |value| value.is_some())
                || resource
                    .unresolved_safety
                    .lock()
                    .map_or(true, |value| value.is_some())
            {
                status.isolated_physical_resources += 1;
            }
        }
        status
    }

    /// Probe one isolated tool without changing any physical action state.
    ///
    /// Returns true only after observed successful probes cover 60 seconds.
    pub async fn probe_tool(&self, name: &str, budget: TaskBudget) -> claw_api::Result<bool> {
        let health = self
            .tool_health
            .get(name)
            .cloned()
            .ok_or_else(|| ClawError::Tool(format!("tool '{name}' not found")))?;
        if !health.isolated.load(Ordering::Acquire) {
            return Ok(true);
        }
        let tool = self
            .registry
            .get(name)
            .ok_or_else(|| ClawError::Tool(format!("tool '{name}' not found")))?;
        if !tool.health_probe_supported() || health.active.load(Ordering::Acquire) != 0 {
            return Err(ClawError::ResourceLimit(
                "tool probe is unavailable while work is active".to_string(),
            ));
        }
        self.persist_tool_isolation(name, &budget).await?;
        self.charge_recovery_query(&budget)?;
        let remaining = budget
            .remaining(BudgetPhase::Recovery)
            .min(Duration::from_millis(tool.limits().timeout_ms));
        if remaining.is_zero() {
            return Err(ClawError::ResourceLimit("probe budget expired".to_string()));
        }
        let permit = Arc::clone(&self.recovery_query_slots)
            .try_acquire_owned()
            .map_err(|_| ClawError::ResourceLimit("recovery probe busy".to_string()))?;
        let work = budget
            .try_begin_work(BudgetPhase::Recovery)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        let mut waiting = RetainOnDrop {
            work: Some(work.clone()),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let worker_health = Arc::clone(&health);
        let worker = tokio::spawn(async move {
            let _permit = permit;
            let _work = work;
            worker_health.probes.fetch_add(1, Ordering::AcqRel);
            let result = tool.probe_health().await;
            if result.is_err() {
                worker_health.failures.fetch_add(1, Ordering::AcqRel);
                worker_health.isolate();
            }
            result
        });
        match tokio::time::timeout(remaining, worker).await {
            Ok(Ok(Ok(()))) => {
                waiting.completed();
                health.probe_succeeded(Instant::now());
                Ok(!health.isolated.load(Ordering::Acquire))
            }
            Ok(Ok(Err(error))) => {
                waiting.completed();
                Err(error)
            }
            Ok(Err(error)) => {
                waiting.completed();
                health.isolate();
                Err(ClawError::Execution(format!(
                    "probe worker failed: {error}"
                )))
            }
            Err(_) => {
                waiting.retained();
                health.timeouts.fetch_add(1, Ordering::AcqRel);
                health.isolate();
                Err(ClawError::Timeout(
                    "tool probe timed out; work may still run".to_string(),
                ))
            }
        }
    }

    /// Probe isolated tools from the fixed catalog within a bounded budget.
    pub async fn recovery_tick(&self, budget: TaskBudget) -> ToolRecoveryStatus {
        let mut names: Vec<_> = self.tool_health.keys().cloned().collect();
        names.sort();
        for name in names {
            if budget.remaining(BudgetPhase::Recovery).is_zero() {
                break;
            }
            if self
                .tool_health
                .get(&name)
                .is_some_and(|health| health.isolated.load(Ordering::Acquire))
            {
                let _ = self.probe_tool(&name, budget.clone()).await;
            }
        }
        self.recovery_status()
    }

    /// Get registered tool metadata for UI/CLI presentation.
    #[must_use]
    pub fn tool_catalog(&self) -> Vec<claw_tools::ToolDescriptor> {
        self.registry.descriptors()
    }

    /// Return the provider-facing definitions for every tool in this kernel.
    ///
    /// Keeping this projection on the kernel prevents an agent from advertising
    /// a different tool set than the policy/audit registry it actually dispatches.
    #[must_use]
    pub fn tool_definitions(&self) -> Vec<claw_api::ToolDefinition> {
        self.registry
            .descriptors()
            .into_iter()
            .map(|descriptor| claw_api::ToolDefinition {
                tool_type: "function".to_string(),
                function: claw_api::FunctionDefinition {
                    name: descriptor.name,
                    description: descriptor.description,
                    parameters: descriptor.parameters,
                },
            })
            .collect()
    }

    /// Dispatch one execution request without elevated confirmation.
    ///
    /// Callers that receive `PolicyDecision::Confirm` must complete their
    /// trusted presentation-layer confirmation before using
    /// [`Self::dispatch_confirmed`].
    pub async fn dispatch(&self, request: ExecutionRequest) -> ExecutionResult {
        match TaskBudget::new(ResourceLimits::default(), Instant::now()) {
            Ok(budget) => self.dispatch_with_budget(request, budget).await,
            Err(error) => ExecutionResult::denied(
                request.trace_id,
                request.action.id,
                request.action.name,
                error.to_string(),
            ),
        }
    }

    /// Dispatch using the trusted parent task's shared budget.
    pub async fn dispatch_with_budget(
        &self,
        request: ExecutionRequest,
        budget: TaskBudget,
    ) -> ExecutionResult {
        let safety = self
            .tool_semantics_for(&request.action.name, &request.action.arguments)
            .safety_action;
        let _admission = if safety {
            None
        } else {
            match self.ensure_admission(&budget, BudgetPhase::Ordinary).await {
                Ok(admission) => admission,
                Err(error) => {
                    return ExecutionResult::denied(
                        request.trace_id,
                        request.action.id,
                        request.action.name,
                        error.to_string(),
                    );
                }
            }
        };
        self.dispatch_inner(request, false, None, budget, None)
            .await
    }

    /// Dispatch one request after a trusted presentation layer confirmed it.
    ///
    /// The policy is always re-evaluated immediately before execution.
    pub async fn dispatch_confirmed(&self, request: ExecutionRequest) -> ExecutionResult {
        match TaskBudget::new(ResourceLimits::default(), Instant::now()) {
            Ok(budget) => self.dispatch_confirmed_with_budget(request, budget).await,
            Err(error) => ExecutionResult::denied(
                request.trace_id,
                request.action.id,
                request.action.name,
                error.to_string(),
            ),
        }
    }

    /// Dispatch a confirmed action within the trusted parent budget.
    pub async fn dispatch_confirmed_with_budget(
        &self,
        request: ExecutionRequest,
        budget: TaskBudget,
    ) -> ExecutionResult {
        let safety = self
            .tool_semantics_for(&request.action.name, &request.action.arguments)
            .safety_action;
        let _admission = if safety {
            None
        } else {
            match self.ensure_admission(&budget, BudgetPhase::Ordinary).await {
                Ok(admission) => admission,
                Err(error) => {
                    return ExecutionResult::denied(
                        request.trace_id,
                        request.action.id,
                        request.action.name,
                        error.to_string(),
                    );
                }
            }
        };
        self.dispatch_inner(request, true, None, budget, None).await
    }

    /// Acquire permits using argument-sensitive recovery semantics.  This is
    /// used by direct/compat dispatch and by GraphRunner, where a single
    /// registered tool (such as `robot_control`) can expose both normal and
    /// safety actions. Action execution must use this method so a safety action
    /// cannot be routed through the ordinary lane.
    #[cfg(test)]
    pub(crate) async fn acquire_tool_permit_for(
        &self,
        tool_name: &str,
        arguments: &serde_json::Value,
        budget: &TaskBudget,
    ) -> claw_api::Result<ToolPermit> {
        self.acquire_selected_tool_permit(
            self.registry.registered_tool(tool_name)?,
            arguments,
            budget,
        )
        .await
    }

    pub(crate) async fn acquire_selected_tool_permit(
        &self,
        prepared: claw_tools::PreparedTool,
        arguments: &serde_json::Value,
        budget: &TaskBudget,
    ) -> claw_api::Result<ToolPermit> {
        let name = prepared.tool().name().to_string();
        let tool_name = name.as_str();
        let tool = prepared.tool();
        let semantics = tool.semantics_for(arguments);
        let safety_action = semantics.safety_action;
        if safety_action && self.registry.registration_source(tool_name) != Some("builtin") {
            return Err(ClawError::PermissionDenied(
                "untrusted tool cannot claim the reserved safety lane".into(),
            ));
        }
        if budget.is_read_only() && (!semantics.read_only || semantics.external_side_effect) {
            return Err(ClawError::ResourceLimit(
                "read-only task budget forbids side effects".to_string(),
            ));
        }
        if !safety_action
            && (!semantics.read_only || semantics.external_side_effect)
            && self.effects_unavailable.lock().map_or(true, |value| *value)
        {
            return Err(ClawError::ResourceLimit(
                "side effects are globally isolated".to_string(),
            ));
        }
        if !safety_action
            && self
                .tool_health
                .get(tool_name)
                .is_some_and(|health| health.isolated.load(Ordering::Acquire))
        {
            return Err(ClawError::ResourceLimit(
                "tool capability is isolated".to_string(),
            ));
        }
        if semantics.external_side_effect
            && !semantics.read_only
            && matches!(
                tool.recovery_capabilities_for(arguments).local_work,
                ToolLocalWorkLifetime::Unknown
            )
        {
            return Err(ClawError::ResourceLimit(
                "tool local work lifetime is unknown".to_string(),
            ));
        }
        let physical = self
            .tool_resources
            .get(tool_name)
            .and_then(|id| self.physical_resources.get(id))
            .cloned()
            .filter(|_| !semantics.read_only || semantics.external_side_effect);
        if matches!(tool.policy_hint(), ToolPolicyHint::Device)
            && semantics.external_side_effect
            && !semantics.read_only
            && physical.is_none()
        {
            return Err(ClawError::ResourceLimit(
                "device action has no trusted physical resource identity".to_string(),
            ));
        }
        if physical.is_some() && !safety_action && self.physical_unavailable.load(Ordering::Acquire)
        {
            return Err(ClawError::ResourceLimit(
                "physical resources are isolated".to_string(),
            ));
        }
        let global_slots = if safety_action {
            Arc::clone(&self.safety_action_slots)
        } else {
            Arc::clone(&self.tool_global_slots)
        };
        let per_tool = if safety_action {
            // `entry().or_insert_with()` writes the lane back, so every safety
            // invocation of this tool shares one semaphore. A `get()`-then-build
            // fallback handed each concurrent caller its own
            // `SAFETY_ACTION_LANE_CAPACITY` permits and silently disabled the cap.
            self.safety_tool_slots
                .entry(tool_name.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)))
                .clone()
        } else {
            self.tool_slots
                .entry((
                    tool_name.to_string(),
                    semantics.read_only && !semantics.external_side_effect,
                ))
                .or_insert_with(|| Arc::new(Semaphore::new(tool.limits().max_concurrency.max(1))))
                .clone()
        };
        let effect_health = if semantics.external_side_effect
            && !semantics.read_only
            && !safety_action
            && physical.is_none()
        {
            Some(self.tool_health.get(tool_name).cloned().ok_or_else(|| {
                ClawError::ResourceLimit("tool resource state unavailable".to_string())
            })?)
        } else {
            None
        };
        let (global, tool_permit, physical_permit, effect_permit) = if let Some(resource) =
            &physical
        {
            if (!safety_action
                && resource
                    .unresolved_safety
                    .lock()
                    .map_err(|_| {
                        ClawError::ResourceLimit("physical resource state unavailable".to_string())
                    })?
                    .is_some())
                || resource
                    .unresolved_for(safety_action)
                    .lock()
                    .map_err(|_| {
                        ClawError::ResourceLimit("physical resource state unavailable".to_string())
                    })?
                    .is_some()
            {
                return Err(ClawError::ResourceLimit(
                    "physical resource is isolated".to_string(),
                ));
            }
            let global = global_slots
                .try_acquire_owned()
                .map_err(|_| ClawError::ResourceLimit("tool concurrency busy".to_string()))?;
            let per_tool = per_tool
                .try_acquire_owned()
                .map_err(|_| ClawError::ResourceLimit("tool concurrency busy".to_string()))?;
            let slot = if safety_action {
                &resource.safety_slot
            } else {
                &resource.slot
            };
            let physical = Arc::clone(slot)
                .try_acquire_owned()
                .map_err(|_| ClawError::ResourceLimit("physical resource busy".to_string()))?;
            (Some(global), per_tool, Some(physical), None)
        } else if safety_action {
            let _waiting = Arc::clone(&self.safety_wait_slots)
                .try_acquire_owned()
                .map_err(|_| {
                    ClawError::ResourceLimit("safety waiting capacity exhausted".to_string())
                })?;
            let remaining = budget.remaining(BudgetPhase::Recovery);
            if remaining.is_zero() {
                return Err(ClawError::ResourceLimit(
                    "task budget expired while waiting for safety action".to_string(),
                ));
            }
            let (global, per_tool) = tokio::time::timeout(remaining, async {
                let global = global_slots.acquire_owned().await.map_err(|_| {
                    ClawError::ResourceLimit("safety action gate closed".to_string())
                })?;
                let per_tool = per_tool.acquire_owned().await.map_err(|_| {
                    ClawError::ResourceLimit("safety action gate closed".to_string())
                })?;
                Ok::<_, ClawError>((global, per_tool))
            })
            .await
            .map_err(|_| {
                ClawError::ResourceLimit(
                    "task budget expired while waiting for safety action".to_string(),
                )
            })??;
            (Some(global), per_tool, None, None)
        } else if tool_name == crate::skill_run::SKILL_RUN_TOOL
            && self.registry.registration_source(tool_name) == Some("builtin")
        {
            // The bounded dispatcher must leave the global slot for its child tool.
            let per_tool = wait_for_permit(budget, BudgetPhase::Ordinary, per_tool.acquire_owned())
                .await
                .ok_or_else(|| {
                    ClawError::ResourceLimit(
                        "task budget expired or cancelled waiting for skill dispatcher".into(),
                    )
                })?
                .map_err(|_| ClawError::ResourceLimit("skill dispatcher gate closed".into()))?;
            (None, per_tool, None, None)
        } else {
            let _waiting = Arc::clone(&self.tool_wait_slots)
                .try_acquire_owned()
                .map_err(|_| {
                    ClawError::ResourceLimit("tool waiting capacity exhausted".to_string())
                })?;
            let (global, per_tool, effect) =
                wait_for_permit(budget, BudgetPhase::Ordinary, async {
                    let global = global_slots.acquire_owned().await.map_err(|_| {
                        ClawError::ResourceLimit("tool concurrency gate closed".to_string())
                    })?;
                    let per_tool = per_tool.acquire_owned().await.map_err(|_| {
                        ClawError::ResourceLimit("tool concurrency gate closed".to_string())
                    })?;
                    let effect = if let Some(health) = &effect_health {
                        Some(
                            Arc::clone(&health.effect_slot)
                                .acquire_owned()
                                .await
                                .map_err(|_| {
                                    ClawError::ResourceLimit(
                                        "tool resource gate closed".to_string(),
                                    )
                                })?,
                        )
                    } else {
                        None
                    };
                    Ok::<_, ClawError>((global, per_tool, effect))
                })
                .await
                .ok_or_else(|| {
                    ClawError::ResourceLimit(
                        "task budget expired or cancelled while waiting for tool".to_string(),
                    )
                })??;
            (Some(global), per_tool, None, effect)
        };
        if let Some(health) = &effect_health
            && health
                .unresolved_effect
                .lock()
                .map_or(true, |state| state.is_some())
        {
            return Err(ClawError::ResourceLimit(
                "tool resource is isolated".to_string(),
            ));
        }
        if !safety_action
            && self
                .tool_health
                .get(tool_name)
                .is_some_and(|health| health.isolated.load(Ordering::Acquire))
        {
            return Err(ClawError::ResourceLimit(
                "tool capability is isolated".to_string(),
            ));
        }
        if let Some(resource) = &physical
            && ((!safety_action && self.physical_unavailable.load(Ordering::Acquire))
                || resource
                    .unresolved_for(safety_action)
                    .lock()
                    .map_err(|_| {
                        ClawError::ResourceLimit("physical resource state unavailable".to_string())
                    })?
                    .is_some())
        {
            return Err(ClawError::ResourceLimit(
                "physical resource is isolated".to_string(),
            ));
        }
        let phase = if safety_action {
            BudgetPhase::Recovery
        } else {
            BudgetPhase::Ordinary
        };
        budget
            .charge_tool(phase)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        let active = self
            .tool_health
            .get(tool_name)
            .cloned()
            .map(ActiveToolWork::new);
        let effectful = semantics.external_side_effect
            && !semantics.read_only
            && (physical.is_some() || !safety_action);
        Ok(ToolPermit {
            prepared,
            _global: global,
            _per_tool: tool_permit,
            _physical: physical_permit,
            _effect: effect_permit,
            physical,
            health: self.tool_health.get(tool_name).cloned(),
            effectful,
            safety_action,
            _active: active,
            expected_recovery: None,
        })
    }

    pub(crate) fn recovery_snapshot_matches(
        &self,
        name: &str,
        arguments: &serde_json::Value,
        snapshot: &crate::graph::ToolRecoverySnapshot,
    ) -> bool {
        self.registry.get(name).is_some_and(|tool| {
            self.tool_resources.get(name) == snapshot.physical_resource.as_ref()
                && tool.recovery_capabilities_for(arguments) == snapshot.capabilities
                && tool.semantics_for(arguments).safety_action == snapshot.safety_action
        })
    }

    pub(crate) async fn dispatch_with_permit(
        &self,
        request: ExecutionRequest,
        confirmed: bool,
        permit: ToolPermit,
        budget: TaskBudget,
        graph: (Arc<crate::graph::RunCancellation>, String),
    ) -> ExecutionResult {
        self.dispatch_inner(request, confirmed, Some(permit), budget, Some(graph))
            .await
    }

    /// Stop admitting work and wait until every admitted dispatch has finished.
    ///
    /// The closed state is permanent. Releasing the write guard is safe because
    /// dispatch re-checks `accepting` after it acquires its read guard.
    pub async fn close_and_drain(&self) {
        self.accepting.store(false, Ordering::SeqCst);
        let _drained = self.dispatch_gate.write().await;
    }

    #[must_use]
    pub fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::SeqCst)
    }

    /// Record that a trusted presentation layer rejected a pending confirmation.
    ///
    /// # Errors
    ///
    /// Returns an error when the rejection cannot be added to the durable audit chain.
    pub fn confirmation_rejected(
        &self,
        request: &ExecutionRequest,
        reason: impl Into<String>,
    ) -> claw_api::Result<()> {
        let reason = reason.into();
        self.registry
            .audit_confirmation_rejected(request, reason.as_str())?;
        self.emit(ExecutionEvent::ConfirmationRejected {
            trace_id: request.trace_id.clone(),
            action_id: request.action.id.clone(),
            tool_name: request.action.name.clone(),
            reason: reason.clone(),
            at: Utc::now(),
        });
        Ok(())
    }

    /// Record that an operator cancelled a run that was not awaiting a
    /// confirmation.
    ///
    /// # Errors
    ///
    /// Returns an error when the cancellation cannot be added to the durable
    /// audit chain.
    pub fn run_cancelled(
        &self,
        request: &ExecutionRequest,
        reason: impl Into<String>,
    ) -> claw_api::Result<()> {
        let reason = reason.into();
        self.registry.audit_run_cancelled(request, reason.as_str())
    }

    /// Shared execution path after the caller's confirmation state is known.
    #[allow(clippy::too_many_lines)]
    async fn dispatch_inner(
        &self,
        request: ExecutionRequest,
        confirmed: bool,
        permit: Option<ToolPermit>,
        budget: TaskBudget,
        graph: Option<(Arc<crate::graph::RunCancellation>, String)>,
    ) -> ExecutionResult {
        let (cancellation, run_id) = match graph {
            Some((cancellation, run_id)) => (Some(cancellation), Some(run_id)),
            None => (None, None),
        };
        let dispatch_guard = Arc::clone(&self.dispatch_gate).read_owned().await;
        // Ensure session exists and evict LRU sessions in a single lock acquisition.
        self.ensure_session_and_evict(&request).await;
        self.dispatch_count.fetch_add(1, Ordering::Relaxed);
        let prepared = match permit.as_ref().map(|permit| permit.prepared.clone()) {
            Some(prepared) => prepared,
            None => match self.registry.registered_tool(&request.action.name) {
                Ok(prepared) => prepared,
                Err(error) => {
                    return ExecutionResult::denied(
                        request.trace_id,
                        request.action.id,
                        request.action.name,
                        error.to_string(),
                    );
                }
            },
        };
        let decision = if self.accepting.load(Ordering::SeqCst) {
            if request.action.name == crate::skill_run::SKILL_RUN_TOOL
                && run_id.is_none()
                && self.registry.registration_source(&request.action.name) == Some("builtin")
            {
                PolicyDecision::Deny {
                    reason: "skill dispatch requires its original durable facade context".into(),
                }
            } else {
                self.selected_policy_decision(&prepared, &request.action.arguments)
            }
        } else {
            PolicyDecision::Deny {
                reason: "execution kernel is shutting down".to_string(),
            }
        };

        // Extract identifiers before the request is moved into the registry.
        let trace_id = request.trace_id.clone();
        let action_id = request.action.id.clone();

        if decision.is_allowed()
            || (confirmed && matches!(&decision, PolicyDecision::Confirm { .. }))
        {
            if confirmed && matches!(&decision, PolicyDecision::Confirm { .. }) {
                self.emit(ExecutionEvent::ConfirmationApproved {
                    trace_id: trace_id.clone(),
                    action_id: action_id.clone(),
                    tool_name: request.action.name.clone(),
                    at: Utc::now(),
                });
            }
            self.emit(ExecutionEvent::Authorized {
                trace_id: trace_id.clone(),
                action_id: action_id.clone(),
                decision: decision.clone(),
                at: Utc::now(),
            });

            let semantics = prepared.tool().semantics_for(&request.action.arguments);
            let health = self.tool_health.get(&request.action.name).cloned();
            if permit.is_none()
                && self.tool_resources.contains_key(&request.action.name)
                && semantics.external_side_effect
                && !semantics.read_only
            {
                return ExecutionResult::denied(
                    trace_id,
                    action_id,
                    request.action.name,
                    "physical side effects require durable GraphRunner dispatch",
                );
            }
            let permit = match permit {
                Some(permit) => permit,
                None => match self
                    .acquire_selected_tool_permit(
                        prepared.clone(),
                        &request.action.arguments,
                        &budget,
                    )
                    .await
                {
                    Ok(permit) => permit,
                    Err(error) => {
                        self.emit(ExecutionEvent::Failed {
                            trace_id: trace_id.clone(),
                            action_id: action_id.clone(),
                            error: error.to_string(),
                            at: Utc::now(),
                        });
                        return ExecutionResult {
                            trace_id,
                            action_id,
                            tool_name: request.action.name,
                            state: ExecutionState::Failed,
                            decision,
                            output: claw_api::ToolOutput::default(),
                            output_summary: error.to_string(),
                            raw_output_truncated: false,
                            error: Some(error.to_string().into()),
                            metrics: claw_api::ToolMetrics::default(),
                            next_steps: Vec::new(),
                        };
                    }
                },
            };
            let phase = if semantics.safety_action {
                BudgetPhase::Recovery
            } else {
                BudgetPhase::Ordinary
            };
            let remaining = budget.remaining(phase);
            if remaining.is_zero() {
                let mut result = ExecutionResult::denied(
                    trace_id,
                    action_id,
                    request.action.name,
                    "task budget expired before execution",
                );
                if budget.is_cancelled() {
                    result.state = ExecutionState::Cancelled;
                    result.decision = decision.clone();
                }
                return result;
            }
            let (worker, mut waiting, limit, started_at) = {
                // Serialize the final work claim with startup quarantine.
                let effects_guard = if !semantics.safety_action
                    && (!semantics.read_only || semantics.external_side_effect)
                {
                    match self.effects_unavailable.lock() {
                        Ok(guard) if !*guard => Some(guard),
                        _ => {
                            return ExecutionResult::denied(
                                trace_id,
                                action_id,
                                request.action.name,
                                "side effects are globally isolated",
                            );
                        }
                    }
                } else {
                    None
                };
                let cancellation_guard = match cancellation.as_ref() {
                    Some(state) => match state.cancelled.lock() {
                        Ok(guard) => Some(guard),
                        Err(_) => {
                            return ExecutionResult::denied(
                                trace_id,
                                action_id,
                                request.action.name,
                                "cancellation state unavailable",
                            );
                        }
                    },
                    None => None,
                };
                if cancellation_guard.as_deref().copied().unwrap_or(false) {
                    let mut result = ExecutionResult::denied(
                        trace_id,
                        action_id,
                        request.action.name,
                        "cancelled before tool work started",
                    );
                    result.state = ExecutionState::Cancelled;
                    result.decision = decision.clone();
                    return result;
                }
                if !semantics.safety_action
                    && health
                        .as_ref()
                        .is_some_and(|health| health.isolated.load(Ordering::Acquire))
                {
                    return ExecutionResult::denied(
                        trace_id,
                        action_id,
                        request.action.name,
                        "tool capability is isolated",
                    );
                }
                if permit.expected_recovery.as_ref().is_some_and(|snapshot| {
                    !self.recovery_snapshot_matches(
                        &request.action.name,
                        &request.action.arguments,
                        snapshot,
                    )
                }) {
                    return ExecutionResult::denied(
                        trace_id,
                        action_id,
                        request.action.name,
                        "tool recovery declaration changed before execution",
                    );
                }
                if permit.physical.is_some() && self.physical_unavailable.load(Ordering::Acquire) {
                    return ExecutionResult::denied(
                        trace_id,
                        action_id,
                        request.action.name,
                        "physical resources are isolated",
                    );
                }
                let work = match budget.try_begin_tool_work(
                    phase,
                    semantics.read_only && !semantics.external_side_effect,
                ) {
                    Ok(work) => work,
                    Err(error) => {
                        let mut result = ExecutionResult::denied(
                            trace_id,
                            action_id,
                            request.action.name,
                            error.to_string(),
                        );
                        if budget.is_cancelled() {
                            result.state = ExecutionState::Cancelled;
                            result.decision = decision.clone();
                        }
                        return result;
                    }
                };
                let identity = self.registry.execution_context(&request, run_id.as_deref());
                if let Err(error) = permit.mark_started(&identity) {
                    return ExecutionResult::denied(
                        trace_id,
                        action_id,
                        request.action.name,
                        error.to_string(),
                    );
                }
                self.emit(ExecutionEvent::Started {
                    trace_id: trace_id.clone(),
                    action_id: action_id.clone(),
                    tool_name: request.action.name.clone(),
                    at: Utc::now(),
                });
                let started_at = Utc::now();
                let limit = self
                    .registry
                    .execution_timeout(&request.action.name, &self.policy)
                    .unwrap_or(remaining)
                    .min(remaining);
                let worker_registry = Arc::clone(&self.registry);
                let worker_request = request.clone();
                let worker_policy = self.policy.clone();
                let worker_decision = decision.clone();
                let worker_budget = budget.clone();
                let worker_kernel = self.clone();
                let worker_run_id = run_id.clone();
                let worker_snapshot =
                    self.recovery_snapshot_for(&request.action.name, &request.action.arguments);
                let worker_health = health.clone();
                let read_only = semantics.read_only;
                let direct_effect = run_id.is_none()
                    && semantics.external_side_effect
                    && !semantics.read_only
                    && !semantics.safety_action;
                let cancelled = Arc::new(AtomicBool::new(false));
                let waiting = RetainOnDrop {
                    work: Some(work.clone()),
                    cancelled: Arc::clone(&cancelled),
                };
                let worker = tokio::spawn(async move {
                    let _dispatch_guard = dispatch_guard;
                    let _permit = permit;
                    let _work = work;
                    let transient_failures = AtomicUsize::new(0);
                    let mut result = worker_registry
                        .dispatch_with_decision_unbounded(
                            &worker_request,
                            worker_decision,
                            confirmed,
                            &worker_policy,
                            &worker_budget,
                            &cancelled,
                            &transient_failures,
                            worker_run_id.as_deref(),
                            &_permit.prepared,
                        )
                        .await;
                    if read_only && let Some(health) = &worker_health {
                        let failures = transient_failures.load(Ordering::Acquire);
                        health.failures.fetch_add(
                            u64::try_from(failures).unwrap_or(u64::MAX),
                            Ordering::AcqRel,
                        );
                        if failures >= 2
                            && matches!(
                                result.state,
                                ExecutionState::Failed | ExecutionState::TimedOut
                            )
                        {
                            health.isolate();
                            if let Err(error) = worker_kernel
                                .persist_tool_isolation(&worker_request.action.name, &worker_budget)
                                .await
                            {
                                result.error = Some(
                                    format!(
                                        "{}; isolation persistence failed: {error}",
                                        result.error.as_deref().unwrap_or("tool failed")
                                    )
                                    .into(),
                                );
                            }
                        }
                    }
                    if let Err(error) = worker_budget.charge_output(result.metrics.output_bytes) {
                        result.state = ExecutionState::Failed;
                        result.error = Some(error.to_string().into());
                        result.output = claw_api::ToolOutput::default();
                        result.output_summary = error.to_string();
                    }
                    if direct_effect && result.state == ExecutionState::Succeeded {
                        let complete = worker_snapshot.as_ref().is_some_and(|snapshot| {
                            snapshot.physical_resource.is_none()
                                && !matches!(
                                    snapshot.capabilities.completion,
                                    ToolCompletionEvidence::Unknown
                                )
                                && worker_kernel.recovery_snapshot_matches(
                                    &worker_request.action.name,
                                    &worker_request.action.arguments,
                                    snapshot,
                                )
                        });
                        let released = complete
                            && worker_snapshot.as_ref().is_some_and(|snapshot| {
                                worker_kernel
                                    .release_resource(&worker_request, None, snapshot)
                                    .is_ok()
                            });
                        if !released {
                            result.state = ExecutionState::Failed;
                            result.error = Some(
                                "tool completion remains unconfirmed; capability is isolated"
                                    .into(),
                            );
                            result.output_summary =
                                "tool completion remains unconfirmed; capability is isolated"
                                    .to_string();
                        }
                    }
                    result
                });
                drop(cancellation_guard);
                drop(effects_guard);
                (worker, waiting, limit, started_at)
            };
            let result = match tokio::time::timeout(limit, worker).await {
                Ok(Ok(result)) => {
                    waiting.completed();
                    result
                }
                Ok(Err(error)) => {
                    waiting.completed();
                    ExecutionResult {
                        trace_id: trace_id.clone(),
                        action_id: action_id.clone(),
                        tool_name: request.action.name.clone(),
                        state: ExecutionState::Failed,
                        decision: decision.clone(),
                        output: claw_api::ToolOutput::default(),
                        output_summary: format!("tool worker failed: {error}"),
                        raw_output_truncated: false,
                        error: Some(format!("tool worker failed: {error}").into()),
                        metrics: claw_api::ToolMetrics::default(),
                        next_steps: Vec::new(),
                    }
                }
                Err(_) => {
                    waiting.retained();
                    let mut detail =
                        "tool wait timed out; underlying work may still run".to_string();
                    if semantics.read_only
                        && let Some(health) = &health
                    {
                        health.timeouts.fetch_add(1, Ordering::AcqRel);
                        health.isolate();
                        if let Err(error) = self
                            .persist_tool_isolation(&request.action.name, &budget)
                            .await
                        {
                            detail.push_str(&format!("; isolation persistence failed: {error}"));
                        }
                    }
                    ExecutionResult {
                        trace_id: trace_id.clone(),
                        action_id: action_id.clone(),
                        tool_name: request.action.name.clone(),
                        state: ExecutionState::TimedOut,
                        decision: decision.clone(),
                        output: claw_api::ToolOutput::default(),
                        output_summary: detail.clone(),
                        raw_output_truncated: false,
                        error: Some(detail.into()),
                        metrics: claw_api::ToolMetrics::default(),
                        next_steps: Vec::new(),
                    }
                }
            };
            let completed_at = Utc::now();

            self.record_step(&request, started_at, completed_at, &result)
                .await;

            // Extract failure info while result is still intact (clones only
            // the small error/output_summary strings, not the full result).
            let is_failure = matches!(
                result.state,
                ExecutionState::Failed | ExecutionState::TimedOut
            );
            let failed_error = if is_failure {
                Some(
                    result
                        .error
                        .clone()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| result.output_summary.clone()),
                )
            } else {
                None
            };

            // Take the fields needed for the return value (cheap moves),
            // then move the (now partially emptied) result into the Completed event.
            let mut result = result;
            let ret_tool_name = result.tool_name.clone();
            let ret_state = result.state;
            let ret_decision = result.decision.clone();
            let ret_output = std::mem::take(&mut result.output);
            let ret_output_summary = std::mem::take(&mut result.output_summary);
            let ret_truncated = result.raw_output_truncated;
            let ret_error = std::mem::take(&mut result.error);
            let ret_metrics = result.metrics;
            let ret_next_steps = std::mem::take(&mut result.next_steps);

            // Move result into Completed event with request's IDs.
            self.emit(ExecutionEvent::Completed {
                trace_id: trace_id.clone(),
                action_id: action_id.clone(),
                result,
                at: Utc::now(),
            });

            // Emit Failed event using pre-extracted error (no clone of result).
            if let Some(error) = failed_error {
                self.emit(ExecutionEvent::Failed {
                    trace_id: trace_id.clone(),
                    action_id: action_id.clone(),
                    error,
                    at: Utc::now(),
                });
            }

            // Return the actual dispatch result with request's IDs.
            ExecutionResult {
                trace_id,
                action_id,
                tool_name: ret_tool_name,
                state: ret_state,
                decision: ret_decision,
                output: ret_output,
                output_summary: ret_output_summary,
                raw_output_truncated: ret_truncated,
                error: ret_error,
                metrics: ret_metrics,
                next_steps: ret_next_steps,
            }
        } else {
            // Denied: 不发 Authorized 事件，发 Failed 事件
            let reason = match &decision {
                PolicyDecision::Deny { reason } => reason.clone(),
                PolicyDecision::Confirm { reason } => format!("confirmation required: {reason}"),
                PolicyDecision::Allow => "denied by policy".to_string(),
            };
            let mut result = ExecutionResult::denied(
                trace_id.clone(),
                action_id.clone(),
                request.action.name.clone(),
                reason.clone(),
            );
            result.decision = decision.clone();

            if let PolicyDecision::Confirm { reason } = &decision {
                self.emit(ExecutionEvent::ConfirmationRequested {
                    trace_id: trace_id.clone(),
                    action_id: action_id.clone(),
                    tool_name: request.action.name.clone(),
                    reason: reason.clone(),
                    at: Utc::now(),
                });
            }

            self.record_step(&request, Utc::now(), Utc::now(), &result)
                .await;

            self.emit(ExecutionEvent::Failed {
                trace_id,
                action_id,
                error: reason,
                at: Utc::now(),
            });

            result
        }
    }

    /// Execute every action in a plan sequentially.
    pub async fn run_plan(&self, plan: ActionPlan) -> Vec<ExecutionResult> {
        let budget = match TaskBudget::new(ResourceLimits::default(), Instant::now()) {
            Ok(budget) => budget,
            Err(error) => {
                return plan
                    .actions
                    .first()
                    .map(|action| {
                        vec![ExecutionResult::denied(
                            plan.id.clone(),
                            action.id.clone(),
                            action.name.clone(),
                            error.to_string(),
                        )]
                    })
                    .unwrap_or_default();
            }
        };
        self.run_plan_with_budget(plan, budget).await
    }

    /// Execute a plan with one shared task budget and admission permit.
    pub async fn run_plan_with_budget(
        &self,
        plan: ActionPlan,
        budget: TaskBudget,
    ) -> Vec<ExecutionResult> {
        let _admission = match self.ensure_admission(&budget, BudgetPhase::Ordinary).await {
            Ok(admission) => admission,
            Err(error) => {
                return plan
                    .actions
                    .first()
                    .map(|action| {
                        vec![ExecutionResult::denied(
                            plan.id.clone(),
                            action.id.clone(),
                            action.name.clone(),
                            error.to_string(),
                        )]
                    })
                    .unwrap_or_default();
            }
        };
        self.emit(ExecutionEvent::Planned {
            trace_id: plan.id.clone(),
            goal: plan.goal.clone(),
            at: Utc::now(),
        });

        let mut results = Vec::with_capacity(plan.actions.len());
        for action in plan.actions {
            let request = ExecutionRequest::new(plan.id.clone(), plan.goal.clone(), action);
            let result = self.dispatch_with_budget(request, budget.clone()).await;
            let should_stop = matches!(
                result.state,
                ExecutionState::Failed | ExecutionState::TimedOut | ExecutionState::Denied
            );
            results.push(result);
            if should_stop {
                break;
            }
        }
        self.complete_session(&plan.id).await;
        results
    }

    /// Get a session snapshot.
    pub async fn session(&self, trace_id: &str) -> Option<RunSession> {
        self.sessions.get(trace_id).map(|r| r.clone())
    }

    /// Get current metrics.
    pub async fn metrics(&self) -> KernelMetrics {
        let mut active_sessions = 0;
        let mut completed_steps = 0;
        let mut failed_steps = 0;
        for entry in self.sessions.iter() {
            let session = entry.value();
            if session.completed_at.is_none() {
                active_sessions += 1;
            }
            for step in &session.steps {
                if step.state == ExecutionState::Succeeded {
                    completed_steps += 1;
                } else if matches!(
                    step.state,
                    ExecutionState::Failed | ExecutionState::TimedOut | ExecutionState::Denied
                ) {
                    failed_steps += 1;
                }
            }
        }

        KernelMetrics {
            sessions: self.sessions.len(),
            active_sessions,
            completed_steps,
            failed_steps,
        }
    }

    /// Get a simple health snapshot.
    pub async fn health(&self) -> KernelHealth {
        let metrics = self.metrics().await;
        let accepting = self.is_accepting();
        KernelHealth {
            healthy: accepting,
            status: if accepting {
                "execution-kernel-ready"
            } else {
                "execution-kernel-closed"
            }
            .to_string(),
            active_sessions: metrics.active_sessions,
        }
    }

    /// Ensure a session exists and evict LRU sessions in a single lock acquisition.
    async fn ensure_session_and_evict(&self, request: &ExecutionRequest) {
        if let Ok(mut lru) = self.lru_index.write() {
            // Ensure session exists
            if let Some(mut existing) = self.sessions.get_mut(&request.trace_id) {
                lru.remove(&existing.last_activity_tick);
                let tick = self.next_tick.fetch_add(1, Ordering::Relaxed);
                existing.last_activity = Instant::now();
                existing.last_activity_tick = tick;
                lru.insert(tick, request.trace_id.clone());
            } else {
                let tick = self.next_tick.fetch_add(1, Ordering::Relaxed);
                self.sessions.insert(
                    request.trace_id.clone(),
                    RunSession::new(request.trace_id.clone(), request.goal.clone(), tick),
                );
                lru.insert(tick, request.trace_id.clone());
            }

            // Evict excess sessions using the BTreeMap index — O(log n) per eviction.
            while self.sessions.len() > self.max_sessions {
                let victim_tick = match lru.keys().next().copied() {
                    Some(t) => t,
                    None => break,
                };
                if let Some(victim_id) = lru.remove(&victim_tick) {
                    self.sessions.remove(&victim_id);
                } else {
                    break;
                }
            }
        }
    }

    /// Remove sessions that have been inactive longer than the configured expiry period.
    pub async fn cleanup_expired_sessions(&self) {
        if let Ok(mut lru) = self.lru_index.write() {
            let now = Instant::now();
            self.sessions.retain(|_, s| {
                let expired = now.duration_since(s.last_activity) >= self.session_expiry;
                if expired {
                    lru.remove(&s.last_activity_tick);
                    false
                } else {
                    true
                }
            });
        }
    }

    async fn record_step(
        &self,
        request: &ExecutionRequest,
        started_at: DateTime<Utc>,
        completed_at: DateTime<Utc>,
        result: &ExecutionResult,
    ) {
        if let Ok(mut lru) = self.lru_index.write() {
            let tick = self.next_tick.fetch_add(1, Ordering::Relaxed);

            let mut session = self
                .sessions
                .entry(request.trace_id.clone())
                .or_insert_with(|| {
                    RunSession::new(request.trace_id.clone(), request.goal.clone(), tick)
                });

            // Update LRU index for existing session (new sessions already inserted above).
            if session.last_activity_tick != tick {
                lru.remove(&session.last_activity_tick);
                lru.insert(tick, request.trace_id.clone());
            }
            session.last_activity = Instant::now();
            session.last_activity_tick = tick;

            session.steps.push(ExecutionStep {
                action: request.action.clone(),
                state: result.state,
                decision: result.decision.clone(),
                started_at,
                completed_at: Some(completed_at),
                result: Some(result.clone()),
            });
        }
    }

    async fn complete_session(&self, trace_id: &str) {
        if let Some(mut session) = self.sessions.get_mut(trace_id) {
            session.completed_at = Some(Utc::now());
        }
    }
}

impl Default for ExecutionKernel {
    fn default() -> Self {
        Self::for_profile(RuntimeProfile::PcAgent, PolicyGate::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use claw_api::{Action, ActionKind, Result, Tool, ToolLimits, ToolSemantics};
    use serde_json::Value;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    struct LaneTool;

    #[async_trait]
    impl Tool for LaneTool {
        fn name(&self) -> &str {
            "lane_tool"
        }
        fn description(&self) -> &str {
            "Test physical read, write and stop admission"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type":"object"})
        }
        fn policy_hint(&self) -> ToolPolicyHint {
            ToolPolicyHint::Device
        }
        fn physical_resource(&self) -> Option<&str> {
            Some("test-device")
        }
        fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
            match arguments["action"].as_str() {
                Some("observe") => ToolSemantics {
                    read_only: true,
                    idempotent: true,
                    destructive: false,
                    external_side_effect: false,
                    safety_action: false,
                },
                Some("stop") => ToolSemantics {
                    read_only: false,
                    idempotent: true,
                    destructive: false,
                    external_side_effect: true,
                    safety_action: true,
                },
                _ => ToolSemantics::default(),
            }
        }
        fn recovery_capabilities_for(&self, _: &Value) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                ..claw_api::ToolRecoveryCapabilities::default()
            }
        }
        async fn execute(&self, _: Value) -> Result<String> {
            Err(ClawError::Execution(
                "admission test never performs device I/O".into(),
            ))
        }
    }

    fn lane_kernel(source: &str) -> ExecutionKernel {
        let mut registry = ToolRegistry::new();
        registry
            .register_arc_with_source(Arc::new(LaneTool), source)
            .unwrap();
        ExecutionKernel::new(registry, PolicyGate::default())
    }

    #[tokio::test]
    async fn physical_observe_and_stop_preserve_the_unresolved_move() {
        let kernel = lane_kernel("builtin");
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let original =
            ToolExecutionContext::new("trace", "old-move").with_run_id(Some("old-run".into()));
        let moving = kernel
            .acquire_tool_permit_for("lane_tool", &serde_json::json!({"action":"move"}), &budget)
            .await
            .unwrap();
        moving.mark_started(&original).unwrap();
        let observation = kernel
            .acquire_tool_permit_for(
                "lane_tool",
                &serde_json::json!({"action":"observe"}),
                &budget,
            )
            .await
            .unwrap();
        assert!(observation._physical.is_none());
        drop(observation);
        let stop = kernel
            .acquire_tool_permit_for("lane_tool", &serde_json::json!({"action":"stop"}), &budget)
            .await
            .unwrap();
        let stop_arguments = serde_json::json!({"action":"stop"});
        let stop_request = ExecutionRequest::new(
            "trace",
            "stop",
            Action::new(
                "stop",
                ActionKind::Custom("lane_tool".into()),
                "lane_tool",
                stop_arguments.clone(),
            ),
        );
        let stop_identity = kernel
            .registry
            .execution_context(&stop_request, Some("stop-run"));
        stop.mark_started(&stop_identity).unwrap();
        assert_eq!(
            *kernel.physical_resources["test-device"]
                .unresolved
                .lock()
                .unwrap(),
            Some(original.clone())
        );
        assert!(
            kernel
                .acquire_tool_permit_for(
                    "lane_tool",
                    &serde_json::json!({"action":"move"}),
                    &budget
                )
                .await
                .is_err()
        );
        assert!(
            kernel
                .acquire_tool_permit_for(
                    "lane_tool",
                    &serde_json::json!({"action":"stop"}),
                    &budget
                )
                .await
                .is_err()
        );
        let snapshot = kernel
            .recovery_snapshot_for("lane_tool", &stop_arguments)
            .unwrap();
        kernel
            .release_reconciled_resource("stop-run", &stop_request, &snapshot)
            .unwrap();
        assert_eq!(
            *kernel.physical_resources["test-device"]
                .unresolved
                .lock()
                .unwrap(),
            Some(original)
        );
        drop(stop);
        drop(moving);
    }

    #[tokio::test]
    async fn physical_pending_stop_blocks_writes_until_exact_reconciliation() {
        let kernel = lane_kernel("builtin");
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let arguments = serde_json::json!({"action":"stop"});
        let request = ExecutionRequest::new(
            "trace",
            "stop",
            Action::new(
                "stop",
                ActionKind::Custom("lane_tool".into()),
                "lane_tool",
                arguments.clone(),
            ),
        );
        let identity = kernel
            .registry
            .execution_context(&request, Some("stop-run"));
        let stop = kernel
            .acquire_tool_permit_for("lane_tool", &arguments, &budget)
            .await
            .unwrap();
        stop.mark_started(&identity).unwrap();
        drop(stop);
        assert!(
            kernel
                .acquire_tool_permit_for(
                    "lane_tool",
                    &serde_json::json!({"action":"observe"}),
                    &budget
                )
                .await
                .is_ok()
        );
        for action in ["move", "stop"] {
            assert!(
                kernel
                    .acquire_tool_permit_for(
                        "lane_tool",
                        &serde_json::json!({"action":action}),
                        &budget
                    )
                    .await
                    .is_err(),
                "pending stop must block {action}"
            );
        }
        let snapshot = kernel
            .recovery_snapshot_for("lane_tool", &arguments)
            .unwrap();
        assert!(
            kernel
                .release_reconciled_resource("wrong-run", &request, &snapshot)
                .is_err()
        );
        assert_eq!(
            *kernel.physical_resources["test-device"]
                .unresolved_safety
                .lock()
                .unwrap(),
            Some(identity)
        );
        kernel
            .release_reconciled_resource("stop-run", &request, &snapshot)
            .unwrap();
        let moving = kernel
            .acquire_tool_permit_for("lane_tool", &serde_json::json!({"action":"move"}), &budget)
            .await
            .unwrap();
        moving
            .mark_started(
                &ToolExecutionContext::new("trace", "move").with_run_id(Some("move-run".into())),
            )
            .unwrap();
    }

    #[tokio::test]
    async fn physical_stop_after_write_admission_blocks_write_start() {
        let kernel = lane_kernel("builtin");
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let moving = kernel
            .acquire_tool_permit_for("lane_tool", &serde_json::json!({"action":"move"}), &budget)
            .await
            .unwrap();
        let stop = kernel
            .acquire_tool_permit_for("lane_tool", &serde_json::json!({"action":"stop"}), &budget)
            .await
            .unwrap();
        let identity =
            ToolExecutionContext::new("trace", "stop").with_run_id(Some("stop-run".into()));
        stop.mark_started(&identity).unwrap();
        assert!(
            moving
                .mark_started(
                    &ToolExecutionContext::new("trace", "move")
                        .with_run_id(Some("move-run".into()))
                )
                .is_err()
        );
        assert!(
            kernel.physical_resources["test-device"]
                .unresolved
                .lock()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            *kernel.physical_resources["test-device"]
                .unresolved_safety
                .lock()
                .unwrap(),
            Some(identity)
        );
    }

    #[tokio::test]
    async fn untrusted_physical_safety_declaration_is_refused() {
        let kernel = lane_kernel("mcp:test");
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        assert!(
            kernel
                .acquire_tool_permit_for(
                    "lane_tool",
                    &serde_json::json!({"action":"stop"}),
                    &budget
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_only_budget_still_refuses_physical_stop() {
        let kernel = lane_kernel("builtin");
        let budget = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        budget.restrict_to_read_only();
        assert!(
            kernel
                .acquire_tool_permit_for(
                    "lane_tool",
                    &serde_json::json!({"action":"stop"}),
                    &budget
                )
                .await
                .is_err()
        );
    }

    struct EchoTool;
    struct ConfirmTool;
    struct BlockingTool {
        started: Arc<Notify>,
        release: Arc<Notify>,
    }
    struct SaturatingTool {
        started: Arc<AtomicUsize>,
        started_notify: Arc<Notify>,
        release: Arc<Semaphore>,
    }
    struct SafetyTool {
        started: Arc<Notify>,
    }
    struct BlockingSafetyTool {
        started: Arc<Notify>,
        release: Arc<Semaphore>,
    }
    struct FailingSafetyTool {
        calls: Arc<AtomicUsize>,
    }

    macro_rules! owned_test_work {
        () => {
            fn recovery_capabilities_for(
                &self,
                _arguments: &Value,
            ) -> claw_api::ToolRecoveryCapabilities {
                claw_api::ToolRecoveryCapabilities {
                    local_work: ToolLocalWorkLifetime::FutureOwnsWork,
                    completion: ToolCompletionEvidence::ExecutionFinished,
                    ..claw_api::ToolRecoveryCapabilities::default()
                }
            }
        };
    }

    #[test]
    fn probe_recovery_requires_continuous_sixty_second_observation() {
        let health = ToolHealth::default();
        health.isolate();
        health.isolation_persisted.store(true, Ordering::Release);
        let start = Instant::now();
        for tick in 0..12 {
            health.probe_succeeded(start + Duration::from_secs(tick * 5));
            assert!(health.isolated.load(Ordering::Acquire));
        }
        health.probe_succeeded(start + Duration::from_secs(60));
        assert!(!health.isolated.load(Ordering::Acquire));
        assert_eq!(health.restored.load(Ordering::Acquire), 1);

        health.isolate();
        health.probe_succeeded(start + Duration::from_secs(65));
        health.probe_succeeded(start + Duration::from_secs(76));
        health.probe_succeeded(start + Duration::from_secs(125));
        assert!(
            health.isolated.load(Ordering::Acquire),
            "a gap resets the observed stable interval"
        );
    }

    #[test]
    fn probe_failure_restarts_the_sixty_second_observation() {
        let health = ToolHealth::default();
        health.isolate();
        health.isolation_persisted.store(true, Ordering::Release);
        let start = Instant::now();
        for seconds in (0..=30).step_by(5) {
            health.probe_succeeded(start + Duration::from_secs(seconds));
        }
        health.isolate();
        assert!(health.healthy.lock().unwrap().is_none());
        for seconds in (35..=90).step_by(5) {
            health.probe_succeeded(start + Duration::from_secs(seconds));
            assert!(health.isolated.load(Ordering::Acquire));
        }
        health.probe_succeeded(start + Duration::from_secs(95));
        assert!(!health.isolated.load(Ordering::Acquire));
        assert_eq!(health.restored.load(Ordering::Acquire), 1);
    }

    #[async_trait]
    impl Tool for EchoTool {
        owned_test_work!();
        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..ToolSemantics::default()
            }
        }
        fn name(&self) -> &'static str {
            "echo"
        }

        fn description(&self) -> &'static str {
            "echo"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, arguments: Value) -> Result<String> {
            Ok(arguments
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string())
        }
    }

    #[async_trait]
    impl Tool for ConfirmTool {
        owned_test_work!();
        fn name(&self) -> &'static str {
            "confirm_tool"
        }

        fn description(&self) -> &'static str {
            "requires confirmation"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            Ok("confirmed".to_string())
        }

        fn requires_confirmation(&self) -> bool {
            true
        }
    }

    #[async_trait]
    impl Tool for BlockingTool {
        owned_test_work!();
        fn name(&self) -> &'static str {
            "blocking"
        }

        fn description(&self) -> &'static str {
            "blocks until released"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn limits(&self) -> ToolLimits {
            ToolLimits {
                max_concurrency: 1,
                ..ToolLimits::default()
            }
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            self.started.notify_one();
            self.release.notified().await;
            Ok("released".to_string())
        }
    }

    #[async_trait]
    impl Tool for SaturatingTool {
        owned_test_work!();
        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                read_only: true,
                idempotent: true,
                external_side_effect: false,
                ..ToolSemantics::default()
            }
        }
        fn name(&self) -> &'static str {
            "saturating"
        }

        fn description(&self) -> &'static str {
            "fills the ordinary tool lane"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn limits(&self) -> ToolLimits {
            ToolLimits {
                max_concurrency: 4,
                ..ToolLimits::default()
            }
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            self.started.fetch_add(1, Ordering::AcqRel);
            self.started_notify.notify_waiters();
            let permit =
                self.release.acquire().await.map_err(|_| {
                    claw_api::ClawError::ResourceLimit("test release closed".into())
                })?;
            drop(permit);
            Ok("released".to_string())
        }
    }

    #[async_trait]
    impl Tool for SafetyTool {
        owned_test_work!();
        fn name(&self) -> &'static str {
            "safety"
        }

        fn description(&self) -> &'static str {
            "reserved safety lane"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                safety_action: true,
                ..ToolSemantics::default()
            }
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            self.started.notify_one();
            Ok("safe".to_string())
        }
    }

    #[async_trait]
    impl Tool for BlockingSafetyTool {
        owned_test_work!();
        fn name(&self) -> &'static str {
            "blocking_safety"
        }

        fn description(&self) -> &'static str {
            "blocks in the reserved safety lane"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                safety_action: true,
                ..ToolSemantics::default()
            }
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            self.started.notify_one();
            let permit =
                self.release.acquire().await.map_err(|_| {
                    claw_api::ClawError::ResourceLimit("test release closed".into())
                })?;
            drop(permit);
            Ok("safe".to_string())
        }
    }

    #[async_trait]
    impl Tool for FailingSafetyTool {
        owned_test_work!();
        fn name(&self) -> &'static str {
            "failing_safety"
        }

        fn description(&self) -> &'static str {
            "fails after entering the reserved safety lane"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn limits(&self) -> ToolLimits {
            ToolLimits {
                max_concurrency: 1,
                ..ToolLimits::default()
            }
        }

        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                safety_action: true,
                ..ToolSemantics::default()
            }
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Err(claw_api::ClawError::Tool(
                "simulated safety action failure".to_string(),
            ))
        }
    }

    fn test_kernel_with_expiry(session_expiry: Duration, max_sessions: usize) -> ExecutionKernel {
        ExecutionKernel {
            registry: Arc::new(ToolRegistry::with_tools(vec![Arc::new(EchoTool)])),
            policy: PolicyGate::default(),
            admission: Arc::new(crate::budget::AdmissionBudget::new(8, 16).unwrap()),
            sessions: Arc::new(DashMap::new()),
            events: broadcast::channel(256).0,
            dispatch_count: Arc::new(AtomicU64::new(0)),
            max_sessions,
            session_expiry,
            next_tick: Arc::new(AtomicU64::new(1)),
            lru_index: Arc::new(std::sync::RwLock::new(BTreeMap::new())),
            accepting: Arc::new(AtomicBool::new(true)),
            dispatch_gate: Arc::new(RwLock::new(())),
            tool_global_slots: Arc::new(Semaphore::new(4)),
            tool_slots: Arc::new(DashMap::new()),
            tool_wait_slots: Arc::new(Semaphore::new(16)),
            tool_resources: Arc::new(HashMap::new()),
            physical_resources: Arc::new(HashMap::new()),
            physical_unavailable: Arc::new(AtomicBool::new(false)),
            effects_unavailable: Arc::new(StdMutex::new(false)),
            recovery_query_slots: Arc::new(Semaphore::new(1)),
            tool_health: Arc::new(HashMap::new()),
            recovery_store: Arc::new(StdMutex::new(None)),
            safety_action_slots: Arc::new(Semaphore::new(1)),
            safety_wait_slots: Arc::new(Semaphore::new(1)),
            safety_tool_slots: Arc::new(DashMap::new()),
            _cleanup_stop: tokio::sync::watch::channel(()).0,
        }
    }

    #[tokio::test]
    async fn dispatch_records_session_step() {
        let kernel = ExecutionKernel::with_tools(vec![Arc::new(EchoTool)], PolicyGate::default());
        let request = ExecutionRequest::new(
            "trace",
            "goal",
            Action::new(
                "a1",
                ActionKind::Custom("echo".to_string()),
                "echo",
                serde_json::json!({"text": "hello"}),
            ),
        );

        let result = kernel.dispatch(request).await;
        assert_eq!(result.state, ExecutionState::Succeeded);

        let session = kernel.session("trace").await.unwrap();
        assert_eq!(session.steps.len(), 1);
        assert_eq!(session.steps[0].state, ExecutionState::Succeeded);
    }

    #[tokio::test]
    async fn missing_tool_is_denied() {
        let kernel = ExecutionKernel::with_tools(vec![], PolicyGate::default());
        let request = ExecutionRequest::new(
            "trace",
            "goal",
            Action::new(
                "a1",
                ActionKind::Custom("missing".to_string()),
                "missing",
                serde_json::json!({}),
            ),
        );

        let result = kernel.dispatch(request).await;
        assert_eq!(result.state, ExecutionState::Denied);
    }

    #[tokio::test]
    async fn shutdown_drains_admitted_dispatch_and_rejects_later_work() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![Arc::new(BlockingTool {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            })],
            PolicyGate::default(),
        ));
        let request = || {
            ExecutionRequest::new(
                "trace",
                "goal",
                Action::new(
                    "a1",
                    ActionKind::Custom("blocking".to_string()),
                    "blocking",
                    serde_json::json!({}),
                ),
            )
        };

        let dispatch_kernel = Arc::clone(&kernel);
        let admitted = tokio::spawn(async move { dispatch_kernel.dispatch(request()).await });
        started.notified().await;

        let close_kernel = Arc::clone(&kernel);
        let close = tokio::spawn(async move { close_kernel.close_and_drain().await });
        tokio::task::yield_now().await;
        assert!(!close.is_finished(), "shutdown did not drain active work");

        release.notify_one();
        assert_eq!(admitted.await.unwrap().state, ExecutionState::Succeeded);
        close.await.unwrap();
        assert!(!kernel.is_accepting());

        let denied = kernel.dispatch(request()).await;
        assert_eq!(denied.state, ExecutionState::Denied);
        assert!(
            denied
                .error
                .as_deref()
                .is_some_and(|error| error.contains("shutting down"))
        );
    }

    #[tokio::test]
    async fn cancelling_a_queued_tool_returns_its_partial_permits() {
        let kernel = ExecutionKernel::with_tools(
            vec![Arc::new(BlockingTool {
                started: Arc::new(Notify::new()),
                release: Arc::new(Notify::new()),
            })],
            PolicyGate::default(),
        );
        let task = TaskBudget::new(ResourceLimits::default(), Instant::now()).unwrap();
        let args = serde_json::json!({});
        let held = kernel
            .acquire_tool_permit_for("blocking", &args, &task)
            .await
            .unwrap();
        let global = kernel.tool_global_slots.available_permits();
        let waiting = kernel.tool_wait_slots.available_permits();
        let mut queued = std::pin::pin!(kernel.acquire_tool_permit_for("blocking", &args, &task));
        assert!(futures::poll!(&mut queued).is_pending());
        assert_eq!(kernel.tool_global_slots.available_permits(), global - 1);
        task.cancel();
        assert!(matches!(
            futures::poll!(&mut queued),
            std::task::Poll::Ready(Err(ClawError::ResourceLimit(_)))
        ));
        assert_eq!(kernel.tool_global_slots.available_permits(), global);
        assert_eq!(kernel.tool_wait_slots.available_permits(), waiting);

        let mut limits = ResourceLimits::default();
        limits.run.max_duration_ms = limits.recovery_reserved_ms + 1;
        let expired = TaskBudget::new(limits, Instant::now() - Duration::from_millis(2)).unwrap();
        let mut late = std::pin::pin!(kernel.acquire_tool_permit_for("blocking", &args, &expired));
        assert!(matches!(
            futures::poll!(&mut late),
            std::task::Poll::Ready(Err(ClawError::ResourceLimit(_)))
        ));
        assert_eq!(kernel.tool_global_slots.available_permits(), global);
        assert_eq!(kernel.tool_wait_slots.available_permits(), waiting);
        drop(held);
    }

    #[tokio::test]
    async fn per_tool_permit_serializes_dispatches() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![Arc::new(BlockingTool {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            })],
            PolicyGate::default(),
        ));
        let request = |trace_id: &'static str, action_id: &'static str| {
            ExecutionRequest::new(
                trace_id,
                "goal",
                Action::new(
                    action_id,
                    ActionKind::Custom("blocking".to_string()),
                    "blocking",
                    serde_json::json!({}),
                ),
            )
        };

        let first_kernel = Arc::clone(&kernel);
        let first =
            tokio::spawn(
                async move { first_kernel.dispatch(request("trace-1", "action-1")).await },
            );
        started.notified().await;

        let second_kernel = Arc::clone(&kernel);
        let second =
            tokio::spawn(
                async move { second_kernel.dispatch(request("trace-2", "action-2")).await },
            );
        tokio::task::yield_now().await;
        assert!(
            !second.is_finished(),
            "second dispatch bypassed tool permit"
        );

        release.notify_one();
        assert_eq!(
            first.await.expect("first task").state,
            ExecutionState::Succeeded
        );
        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("second dispatch never acquired tool permit");
        assert!(
            !second.is_finished(),
            "second dispatch completed before release"
        );

        release.notify_one();
        assert_eq!(
            second.await.expect("second task").state,
            ExecutionState::Succeeded
        );
    }

    #[tokio::test]
    async fn safety_action_uses_reserved_lane_when_ordinary_lane_is_full() {
        let started = Arc::new(AtomicUsize::new(0));
        let started_notify = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let safety_started = Arc::new(Notify::new());
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![
                Arc::new(SaturatingTool {
                    started: Arc::clone(&started),
                    started_notify: Arc::clone(&started_notify),
                    release: Arc::clone(&release),
                }),
                Arc::new(SafetyTool {
                    started: Arc::clone(&safety_started),
                }),
            ],
            PolicyGate::default(),
        ));

        let mut ordinary = Vec::new();
        for index in 0..4 {
            let kernel = Arc::clone(&kernel);
            ordinary.push(tokio::spawn(async move {
                kernel
                    .dispatch(ExecutionRequest::new(
                        format!("ordinary-{index}"),
                        "goal",
                        Action::new(
                            format!("ordinary-action-{index}"),
                            ActionKind::Custom("saturating".to_string()),
                            "saturating",
                            serde_json::json!({}),
                        ),
                    ))
                    .await
            }));
        }

        tokio::time::timeout(Duration::from_secs(1), async {
            while started.load(Ordering::Acquire) < 4 {
                started_notify.notified().await;
            }
        })
        .await
        .expect("ordinary lane did not reach capacity");

        let safety_kernel = Arc::clone(&kernel);
        let safety = tokio::spawn(async move {
            safety_kernel
                .dispatch(ExecutionRequest::new(
                    "safety-trace",
                    "stop robot",
                    Action::new(
                        "safety-action",
                        ActionKind::Custom("safety".to_string()),
                        "safety",
                        serde_json::json!({}),
                    ),
                ))
                .await
        });
        tokio::time::timeout(Duration::from_secs(1), safety_started.notified())
            .await
            .expect("safety action was starved by ordinary permits");
        assert_eq!(
            safety.await.expect("safety task").state,
            ExecutionState::Succeeded
        );

        release.add_permits(4);
        for task in ordinary {
            assert_eq!(
                task.await.expect("ordinary task").state,
                ExecutionState::Succeeded
            );
        }
    }

    #[tokio::test]
    async fn safety_lane_is_bounded_to_one_dispatch() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![Arc::new(BlockingSafetyTool {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            })],
            PolicyGate::default(),
        ));
        let request = |trace_id: &'static str, action_id: &'static str| {
            ExecutionRequest::new(
                trace_id,
                "stop robot",
                Action::new(
                    action_id,
                    ActionKind::Custom("blocking_safety".to_string()),
                    "blocking_safety",
                    serde_json::json!({}),
                ),
            )
        };

        let first_kernel = Arc::clone(&kernel);
        let first =
            tokio::spawn(async move { first_kernel.dispatch(request("trace-1", "a1")).await });
        started.notified().await;

        let second_kernel = Arc::clone(&kernel);
        let second =
            tokio::spawn(async move { second_kernel.dispatch(request("trace-2", "a2")).await });
        tokio::task::yield_now().await;
        assert!(!second.is_finished(), "safety lane admitted two dispatches");

        release.add_permits(1);
        assert_eq!(
            first.await.expect("first task").state,
            ExecutionState::Succeeded
        );
        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("second safety action never acquired the lane");
        release.add_permits(1);
        assert_eq!(
            second.await.expect("second task").state,
            ExecutionState::Succeeded
        );
    }

    /// Safety tool that records how many of its own invocations were in
    /// flight at the same time.
    struct ConcurrencyProbeSafetyTool {
        in_flight: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for ConcurrencyProbeSafetyTool {
        owned_test_work!();
        fn name(&self) -> &'static str {
            "probe_safety"
        }

        fn description(&self) -> &'static str {
            "records its own safety-lane concurrency"
        }

        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }

        fn semantics(&self) -> ToolSemantics {
            ToolSemantics {
                safety_action: true,
                ..ToolSemantics::default()
            }
        }

        async fn execute(&self, _arguments: Value) -> Result<String> {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok("probed".to_string())
        }
    }

    /// A4 invariant: two concurrent safety invocations of the *same* tool must
    /// never overlap, and the per-tool safety lane must be a preallocated,
    /// shared entry rather than a per-caller fallback semaphore.
    #[tokio::test]
    async fn safety_lane_never_runs_two_invocations_of_one_tool() {
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let kernel = ExecutionKernel::with_tools(
            vec![Arc::new(ConcurrencyProbeSafetyTool {
                in_flight: Arc::clone(&in_flight),
                peak: Arc::clone(&peak),
            })],
            PolicyGate::default(),
        );

        assert!(
            kernel.safety_tool_slots.contains_key("probe_safety"),
            "the per-tool safety lane must be preallocated for every registered tool"
        );

        let kernel = Arc::new(kernel);
        let dispatch = |trace_id: &'static str, action_id: &'static str| {
            let kernel = Arc::clone(&kernel);
            async move {
                kernel
                    .dispatch(ExecutionRequest::new(
                        trace_id,
                        "probe safety lane",
                        Action::new(
                            action_id,
                            ActionKind::Custom("probe_safety".to_string()),
                            "probe_safety",
                            serde_json::json!({}),
                        ),
                    ))
                    .await
            }
        };
        let (first, second) = tokio::join!(
            dispatch("trace-probe-1", "p1"),
            dispatch("trace-probe-2", "p2")
        );
        assert_eq!(first.state, ExecutionState::Succeeded);
        assert_eq!(second.state, ExecutionState::Succeeded);
        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "SAFETY_ACTION_LANE_CAPACITY must hold for a single safety tool"
        );
    }

    #[tokio::test]
    async fn safety_permit_is_released_after_tool_error() {
        let calls = Arc::new(AtomicUsize::new(0));
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![Arc::new(FailingSafetyTool {
                calls: Arc::clone(&calls),
            })],
            PolicyGate::default(),
        ));
        let request = |trace_id: &'static str, action_id: &'static str| {
            ExecutionRequest::new(
                trace_id,
                "stop robot",
                Action::new(
                    action_id,
                    ActionKind::Custom("failing_safety".to_string()),
                    "failing_safety",
                    serde_json::json!({}),
                ),
            )
        };

        let first = tokio::time::timeout(
            Duration::from_secs(1),
            kernel.dispatch(request("trace-1", "action-1")),
        )
        .await
        .expect("first safety dispatch timed out");
        assert_eq!(first.state, ExecutionState::Failed);

        // A leaked safety permit would leave this second dispatch waiting
        // forever.  The timeout makes permit release an explicit invariant.
        let second = tokio::time::timeout(
            Duration::from_secs(1),
            kernel.dispatch(request("trace-2", "action-2")),
        )
        .await
        .expect("safety permit was not released after a tool error");
        assert_eq!(second.state, ExecutionState::Failed);
        assert_eq!(calls.load(Ordering::Acquire), 2);
    }

    #[tokio::test]
    async fn safety_permit_is_held_until_aborted_dispatch_work_finishes() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![Arc::new(BlockingSafetyTool {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            })],
            PolicyGate::default(),
        ));
        let request = |trace_id: &'static str, action_id: &'static str| {
            ExecutionRequest::new(
                trace_id,
                "stop robot",
                Action::new(
                    action_id,
                    ActionKind::Custom("blocking_safety".to_string()),
                    "blocking_safety",
                    serde_json::json!({}),
                ),
            )
        };

        let first_kernel = Arc::clone(&kernel);
        let first =
            tokio::spawn(
                async move { first_kernel.dispatch(request("trace-1", "action-1")).await },
            );
        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("first safety dispatch never reached the tool");
        first.abort();
        assert!(
            first.await.is_err(),
            "aborted dispatch unexpectedly completed"
        );
        assert_eq!(kernel.safety_action_slots.available_permits(), 0);

        let second_kernel = Arc::clone(&kernel);
        let second =
            tokio::spawn(
                async move { second_kernel.dispatch(request("trace-2", "action-2")).await },
            );
        tokio::task::yield_now().await;
        assert!(
            !second.is_finished(),
            "the still-running action must retain its permit"
        );
        release.add_permits(1);
        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("safety permit was not released after the first work ended");
        release.add_permits(1);
        assert_eq!(
            second.await.expect("second safety task").state,
            ExecutionState::Succeeded
        );
    }

    #[tokio::test]
    async fn confirmation_required_until_kernel_dispatches_confirmed_request() {
        let kernel =
            ExecutionKernel::with_tools(vec![Arc::new(ConfirmTool)], PolicyGate::default());
        let action = Action::new(
            "a1",
            ActionKind::Custom("confirm_tool".to_string()),
            "confirm_tool",
            serde_json::json!({}),
        );

        let denied = kernel
            .dispatch(ExecutionRequest::new("trace", "goal", action.clone()))
            .await;
        assert_eq!(denied.state, ExecutionState::Denied);
        assert!(matches!(denied.decision, PolicyDecision::Confirm { .. }));

        let allowed = kernel
            .dispatch_confirmed(ExecutionRequest::new("trace", "goal", action))
            .await;
        assert_eq!(allowed.state, ExecutionState::Succeeded);
        assert_eq!(allowed.output, claw_api::ToolOutput::text("confirmed"));
    }

    #[tokio::test]
    async fn confirmation_lifecycle_is_emitted_by_the_kernel() {
        let kernel =
            ExecutionKernel::with_tools(vec![Arc::new(ConfirmTool)], PolicyGate::default());
        let mut events = kernel.subscribe();
        let request = ExecutionRequest::new(
            "trace",
            "goal",
            Action::new(
                "a1",
                ActionKind::Custom("confirm_tool".to_string()),
                "confirm_tool",
                serde_json::json!({}),
            ),
        );

        kernel.dispatch(request.clone()).await;
        assert!(matches!(
            events.recv().await,
            Ok(ExecutionEvent::ConfirmationRequested { .. })
        ));

        kernel.dispatch_confirmed(request).await;
        assert!(matches!(
            events.recv().await,
            Ok(ExecutionEvent::Failed { .. })
        ));
        assert!(matches!(
            events.recv().await,
            Ok(ExecutionEvent::ConfirmationApproved { .. })
        ));
    }

    #[tokio::test]
    async fn cleanup_removes_expired_sessions() {
        let kernel = test_kernel_with_expiry(Duration::from_millis(1), 1000);
        let request = ExecutionRequest::new(
            "trace",
            "goal",
            Action::new(
                "a1",
                ActionKind::Custom("echo".to_string()),
                "echo",
                serde_json::json!({"text": "hello"}),
            ),
        );

        let result = kernel.dispatch(request).await;
        assert_eq!(result.state, ExecutionState::Succeeded);
        assert!(kernel.session("trace").await.is_some());

        tokio::time::sleep(Duration::from_millis(2)).await;

        kernel.cleanup_expired_sessions().await;
        assert!(kernel.session("trace").await.is_none());
    }

    #[tokio::test]
    async fn lru_eviction_respects_max_sessions() {
        // Create kernel with low max_sessions to test eviction.
        let registry = ToolRegistry::with_tools(vec![Arc::new(EchoTool)]);
        let (events, _) = broadcast::channel(256);
        let sessions = Arc::new(DashMap::new());
        let lru_index = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
        let next_tick = Arc::new(AtomicU64::new(1));
        let max_sessions = 1000;

        let kernel = ExecutionKernel {
            registry: Arc::new(registry),
            policy: PolicyGate::default(),
            admission: Arc::new(crate::budget::AdmissionBudget::new(8, 16).unwrap()),
            sessions: Arc::clone(&sessions),
            events,
            dispatch_count: Arc::new(AtomicU64::new(0)),
            max_sessions,
            session_expiry: Duration::from_secs(3600),
            next_tick: Arc::clone(&next_tick),
            lru_index: Arc::clone(&lru_index),
            accepting: Arc::new(AtomicBool::new(true)),
            dispatch_gate: Arc::new(RwLock::new(())),
            tool_global_slots: Arc::new(Semaphore::new(4)),
            tool_slots: Arc::new(DashMap::new()),
            tool_wait_slots: Arc::new(Semaphore::new(16)),
            tool_resources: Arc::new(HashMap::new()),
            physical_resources: Arc::new(HashMap::new()),
            physical_unavailable: Arc::new(AtomicBool::new(false)),
            effects_unavailable: Arc::new(StdMutex::new(false)),
            recovery_query_slots: Arc::new(Semaphore::new(1)),
            tool_health: Arc::new(HashMap::new()),
            recovery_store: Arc::new(StdMutex::new(None)),
            safety_action_slots: Arc::new(Semaphore::new(1)),
            safety_wait_slots: Arc::new(Semaphore::new(1)),
            safety_tool_slots: Arc::new(DashMap::new()),
            _cleanup_stop: tokio::sync::watch::channel(()).0,
        };

        // Directly insert 2000 sessions with staggered last_activity and LRU index.
        {
            let mut lru = lru_index.write().expect("lru lock poisoned");
            for i in 0..2000_u64 {
                let tick = next_tick.fetch_add(1, Ordering::Relaxed);
                let key = format!("trace-{i}");
                let mut session = RunSession::new(key.clone(), "goal", tick);
                session.last_activity = Instant::now() - Duration::from_secs(2000 - i);
                lru.insert(tick, key.clone());
                sessions.insert(key, session);
            }
        }
        assert_eq!(sessions.len(), 2000);

        // Trigger eviction via dispatch (which calls ensure_session_and_evict).
        let request = ExecutionRequest::new(
            "trace-1999",
            "goal",
            Action::new(
                "evict-trigger",
                ActionKind::Custom("echo".to_string()),
                "echo",
                serde_json::json!({"text": "trigger"}),
            ),
        );
        kernel.dispatch(request).await;

        assert!(
            sessions.len() <= 1000,
            "sessions {} should be <= 1000",
            sessions.len()
        );

        // The most-recently-active sessions should survive.
        assert!(sessions.contains_key("trace-1999"));
        assert!(sessions.contains_key("trace-1001"));
        // The oldest sessions should have been evicted.
        assert!(!sessions.contains_key("trace-0"));
        assert!(!sessions.contains_key("trace-999"));
    }

    #[tokio::test]
    async fn expired_sessions_removed_after_configured_expiry() {
        let kernel = test_kernel_with_expiry(Duration::from_millis(1), 1000);

        // Create expired sessions first, wait past the configured expiry, then
        // create fresh sessions that must survive cleanup.
        for i in 0..3 {
            let request = ExecutionRequest::new(
                format!("trace-{i}"),
                "goal",
                Action::new(
                    format!("a-{i}"),
                    ActionKind::Custom("echo".to_string()),
                    "echo",
                    serde_json::json!({"text": "hello"}),
                ),
            );
            kernel.dispatch(request).await;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;

        for i in 3..5 {
            let request = ExecutionRequest::new(
                format!("trace-{i}"),
                "goal",
                Action::new(
                    format!("a-{i}"),
                    ActionKind::Custom("echo".to_string()),
                    "echo",
                    serde_json::json!({"text": "hello"}),
                ),
            );
            kernel.dispatch(request).await;
        }
        assert_eq!(kernel.sessions.len(), 5);

        kernel.cleanup_expired_sessions().await;

        assert_eq!(kernel.sessions.len(), 2);
        assert!(kernel.session("trace-0").await.is_none());
        assert!(kernel.session("trace-1").await.is_none());
        assert!(kernel.session("trace-2").await.is_none());
        assert!(kernel.session("trace-3").await.is_some());
        assert!(kernel.session("trace-4").await.is_some());
    }

    #[tokio::test]
    async fn session_count_never_exceeds_max() {
        let kernel = ExecutionKernel::with_tools(vec![Arc::new(EchoTool)], PolicyGate::default());

        // Create 2000 sessions via dispatch (each gets unique trace_id).
        for i in 0..2000 {
            let request = ExecutionRequest::new(
                format!("trace-{i}"),
                "goal",
                Action::new(
                    format!("a-{i}"),
                    ActionKind::Custom("echo".to_string()),
                    "echo",
                    serde_json::json!({"text": "hello"}),
                ),
            );
            kernel.dispatch(request).await;
        }

        // After dispatching 2000, evict_lru_sessions keeps it <= max_sessions.
        let count = kernel.sessions.len();
        assert!(
            count <= 1000,
            "session count {count} should be <= 1000 after 2000 dispatches"
        );
    }
}
