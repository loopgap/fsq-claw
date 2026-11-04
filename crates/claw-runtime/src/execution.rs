//! Execution kernel for authorized, observable tool dispatch.

use chrono::{DateTime, Utc};
use claw_api::{
    ActionPlan, ClawError, ExecutionEvent, ExecutionRequest, ExecutionResult, ExecutionState,
    ExecutionStep, PolicyDecision, Tool,
};
use claw_tools::{PolicyGate, ToolProfile, ToolRegistry};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, RwLock, Semaphore, broadcast, watch};

const SAFETY_ACTION_LANE_CAPACITY: usize = 1;

/// Runtime profile for deployment-specific defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeProfile {
    #[default]
    PcAgent,
    EmbeddedAgent,
}

impl RuntimeProfile {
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

/// Owned global and per-tool permits for one dispatch.
pub(crate) struct ToolPermit {
    _global: OwnedSemaphorePermit,
    _per_tool: OwnedSemaphorePermit,
}

/// Kernel that owns tool authorization, dispatch, sessions, and events.
#[derive(Clone)]
pub struct ExecutionKernel {
    registry: Arc<ToolRegistry>,
    policy: PolicyGate,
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
    tool_slots: Arc<DashMap<String, Arc<Semaphore>>>,
    /// One reserved lane for actions whose only purpose is reducing physical
    /// risk (for example, a robot stop).  Ordinary tools never acquire this
    /// semaphore, so a saturated normal lane cannot starve a safety action.
    safety_action_slots: Arc<Semaphore>,
    /// Per-tool permits for the reserved safety lane.  The map is populated
    /// from the fixed registry at construction time; it is never keyed by
    /// request IDs and therefore cannot grow with dispatch volume.
    safety_tool_slots: Arc<DashMap<String, Arc<Semaphore>>>,
    /// The last kernel clone closes this sender, allowing the cleanup task to
    /// exit instead of surviving as an unowned detached task.
    _cleanup_stop: watch::Sender<()>,
}

impl ExecutionKernel {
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
        for name in registry.names() {
            if let Some(tool) = registry.get(&name) {
                tool_slots.insert(
                    name.clone(),
                    Arc::new(Semaphore::new(tool.limits().max_concurrency.max(1))),
                );
                // Keep a fixed one-entry-per-registered-tool safety lane.  A
                // concrete invocation decides whether it uses this lane from
                // ToolSemantics, while preallocation prevents request-driven
                // semaphore-map growth.
                safety_tool_slots
                    .insert(name, Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)));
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
            safety_action_slots: Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)),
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
        let safety_capped = Arc::new(DashMap::new());
        for name in self.registry.names() {
            safety_capped.insert(name, Arc::new(Semaphore::new(SAFETY_ACTION_LANE_CAPACITY)));
        }
        self.safety_tool_slots = safety_capped;
        self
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
        self.dispatch_inner(request, false, None).await
    }

    /// Dispatch one request after a trusted presentation layer confirmed it.
    ///
    /// The policy is always re-evaluated immediately before execution.
    pub async fn dispatch_confirmed(&self, request: ExecutionRequest) -> ExecutionResult {
        self.dispatch_inner(request, true, None).await
    }

    /// Acquire permits using argument-sensitive recovery semantics.  This is
    /// used by direct/compat dispatch and by GraphRunner, where a single
    /// registered tool (such as `robot_control`) can expose both normal and
    /// safety actions. Action execution must use this method so a safety action
    /// cannot be routed through the ordinary lane.
    pub(crate) async fn acquire_tool_permit_for(
        &self,
        tool_name: &str,
        arguments: &serde_json::Value,
    ) -> claw_api::Result<ToolPermit> {
        let tool = self
            .registry
            .get(tool_name)
            .ok_or_else(|| ClawError::Tool(format!("tool '{tool_name}' not found")))?;
        self.acquire_tool_permit_inner(tool_name, tool.semantics_for(arguments).safety_action)
            .await
    }

    async fn acquire_tool_permit_inner(
        &self,
        tool_name: &str,
        safety_action: bool,
    ) -> claw_api::Result<ToolPermit> {
        let tool = self
            .registry
            .get(tool_name)
            .ok_or_else(|| ClawError::Tool(format!("tool '{tool_name}' not found")))?;
        let global = if safety_action {
            Arc::clone(&self.safety_action_slots)
        } else {
            Arc::clone(&self.tool_global_slots)
        }
        .acquire_owned()
        .await
        .map_err(|_| ClawError::ResourceLimit("tool concurrency gate closed".to_string()))?;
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
                .entry(tool_name.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(tool.limits().max_concurrency.max(1))))
                .clone()
        };
        let tool_permit = per_tool
            .acquire_owned()
            .await
            .map_err(|_| ClawError::ResourceLimit("tool concurrency gate closed".to_string()))?;
        Ok(ToolPermit {
            _global: global,
            _per_tool: tool_permit,
        })
    }

    pub(crate) async fn dispatch_with_permit(
        &self,
        request: ExecutionRequest,
        confirmed: bool,
        permit: ToolPermit,
    ) -> ExecutionResult {
        self.dispatch_inner(request, confirmed, Some(permit)).await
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
    ) -> ExecutionResult {
        let _dispatch_guard = self.dispatch_gate.read().await;
        // Ensure session exists and evict LRU sessions in a single lock acquisition.
        self.ensure_session_and_evict(&request).await;
        self.dispatch_count.fetch_add(1, Ordering::Relaxed);
        let decision = if self.accepting.load(Ordering::SeqCst) {
            self.pre_authorize(&request)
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

            let permit = match permit {
                Some(permit) => permit,
                None => match self
                    .acquire_tool_permit_for(&request.action.name, &request.action.arguments)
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
                            output: String::new(),
                            output_summary: error.to_string(),
                            raw_output_truncated: false,
                            error: Some(error.to_string()),
                            metrics: claw_api::ToolMetrics::default(),
                            next_steps: Vec::new(),
                        };
                    }
                },
            };
            // A Started event is a proof that both global and per-tool
            // permits were acquired. This ordering prevents a consumer from
            // observing an execution that has not yet been admitted.
            self.emit(ExecutionEvent::Started {
                trace_id: trace_id.clone(),
                action_id: action_id.clone(),
                tool_name: request.action.name.clone(),
                at: Utc::now(),
            });
            let started_at = Utc::now();
            // Pass by reference — no deep clone of the full request.
            let result = self
                .registry
                .dispatch_with_decision(&request, decision.clone(), confirmed, &self.policy)
                .await;
            drop(permit);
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
        self.emit(ExecutionEvent::Planned {
            trace_id: plan.id.clone(),
            goal: plan.goal.clone(),
            at: Utc::now(),
        });

        let mut results = Vec::with_capacity(plan.actions.len());
        for action in plan.actions {
            let request = ExecutionRequest::new(plan.id.clone(), plan.goal.clone(), action);
            let result = self.dispatch(request).await;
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

    fn pre_authorize(&self, request: &ExecutionRequest) -> PolicyDecision {
        self.registry.get(&request.action.name).map_or_else(
            || PolicyDecision::Deny {
                reason: format!("tool '{}' not found", request.action.name),
            },
            |tool| {
                self.policy
                    .evaluate(tool.as_ref(), &request.action.arguments)
            },
        )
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

    #[async_trait]
    impl Tool for EchoTool {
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
            safety_action_slots: Arc::new(Semaphore::new(1)),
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
    async fn safety_permit_is_released_when_dispatch_is_aborted() {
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

        let second_kernel = Arc::clone(&kernel);
        let second =
            tokio::spawn(
                async move { second_kernel.dispatch(request("trace-2", "action-2")).await },
            );
        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("safety permit was not released after dispatch abort");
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
        assert_eq!(allowed.output, "confirmed");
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
            safety_action_slots: Arc::new(Semaphore::new(1)),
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
