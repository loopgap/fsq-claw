//! Immutable runtime snapshots and atomic configuration activation.

use crate::{
    Agent, AgentConfig, AgentToolCatalog, AgentToolProfile, CheckpointManager, ExecutionKernel,
    GraphRunner, ModelContextBudget, RuntimeProfile,
};
use claw_api::{ClawError, ConfigUpdateResult, ModelRole, Provider, Tool};
use claw_config::constants::EMBEDDED_MAX_TOOL_CONCURRENCY;
use claw_config::{Config, ConfigPatch};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::time::{Duration, timeout};

/// Provider construction is owned by the host binary so minimal builds do not
/// need to depend on every cloud provider implementation.
pub type ProviderFactory =
    Arc<dyn Fn(&Config) -> Result<Arc<dyn Provider>, ClawError> + Send + Sync>;

/// Immutable bindings shared by every request lease.
#[derive(Clone)]
pub struct RuntimeBindings {
    kernel: Arc<ExecutionKernel>,
    graph_runner: Arc<GraphRunner>,
    checkpoint_manager: Arc<CheckpointManager>,
    memory: Arc<dyn claw_api::Memory>,
    // Retain host-provided handles for the lifetime of these bindings. The
    // graph's registry is authoritative for declarations and dispatch.
    _tools: Vec<Arc<dyn Tool>>,
    profile: RuntimeProfile,
    tool_profile: AgentToolProfile,
    workspace_root: Option<Arc<RwLock<PathBuf>>>,
    task_version_clock: Option<Arc<crate::TaskVersionClock>>,
    extension_socket: Option<PathBuf>,
    extension_manifest: Option<claw_api::extension::ExtensionManifest>,
    media: Option<Arc<crate::media::MediaStore>>,
}

impl RuntimeBindings {
    #[must_use]
    pub fn new(
        kernel: Arc<ExecutionKernel>,
        graph_runner: Arc<GraphRunner>,
        checkpoint_manager: Arc<CheckpointManager>,
        memory: Arc<dyn claw_api::Memory>,
        tools: Vec<Arc<dyn Tool>>,
        profile: RuntimeProfile,
    ) -> Self {
        Self {
            kernel,
            graph_runner,
            checkpoint_manager,
            memory,
            _tools: tools,
            profile,
            tool_profile: AgentToolProfile::all(),
            workspace_root: None,
            task_version_clock: None,
            extension_socket: None,
            extension_manifest: None,
            media: None,
        }
    }

    /// Attach the volatile per-thread request version clock assembled by
    /// `RuntimeServices`. Agents built from these bindings read it when a
    /// skill model call must detect a newer claim on the same thread.
    #[must_use]
    pub(crate) fn with_task_version_clock(mut self, clock: Arc<crate::TaskVersionClock>) -> Self {
        self.task_version_clock = Some(clock);
        self
    }

    pub(crate) fn with_media_store(mut self, media: Arc<crate::media::MediaStore>) -> Self {
        self.media = Some(media);
        self
    }

    /// Attach the shared sandbox root assembled by `RuntimeServices`.
    #[must_use]
    pub fn with_workspace_root(mut self, workspace_root: Arc<RwLock<PathBuf>>) -> Self {
        self.workspace_root = Some(workspace_root);
        self
    }

    #[cfg(all(feature = "robot", unix))]
    pub(crate) fn with_extension_socket(mut self, socket: Option<PathBuf>) -> Self {
        self.extension_socket = socket;
        self
    }

    /// Attach the manifest self-reported by the installed extension. The host
    /// never infers health/motion capability from a registered tool.
    #[cfg(all(feature = "robot", unix))]
    pub(crate) fn with_extension_manifest(
        mut self,
        manifest: Option<claw_api::extension::ExtensionManifest>,
    ) -> Self {
        self.extension_manifest = manifest;
        self
    }

    /// Publish a workspace root after its configuration layer has been
    /// persisted. Poison recovery keeps durable configuration and the active
    /// execution sandbox aligned even after a prior lock failure.
    pub fn update_workspace_root(&self, workspace_root: PathBuf) {
        if let Some(shared) = &self.workspace_root {
            match shared.write() {
                Ok(mut current) => *current = workspace_root,
                Err(poisoned) => *poisoned.into_inner() = workspace_root,
            }
        }
    }

    /// Set the default agent-local tool profile for future leases.
    ///
    /// The snapshot validates this profile against its host-owned catalog.
    #[must_use]
    pub fn with_tool_profile(mut self, tool_profile: AgentToolProfile) -> Self {
        self.tool_profile = tool_profile;
        self
    }

    /// Build an agent from one immutable lease. No presentation layer needs to
    /// mutate provider or model state after this boundary.
    pub fn bind_agent(
        &self,
        provider: Arc<dyn Provider>,
        config: AgentConfig,
    ) -> Result<Agent, ClawError> {
        let catalog = self.resolve_catalog(&config)?;
        self.bind_with_catalog(provider, config, catalog)
    }

    fn resolve_catalog(&self, config: &AgentConfig) -> Result<AgentToolCatalog, ClawError> {
        AgentToolCatalog::resolve(
            &self.graph_runner,
            self.tool_profile.clone(),
            config.skill_guidance,
        )
    }

    fn bind_with_catalog(
        &self,
        provider: Arc<dyn Provider>,
        config: AgentConfig,
        catalog: AgentToolCatalog,
    ) -> Result<Agent, ClawError> {
        let agent = Agent::from_graph(provider, config, Arc::clone(&self.graph_runner), catalog);
        let agent = match self.profile {
            RuntimeProfile::PcAgent => agent,
            RuntimeProfile::EmbeddedAgent => agent.constrain_for_embedded(),
        };
        let mut agent = agent
            .with_memory(Arc::clone(&self.memory))
            .bind_durable_checkpoints(Arc::clone(&self.checkpoint_manager))?;
        if let Some(media) = &self.media {
            agent.media_store = Some(Arc::clone(media));
        }
        let agent = match self.task_version_clock.as_ref() {
            Some(clock) => agent.with_task_version_clock(Arc::clone(clock)),
            None => agent,
        };
        Ok(agent)
    }
}

/// The complete immutable execution configuration used by a request.
pub struct RuntimeSnapshot {
    pub generation: u64,
    pub fingerprint: String,
    pub config: Arc<Config>,
    pub provider: Arc<dyn Provider>,
    pub agent_config: AgentConfig,
    pub runtime_bindings: Arc<RuntimeBindings>,
    default_catalog: AgentToolCatalog,
    default_model_context: ModelContextBudget,
}

impl RuntimeSnapshot {
    /// Fixed costs derived once from this snapshot's actual default Agent binding.
    #[must_use]
    pub fn default_model_context(&self) -> ModelContextBudget {
        self.default_model_context
    }

    pub(crate) fn skill_templates(&self) -> &[claw_api::SkillTemplate] {
        self.runtime_bindings.graph_runner.skill_templates()
    }
    /// Describe the extension manifest self-reported for this immutable snapshot.
    #[must_use]
    pub fn extension_manifest(&self) -> Option<&claw_api::extension::ExtensionManifest> {
        self.runtime_bindings.extension_manifest.as_ref()
    }

    fn new(
        generation: u64,
        config: Config,
        provider: Arc<dyn Provider>,
        runtime_bindings: Arc<RuntimeBindings>,
    ) -> Result<Self, ClawError> {
        if !Arc::ptr_eq(
            &runtime_bindings.kernel,
            runtime_bindings.graph_runner.kernel(),
        ) {
            return Err(ClawError::Execution(
                "runtime bindings must share one execution kernel".into(),
            ));
        }
        let agent_config = agent_config_for(&config, runtime_bindings.profile);
        let default_catalog = runtime_bindings.resolve_catalog(&agent_config)?;
        let default_model_context = runtime_bindings
            .bind_with_catalog(
                Arc::clone(&provider),
                agent_config.clone(),
                default_catalog.clone(),
            )?
            .model_context_budget()?;
        let fingerprint =
            fingerprint_for(&config, provider.as_ref(), &agent_config, &runtime_bindings)?;
        Ok(Self {
            generation,
            fingerprint,
            config: Arc::new(config),
            provider,
            agent_config,
            runtime_bindings,
            default_catalog,
            default_model_context,
        })
    }
}

/// A request-owned reference to a stable runtime snapshot.
pub struct RuntimeLease {
    snapshot: Arc<RuntimeSnapshot>,
    active_leases: Arc<AtomicUsize>,
    drain_notify: Arc<Notify>,
}

impl Clone for RuntimeLease {
    fn clone(&self) -> Self {
        self.active_leases.fetch_add(1, Ordering::AcqRel);
        Self {
            snapshot: Arc::clone(&self.snapshot),
            active_leases: Arc::clone(&self.active_leases),
            drain_notify: Arc::clone(&self.drain_notify),
        }
    }
}

impl Drop for RuntimeLease {
    fn drop(&mut self) {
        if self.active_leases.fetch_sub(1, Ordering::AcqRel) == 1 {
            // `notify_one` retains a permit when the drain waiter has not
            // registered yet. `notify_waiters` can lose the final wake-up in
            // that check-then-await window and force a false timeout.
            self.drain_notify.notify_one();
        }
    }
}

impl RuntimeLease {
    #[must_use]
    pub fn snapshot(&self) -> &Arc<RuntimeSnapshot> {
        &self.snapshot
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.snapshot.generation
    }

    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.snapshot.fingerprint
    }

    pub fn bind_agent(&self) -> Result<Agent, ClawError> {
        let mut agent = self.snapshot.runtime_bindings.bind_with_catalog(
            Arc::clone(&self.snapshot.provider),
            self.snapshot.agent_config.clone(),
            self.snapshot.default_catalog.clone(),
        )?;
        // The controller is the only authority that can associate a request
        // with an immutable runtime snapshot. Keep this value outside the
        // model-visible request and pass it through the durable execution
        // context; RobotTool uses it for V2 envelopes and fails closed when
        // it is absent.
        agent.set_trusted_snapshot_fingerprint(self.snapshot.fingerprint.clone());
        Ok(agent)
    }
}

/// A validated candidate that has not yet become active.
pub struct PreparedSnapshot {
    base_generation: u64,
    base_epoch: u64,
    base_fingerprint: String,
    patch: ConfigPatch,
    snapshot: Arc<RuntimeSnapshot>,
}

impl PreparedSnapshot {
    /// Complete source and candidate identities for a reviewed application.
    #[must_use]
    pub(crate) fn fingerprints(&self) -> (&str, &str) {
        (&self.base_fingerprint, &self.snapshot.fingerprint)
    }
}

/// Errors from prepare/activate are explicit so hosts can distinguish invalid
/// input, provider construction failure, persistence failure, and conflicts.
#[derive(Debug, Error)]
pub enum RuntimeControllerError {
    #[error(transparent)]
    Claw(#[from] ClawError),
    #[error("runtime snapshot lock is poisoned")]
    Poisoned,
    #[error("configuration update raced with another activation (generation {generation})")]
    Conflict { generation: u64 },
    #[error("runtime controller is closed")]
    Closed,
    #[error("runtime snapshot '{fingerprint}' is no longer available")]
    SnapshotNotFound { fingerprint: String },
}

/// Coordinates immutable snapshots without changing an active request.
pub struct RuntimeController {
    active: RwLock<Arc<RuntimeSnapshot>>,
    config_path: PathBuf,
    provider_factory: ProviderFactory,
    activation: Mutex<()>,
    history: std::sync::Mutex<VecDeque<Arc<RuntimeSnapshot>>>,
    closed: AtomicBool,
    /// Incremented after every persisted activation, including a deferred
    /// (restart-required) save that leaves the active snapshot unchanged.
    /// `activate` compares it with the candidate's base epoch so two patches
    /// prepared from the same generation cannot silently overwrite each other.
    write_epoch: AtomicU64,
    active_leases: Arc<AtomicUsize>,
    drain_notify: Arc<Notify>,
}

impl RuntimeController {
    /// Construct the initial immutable execution snapshot over the host's shared bindings.
    ///
    /// # Errors
    /// Rejects inconsistent kernels or configuration and contract data that cannot be encoded.
    pub fn new(
        config_path: impl Into<PathBuf>,
        config: Config,
        provider: Arc<dyn Provider>,
        bindings: Arc<RuntimeBindings>,
        provider_factory: ProviderFactory,
    ) -> Result<Self, ClawError> {
        let snapshot = Arc::new(RuntimeSnapshot::new(0, config, provider, bindings)?);
        let mut history = VecDeque::new();
        history.push_back(Arc::clone(&snapshot));
        Ok(Self {
            active: RwLock::new(snapshot),
            config_path: config_path.into(),
            provider_factory,
            activation: Mutex::new(()),
            history: std::sync::Mutex::new(history),
            closed: AtomicBool::new(false),
            write_epoch: AtomicU64::new(0),
            active_leases: Arc::new(AtomicUsize::new(0)),
            drain_notify: Arc::new(Notify::new()),
        })
    }

    #[must_use]
    pub fn current(&self) -> Arc<RuntimeSnapshot> {
        match self.active.read() {
            Ok(snapshot) => Arc::clone(&snapshot),
            Err(poisoned) => Arc::clone(poisoned.get_ref()),
        }
    }

    /// Prepare a provider and immutable snapshot without changing active state.
    pub async fn prepare(
        &self,
        patch: ConfigPatch,
    ) -> Result<PreparedSnapshot, RuntimeControllerError> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RuntimeControllerError::Closed);
        }
        let current = self.current();
        let candidate = current.config.patched(&patch)?;
        if patch.workspace.is_some()
            && candidate.workspace.root != current.config.workspace.root
            && self.active_lease_count() > 0
        {
            return Err(RuntimeControllerError::Claw(ClawError::Config(
                "workspace cannot change while a run is active; wait for it to finish".to_string(),
            )));
        }
        let provider = (self.provider_factory)(&candidate)?;
        let snapshot = Arc::new(RuntimeSnapshot::new(
            current.generation + 1,
            candidate,
            provider,
            Arc::clone(&current.runtime_bindings),
        )?);
        Ok(PreparedSnapshot {
            base_generation: current.generation,
            base_epoch: self.write_epoch.load(Ordering::Acquire),
            base_fingerprint: current.fingerprint.clone(),
            patch,
            snapshot,
        })
    }

    /// Persist the patch, publishing it only when its fields are hot-applicable.
    pub async fn activate(
        &self,
        prepared: PreparedSnapshot,
    ) -> Result<ConfigUpdateResult, RuntimeControllerError> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RuntimeControllerError::Closed);
        }
        let _activation = self
            .activation
            .lock()
            .map_err(|_| RuntimeControllerError::Poisoned)?;
        if self.closed.load(Ordering::Acquire) {
            return Err(RuntimeControllerError::Closed);
        }
        // Serialize the workspace check with lease registration before persisting.
        let mut active = self
            .active
            .write()
            .map_err(|_| RuntimeControllerError::Poisoned)?;
        let current = Arc::clone(&active);
        if current.generation != prepared.base_generation
            || self.write_epoch.load(Ordering::Acquire) != prepared.base_epoch
        {
            return Err(RuntimeControllerError::Conflict {
                generation: current.generation,
            });
        }
        if prepared.patch.workspace.is_some()
            && prepared.snapshot.config.workspace.root != current.config.workspace.root
            && self.active_lease_count() > 0
        {
            return Err(RuntimeControllerError::Claw(ClawError::Config(
                "workspace cannot change while a run is active; wait for it to finish".to_string(),
            )));
        }
        Config::save_patch(&self.config_path, &prepared.patch)?;
        // A saved patch (published or deferred) invalidates candidates
        // prepared before it, so stale prepared snapshots cannot silently
        // overwrite fields saved by an earlier deferred activation.
        self.write_epoch.fetch_add(1, Ordering::AcqRel);
        if patch_requires_restart(&prepared.patch) {
            return Ok(ConfigUpdateResult {
                generation: current.generation,
                fingerprint: current.fingerprint.clone(),
                changed_fields: changed_fields(&prepared.patch),
                active_for_new_requests: false,
                restart_required: true,
            });
        }
        if prepared
            .patch
            .workspace
            .as_ref()
            .is_some_and(|workspace| workspace.root.is_some())
        {
            let root = prepared.snapshot.config.workspace.root.clone();
            prepared
                .snapshot
                .runtime_bindings
                .update_workspace_root(root);
        }
        let result = ConfigUpdateResult {
            generation: prepared.snapshot.generation,
            fingerprint: prepared.snapshot.fingerprint.clone(),
            changed_fields: changed_fields(&prepared.patch),
            active_for_new_requests: true,
            restart_required: false,
        };
        self.remember(Arc::clone(&current));
        self.remember(Arc::clone(&prepared.snapshot));
        *active = prepared.snapshot;
        Ok(result)
    }

    pub async fn lease(&self) -> Result<RuntimeLease, RuntimeControllerError> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(RuntimeControllerError::Closed);
        }
        self.active_leases.fetch_add(1, Ordering::AcqRel);
        if self.closed.load(Ordering::Acquire) {
            if self.active_leases.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.drain_notify.notify_one();
            }
            return Err(RuntimeControllerError::Closed);
        }
        Ok(RuntimeLease {
            snapshot: self.current(),
            active_leases: Arc::clone(&self.active_leases),
            drain_notify: Arc::clone(&self.drain_notify),
        })
    }

    /// Reacquire a recent snapshot for a pending durable continuation.
    pub fn lease_for(&self, fingerprint: &str) -> Result<RuntimeLease, RuntimeControllerError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(RuntimeControllerError::Closed);
        }
        // Match activate's active-before-history order and pin the workspace until counted.
        let active = self
            .active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let history = self
            .history
            .lock()
            .map_err(|_| RuntimeControllerError::Poisoned)?;
        let snapshot = history
            .iter()
            .find(|snapshot| snapshot.fingerprint == fingerprint)
            .cloned()
            .ok_or_else(|| RuntimeControllerError::SnapshotNotFound {
                fingerprint: fingerprint.to_string(),
            })?;
        if snapshot.config.workspace.root != active.config.workspace.root {
            return Err(RuntimeControllerError::SnapshotNotFound {
                fingerprint: fingerprint.to_string(),
            });
        }
        self.active_leases.fetch_add(1, Ordering::AcqRel);
        if self.closed.load(Ordering::Acquire) {
            if self.active_leases.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.drain_notify.notify_one();
            }
            return Err(RuntimeControllerError::Closed);
        }
        Ok(RuntimeLease {
            snapshot,
            active_leases: Arc::clone(&self.active_leases),
            drain_notify: Arc::clone(&self.drain_notify),
        })
    }

    pub fn close(&self) {
        match self.activation.lock() {
            Ok(_activation) => self.closed.store(true, Ordering::Release),
            Err(_poisoned) => self.closed.store(true, Ordering::Release),
        }
    }

    /// Stop new leases and wait for request-owned snapshots to be released.
    pub async fn drain(&self, wait: Duration) -> bool {
        self.close();
        if self.active_leases.load(Ordering::Acquire) == 0 {
            return true;
        }
        timeout(wait, async {
            loop {
                let notified = self.drain_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.active_leases.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok()
    }

    #[must_use]
    pub fn active_lease_count(&self) -> usize {
        self.active_leases.load(Ordering::Acquire)
    }

    fn remember(&self, snapshot: Arc<RuntimeSnapshot>) {
        let Ok(mut history) = self.history.lock() else {
            return;
        };
        history.retain(|entry| entry.fingerprint != snapshot.fingerprint);
        history.push_back(snapshot);
        while history.len() > 16 {
            history.pop_front();
        }
    }
}

fn agent_config_for(config: &Config, profile: RuntimeProfile) -> AgentConfig {
    let base = match profile {
        RuntimeProfile::PcAgent => AgentConfig::default(),
        RuntimeProfile::EmbeddedAgent => AgentConfig::for_embedded(),
    };
    let mut model_roles = base.model_roles.clone();
    if let Some(mut primary) = model_roles.get(ModelRole::Primary).cloned() {
        primary.model.clone_from(&config.agent.model);
        if let Err(error) = model_roles.insert(primary) {
            tracing::warn!(%error, "configured primary model was not admitted to role plan");
        }
    }
    let mut run_budget = base.run_budget;
    run_budget.max_provider_calls = base.max_iterations;
    // Preserve the bounded RunBudget defaults on PC.  The historical
    // `usize::MAX` AgentConfig values are presentation hints, not a safety
    // boundary and must never widen the durable run budget.
    run_budget.max_tool_calls = base
        .run_budget
        .max_tool_calls
        .min(base.max_tool_calls_per_turn.max(1));
    run_budget.max_concurrent_tools =
        config
            .tools
            .max_concurrency
            .max(1)
            .min(if profile == RuntimeProfile::EmbeddedAgent {
                EMBEDDED_MAX_TOOL_CONCURRENCY
            } else {
                base.run_budget.max_concurrent_tools
            });
    run_budget.max_duration_ms = u64::try_from(base.timeout.as_millis()).unwrap_or(u64::MAX);
    AgentConfig {
        model: Some(config.agent.model.clone()),
        temperature: Some(config.agent.temperature),
        top_p: if (config.agent.top_p - 1.0).abs() > f32::EPSILON {
            Some(config.agent.top_p)
        } else {
            None
        },
        frequency_penalty: (config.agent.frequency_penalty != 0.0)
            .then_some(config.agent.frequency_penalty),
        presence_penalty: (config.agent.presence_penalty != 0.0)
            .then_some(config.agent.presence_penalty),
        stop_sequences: config.agent.stop_sequences.clone(),
        request_timeout: Duration::from_secs(config.agent.request_timeout_secs),
        max_retries: config.agent.max_retries,
        max_concurrent_runs: profile.max_concurrent_runs(config.agent.max_concurrent_runs),
        max_tokens: config.agent.max_tokens,
        max_context_tokens: if config.agent.context_window == 0 {
            base.max_context_tokens
        } else {
            config.agent.context_window as usize
        },
        system_prompt: config.agent.system_prompt.clone(),
        stream: config.agent.stream,
        skill_guidance: config.agent.skill_guidance,
        model_roles,
        run_budget,
        ..base
    }
}

fn fingerprint_for(
    config: &Config,
    provider: &dyn Provider,
    agent_config: &AgentConfig,
    bindings: &RuntimeBindings,
) -> Result<String, ClawError> {
    let mut writer = Sha256::new();
    writer.update(b"runtime-snapshot-v3\0");
    // Secrets affect identity, but only their digest leaves this serializer.
    serde_json::to_writer(
        &mut writer,
        &(
            config,
            agent_config.max_context_tokens,
            provider.name(),
            provider.resource_identity(),
            provider.capabilities(),
            provider.supports_bounded_io(),
            provider.supports_request_cancellation(),
            bindings.profile,
            &bindings.tool_profile,
            bindings.kernel.binding_fingerprint()?,
        ),
    )
    .map_err(|error| ClawError::Config(format!("snapshot identity cannot be encoded: {error}")))?;
    if let Some(socket) = &bindings.extension_socket {
        writer.update(b"\0extension-health-socket\0");
        writer.update(socket.as_os_str().as_encoded_bytes());
    }
    Ok(format!("sha256:{:x}", writer.finalize()))
}

/// Fields whose shared runtime capacity is assembled once at startup. A patch
/// that mentions any of them is persisted as a whole and deferred to the next
/// restart; see `docs/CLAW_RUNTIME_ARCHITECTURE.md` §2.1.
fn patch_requires_restart(patch: &ConfigPatch) -> bool {
    patch
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.max_outstanding_runs.is_some())
        || patch
            .agent
            .as_ref()
            .is_some_and(|agent| agent.max_concurrent_runs.is_some())
}

/// Configuration paths present in the complete patch. Paths are plain field
/// names; whether the whole patch is deferred is reported by
/// `ConfigUpdateResult`.
fn changed_fields(patch: &ConfigPatch) -> Vec<String> {
    let mut fields = Vec::new();
    if let Some(runtime) = &patch.runtime {
        if runtime.max_outstanding_runs.is_some() {
            fields.push("runtime.max_outstanding_runs".to_string());
        }
        if runtime.terminal_retention_days.is_some() {
            fields.push("runtime.terminal_retention_days".to_string());
        }
        if runtime.max_terminal_requests.is_some() {
            fields.push("runtime.max_terminal_requests".to_string());
        }
    }
    if let Some(agent) = &patch.agent {
        if agent.model.is_some() {
            fields.push("agent.model".to_string());
        }
        if agent.stream.is_some() {
            fields.push("agent.stream".to_string());
        }
        if agent.skill_guidance.is_some() {
            fields.push("agent.skill_guidance".to_string());
        }
        if agent.top_p.is_some() {
            fields.push("agent.top_p".to_string());
        }
        if agent.frequency_penalty.is_some() {
            fields.push("agent.frequency_penalty".to_string());
        }
        if agent.presence_penalty.is_some() {
            fields.push("agent.presence_penalty".to_string());
        }
        if agent.stop_sequences.is_some() {
            fields.push("agent.stop_sequences".to_string());
        }
        if agent.request_timeout_secs.is_some() {
            fields.push("agent.request_timeout_secs".to_string());
        }
        if agent.max_retries.is_some() {
            fields.push("agent.max_retries".to_string());
        }
        if agent.max_concurrent_runs.is_some() {
            fields.push("agent.max_concurrent_runs".to_string());
        }
    }
    if let Some(tui) = &patch.tui {
        if tui.theme.is_some() {
            fields.push("tui.theme".to_string());
        }
        if tui.show_timestamps.is_some() {
            fields.push("tui.show_timestamps".to_string());
        }
        if tui.compact_mode.is_some() {
            fields.push("tui.compact_mode".to_string());
        }
    }
    if let Some(gui) = &patch.gui {
        if gui.font_size.is_some() {
            fields.push("gui.font_size".to_string());
        }
        if gui.sidebar_width.is_some() {
            fields.push("gui.sidebar_width".to_string());
        }
        if gui.locale.is_some() {
            fields.push("gui.locale".to_string());
        }
    }
    if let Some(workspace) = &patch.workspace {
        if workspace.root.is_some() {
            fields.push("workspace.root".to_string());
        }
        if workspace.managed_roots.is_some() {
            fields.push("workspace.managed_roots".to_string());
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuntimeServices;
    use async_trait::async_trait;
    use claw_api::{ChatRequest, Response, Result, StreamChunk};
    use claw_config::{AgentConfigPatch, ConfigPatch};
    use futures::stream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    struct TestProvider;

    struct ResourceProvider(&'static str);
    #[async_trait]
    impl Provider for ResourceProvider {
        fn name(&self) -> &'static str {
            "test"
        }
        fn resource_identity(&self) -> String {
            self.0.into()
        }
        async fn is_available(&self) -> bool {
            true
        }
        async fn chat(&self, request: &ChatRequest) -> Result<Response> {
            TestProvider.chat(request).await
        }
        async fn stream_chat(
            &self,
            request: &ChatRequest,
        ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            TestProvider.stream_chat(request).await
        }
        async fn warmup(&self) -> Result<()> {
            Ok(())
        }
        async fn models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
    }

    #[async_trait]
    impl Provider for TestProvider {
        fn name(&self) -> &'static str {
            "test"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _request: &ChatRequest) -> Result<Response> {
            Ok(Response {
                content: Some("test".to_string()),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            })
        }

        async fn stream_chat(
            &self,
            _request: &ChatRequest,
        ) -> Result<Box<dyn futures::Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
            Ok(Box::new(stream::empty()))
        }

        async fn warmup(&self) -> Result<()> {
            Ok(())
        }

        async fn models(&self) -> Result<Vec<String>> {
            Ok(vec!["test".to_string()])
        }
    }

    #[tokio::test]
    async fn model_budget_snapshot_keeps_effective_values_and_original_lease() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.workspace.root = temp.path().into();
        config.workspace.memory_dir = temp.path().join("runtime");
        config.workspace.logs_dir = temp.path().join("logs");
        config.workspace.temp_dir = temp.path().join("temp");
        config.memory.path = temp.path().join("memory.db");
        config.agent.context_window = 8192;
        config.agent.max_tokens = 4096;
        config.agent.max_concurrent_runs = 4;
        config.runtime.resources.active_tasks = 8;
        let services = RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
            .await
            .unwrap();
        let mut profile = AgentToolProfile::all();
        profile.enabled_tools = Some(std::collections::BTreeSet::new());
        let controller = RuntimeController::new(
            temp.path().join("config.toml"),
            config.clone(),
            Arc::new(TestProvider),
            Arc::new(
                (*services.runtime_bindings())
                    .clone()
                    .with_tool_profile(profile),
            ),
            Arc::new(|_| Ok(Arc::new(TestProvider))),
        )
        .unwrap();
        let original = controller.lease().await.unwrap();
        assert_eq!(original.snapshot().config.agent.max_concurrent_runs, 4);
        assert_eq!(original.snapshot().agent_config.max_concurrent_runs, 1);
        let admission = services.kernel().admission_budget().snapshot();
        assert_eq!(admission.available_active, 1);
        let budget = original.snapshot().default_model_context();
        assert_eq!(budget.context_window, 4096);
        assert_eq!(budget.output_reserve, 2048);
        assert_eq!(original.snapshot().config.agent.context_window, 8192);
        assert_eq!(original.snapshot().config.agent.max_tokens, 4096);
        assert_eq!(
            original
                .bind_agent()
                .unwrap()
                .model_context_budget()
                .unwrap(),
            budget
        );
        config.agent.context_window = 2048;
        config.agent.max_tokens = 512;
        let later = RuntimeSnapshot::new(
            1,
            config,
            Arc::new(TestProvider),
            original.snapshot().runtime_bindings.clone(),
        )
        .unwrap();
        assert_eq!(later.default_model_context().context_window, 2048);
        assert_eq!(later.default_model_context().output_reserve, 512);
        assert!(
            later
                .default_model_context()
                .ensure_model_input_capacity()
                .is_ok()
        );
        assert_eq!(original.snapshot().default_model_context(), budget);
        assert_eq!(
            controller.current().fingerprint,
            original.snapshot().fingerprint
        );
        drop(original);
        services.shutdown().await.unwrap();
    }

    async fn test_controller() -> (TempDir, RuntimeServices, RuntimeController) {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.workspace.root = temp.path().to_path_buf();
        config.workspace.memory_dir = temp.path().join("runtime");
        config.workspace.logs_dir = temp.path().join("logs");
        config.workspace.temp_dir = temp.path().join("tmp");
        config.memory.path = temp.path().join("memory.db");
        let services = RuntimeServices::start(&config, RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let controller = RuntimeController::new(
            temp.path().join("config.toml"),
            config,
            Arc::new(TestProvider),
            services.runtime_bindings(),
            Arc::new(|candidate| {
                if candidate.agent.model == "fail" {
                    Err(ClawError::Provider(
                        "provider construction failed".to_string(),
                    ))
                } else {
                    Ok(Arc::new(TestProvider) as Arc<dyn Provider>)
                }
            }),
        )
        .unwrap();
        (temp, services, controller)
    }

    #[tokio::test]
    async fn leases_reuse_only_the_snapshots_validated_default_catalog() {
        let (_temp, services, controller) = test_controller().await;
        let first = controller.lease().await.unwrap();
        let snapshot = first.snapshot();
        let cold = snapshot
            .runtime_bindings
            .bind_agent(snapshot.provider.clone(), snapshot.agent_config.clone())
            .unwrap();
        let original = first.bind_agent().unwrap();
        let second = controller.lease_for(first.fingerprint()).unwrap();
        let repeated = second
            .bind_agent()
            .unwrap()
            .with_tool_profile(original.tool_profile().clone())
            .unwrap();
        assert!(original.has_durable_runtime() && repeated.has_memory());
        assert_eq!(
            repeated.snapshot_fingerprint.as_deref(),
            Some(first.fingerprint())
        );
        assert!(Arc::ptr_eq(
            &original.cached_tool_defs,
            &repeated.cached_tool_defs
        ));
        assert!(Arc::ptr_eq(
            &original.visible_tool_names,
            &repeated.visible_tool_names
        ));
        assert_eq!(
            serde_json::to_vec(cold.cached_tool_defs.as_ref()).unwrap(),
            serde_json::to_vec(repeated.cached_tool_defs.as_ref()).unwrap()
        );
        assert_eq!(cold.visible_tool_names, repeated.visible_tool_names);
        assert_eq!(
            cold.model_context_budget().unwrap(),
            snapshot.default_model_context()
        );
        assert_eq!(
            repeated.model_context_budget().unwrap(),
            snapshot.default_model_context()
        );

        let mut restricted = original.tool_profile().clone();
        let disabled = original.cached_tool_defs[0].function.name.clone();
        restricted.disabled_tools.insert(disabled.clone());
        let filtered = repeated.with_tool_profile(restricted.clone()).unwrap();
        assert!(!filtered.visible_tool_names.contains(&disabled));
        assert!(
            filtered
                .cached_tool_defs
                .iter()
                .all(|tool| tool.function.name != disabled)
        );
        assert!(original.visible_tool_names.contains(&disabled));
        assert!(Arc::ptr_eq(
            &original.cached_tool_defs,
            &second.bind_agent().unwrap().cached_tool_defs
        ));
        restricted.disabled_tools.insert("missing_from_host".into());
        assert!(matches!(
            filtered.with_tool_profile(restricted),
            Err(ClawError::PermissionDenied(_))
        ));
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn snapshot_binding_rejects_a_volatile_graph_store() {
        let (_temp, services, controller) = test_controller().await;
        let mut bindings = (*services.runtime_bindings()).clone();
        bindings.graph_runner = Arc::new(GraphRunner::new(
            Arc::clone(&bindings.kernel),
            Arc::new(crate::MemoryCheckpointStore::default()),
        ));
        let snapshot = controller.current();
        assert!(matches!(
            RuntimeSnapshot::new(1, (*snapshot.config).clone(), snapshot.provider.clone(), Arc::new(bindings)),
            Err(ClawError::Agent(message)) if message.contains("persistent graph checkpoint store")
        ));
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn unconfigured_snapshot_has_no_extension_manifest() {
        let (_temp, services, controller) = test_controller().await;
        assert!(controller.current().extension_manifest().is_none());
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn snapshot_identity_binds_provider_resource_and_credentials() {
        let (_temp, services, controller) = test_controller().await;
        let base = controller.current();
        let mut config = (*base.config).clone();
        let a = RuntimeSnapshot::new(
            0,
            config.clone(),
            Arc::new(ResourceProvider("model-a")),
            base.runtime_bindings.clone(),
        )
        .unwrap();
        let b = RuntimeSnapshot::new(
            0,
            config.clone(),
            Arc::new(ResourceProvider("model-b")),
            base.runtime_bindings.clone(),
        )
        .unwrap();
        assert_ne!(
            a.fingerprint, b.fingerprint,
            "provider names do not prove resource identity"
        );
        config.providers.openai = Some(claw_config::ProviderConfig {
            api_key: Some("credential-a".into()),
            base_url: None,
            model: "test".into(),
            enabled: true,
            api_format: "openai".into(),
            display_name: None,
        });
        let a = RuntimeSnapshot::new(
            0,
            config.clone(),
            base.provider.clone(),
            base.runtime_bindings.clone(),
        )
        .unwrap();
        config.providers.openai.as_mut().unwrap().api_key = Some("credential-b".into());
        let b = RuntimeSnapshot::new(
            0,
            config,
            base.provider.clone(),
            base.runtime_bindings.clone(),
        )
        .unwrap();
        assert_ne!(
            a.fingerprint, b.fingerprint,
            "redaction must not merge distinct credential snapshots"
        );
        services.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn snapshot_rejects_lossy_configuration_identity_before_execution() {
        use std::os::unix::ffi::OsStringExt;
        let (_temp, services, controller) = test_controller().await;
        let base = controller.current();
        let mut config = (*base.config).clone();
        config.workspace.root = std::ffi::OsString::from_vec(vec![0xff]).into();
        assert!(matches!(
            RuntimeSnapshot::new(
                0,
                config,
                base.provider.clone(),
                base.runtime_bindings.clone()
            ),
            Err(ClawError::Config(_))
        ));
        services.shutdown().await.unwrap();
    }

    #[cfg(all(feature = "robot", unix))]
    #[tokio::test]
    async fn extension_manifest_follows_bindings_and_legacy_identity_is_not_reused() {
        use serde_json::json;
        let (_temp, services, controller) = test_controller().await;
        let base = controller.current();
        let socket = PathBuf::from("/tmp/robotd-test.sock");
        let manifest = json!({"health": {"tool": "microduck_health", "capability": "device-read"}});
        let bindings = Arc::new(
            (*base.runtime_bindings)
                .clone()
                .with_extension_socket(Some(socket.clone()))
                .with_extension_manifest(Some(manifest)),
        );
        let snapshot = RuntimeSnapshot::new(
            0,
            (*base.config).clone(),
            Arc::clone(&base.provider),
            bindings,
        )
        .unwrap();
        assert!(snapshot.extension_manifest().is_some());
        assert!(base.extension_manifest().is_none());
        assert_ne!(snapshot.fingerprint, base.fingerprint);

        // Legacy hashes omitted host bindings and cannot attest a resumed execution.
        let mut hasher = Sha256::new();
        hasher.update(
            toml::to_string(&base.config.redacted_for_display())
                .unwrap()
                .as_bytes(),
        );
        hasher.update(base.provider.name().as_bytes());
        hasher.update(base.agent_config.max_context_tokens.to_le_bytes());
        hasher.update(b"\0extension-health-socket\0");
        hasher.update(socket.as_os_str().as_encoded_bytes());
        assert_ne!(
            snapshot.fingerprint,
            format!("sha256:{:x}", hasher.finalize())
        );

        let other_bindings = Arc::new(
            (*base.runtime_bindings)
                .clone()
                .with_extension_socket(Some(PathBuf::from("/tmp/other-robotd.sock")))
                .with_extension_manifest(Some(json!({"health": {"tool": "microduck_health"}}))),
        );
        let other = RuntimeSnapshot::new(
            0,
            (*base.config).clone(),
            Arc::clone(&base.provider),
            other_bindings,
        )
        .unwrap();
        assert_ne!(snapshot.fingerprint, other.fingerprint);
        services.shutdown().await.unwrap();
    }

    #[test]
    fn changed_fields_is_sparse_and_stable() {
        let patch = ConfigPatch {
            agent: Some(claw_config::AgentConfigPatch {
                model: Some("model".into()),
                stream: Some(false),
                max_concurrent_runs: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            changed_fields(&patch),
            ["agent.model", "agent.stream", "agent.max_concurrent_runs"]
        );
    }

    #[tokio::test]
    async fn memory_capacity_cannot_be_hot_patched() {
        let (_temp, services, controller) = test_controller().await;
        std::fs::write(&controller.config_path, b"# original config\n").unwrap();
        let before = controller.current();
        let lease = controller.lease().await.unwrap();

        let patch = serde_json::from_str::<ConfigPatch>(r#"{"memory":{"max_entries":1}}"#);
        assert!(patch.is_err());
        assert!(Arc::ptr_eq(&before, &controller.current()));
        assert_eq!(
            lease.snapshot().config.memory.max_entries,
            before.config.memory.max_entries
        );
        assert_eq!(
            std::fs::read(&controller.config_path).unwrap(),
            b"# original config\n"
        );

        drop(lease);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn activation_changes_new_leases_but_not_existing_leases() {
        let (_temp, services, controller) = test_controller().await;
        let old = controller.lease().await.unwrap();
        let old_fingerprint = old.fingerprint().to_string();
        let prepared = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    model: Some("next".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        let result = controller.activate(prepared).await.unwrap();
        let current = controller.current();

        assert_eq!(result.generation, 1);
        assert_eq!(old.generation(), 0);
        assert_ne!(old.fingerprint(), current.fingerprint);
        assert_eq!(
            controller.lease_for(&old_fingerprint).unwrap().generation(),
            0
        );
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn agent_concurrency_limit_activation_requires_restart() {
        let (temp, services, controller) = test_controller().await;
        let before = controller.current();
        let original_capacity = services
            .kernel()
            .admission_budget()
            .snapshot()
            .available_active;
        let prepared = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    max_concurrent_runs: Some(2),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        let candidate_fingerprint = prepared.fingerprints().1.to_string();

        let result = controller.activate(prepared).await.unwrap();
        let active = controller.current();

        assert!(!result.active_for_new_requests);
        assert!(result.restart_required);
        assert_eq!(result.generation, before.generation);
        assert_eq!(result.fingerprint, before.fingerprint);
        assert!(Arc::ptr_eq(&before, &active));
        assert_eq!(active.config.agent.max_concurrent_runs, 4);
        assert_eq!(
            services
                .kernel()
                .admission_budget()
                .snapshot()
                .available_active,
            original_capacity
        );
        assert_eq!(controller.history.lock().unwrap().len(), 1);
        assert!(matches!(
            controller.lease_for(&candidate_fingerprint),
            Err(RuntimeControllerError::SnapshotNotFound { .. })
        ));
        assert!(
            result
                .changed_fields
                .iter()
                .any(|field| field == "agent.max_concurrent_runs")
        );

        let persisted = Config::try_load_with_fallback(
            &controller.config_path,
            &temp.path().join("missing-global.toml"),
        )
        .unwrap();
        assert_eq!(persisted.agent.max_concurrent_runs, 2);

        let hot_result = controller
            .activate(
                controller
                    .prepare(ConfigPatch {
                        agent: Some(AgentConfigPatch {
                            stream: Some(false),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        let after_hot_patch = controller.current();
        assert!(hot_result.active_for_new_requests);
        assert!(!hot_result.restart_required);
        assert_eq!(hot_result.generation, 1);
        assert_eq!(after_hot_patch.config.agent.max_concurrent_runs, 4);
        assert!(!after_hot_patch.config.agent.stream);
        assert_eq!(controller.history.lock().unwrap().len(), 2);
        assert!(matches!(
            controller.lease_for(&candidate_fingerprint),
            Err(RuntimeControllerError::SnapshotNotFound { .. })
        ));
        let persisted = Config::try_load_with_fallback(
            &controller.config_path,
            &temp.path().join("missing-global.toml"),
        )
        .unwrap();
        assert_eq!(persisted.agent.max_concurrent_runs, 2);
        assert!(!persisted.agent.stream);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn outstanding_limit_defers_the_entire_mixed_patch() {
        let (temp, services, controller) = test_controller().await;
        let before = controller.current();
        let shared_bindings = services.runtime_bindings();
        let workspace_binding = shared_bindings.workspace_root.as_ref().unwrap();
        let binding_root_before = workspace_binding.read().unwrap().clone();
        let next_workspace = temp.path().join("deferred-workspace");
        std::fs::create_dir(&next_workspace).unwrap();
        let prepared = controller
            .prepare(ConfigPatch {
                runtime: Some(claw_config::RuntimeConfigPatch {
                    max_outstanding_runs: Some(32),
                    ..Default::default()
                }),
                agent: Some(AgentConfigPatch {
                    stream: Some(false),
                    ..Default::default()
                }),
                workspace: Some(claw_config::WorkspaceConfigPatch {
                    root: Some(next_workspace.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        let candidate_fingerprint = prepared.fingerprints().1.to_string();

        let result = controller.activate(prepared).await.unwrap();
        let active = controller.current();
        let active_lease = controller.lease().await.unwrap();

        assert!(!result.active_for_new_requests);
        assert!(result.restart_required);
        assert_eq!(result.generation, before.generation);
        assert_eq!(result.fingerprint, before.fingerprint);
        assert!(Arc::ptr_eq(&before, &active));
        assert_eq!(
            active_lease.snapshot().config.runtime.max_outstanding_runs,
            256
        );
        assert!(active_lease.snapshot().config.agent.stream);
        assert_eq!(
            active_lease.snapshot().config.workspace.root,
            binding_root_before
        );
        assert_eq!(*workspace_binding.read().unwrap(), binding_root_before);
        assert_eq!(controller.history.lock().unwrap().len(), 1);
        assert!(matches!(
            controller.lease_for(&candidate_fingerprint),
            Err(RuntimeControllerError::SnapshotNotFound { .. })
        ));
        assert!(
            result
                .changed_fields
                .contains(&"runtime.max_outstanding_runs".to_string())
        );
        assert!(result.changed_fields.contains(&"agent.stream".to_string()));
        assert!(
            result
                .changed_fields
                .contains(&"workspace.root".to_string())
        );

        let persisted = Config::try_load_with_fallback(
            &controller.config_path,
            &temp.path().join("missing-global.toml"),
        )
        .unwrap();
        assert_eq!(persisted.runtime.max_outstanding_runs, 32);
        assert!(!persisted.agent.stream);
        assert_eq!(persisted.workspace.root, next_workspace);
        drop(active_lease);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn deferred_activation_conflicts_with_candidate_prepared_before_it() {
        let (temp, services, controller) = test_controller().await;
        let before = controller.current();
        let deferred = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    max_concurrent_runs: Some(2),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        let stale = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    model: Some("stale-model".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();

        let result = controller.activate(deferred).await.unwrap();
        assert!(result.restart_required);
        let error = controller.activate(stale).await.unwrap_err();
        assert!(matches!(
            error,
            RuntimeControllerError::Conflict { generation } if generation == before.generation
        ));
        assert!(Arc::ptr_eq(&before, &controller.current()));
        let persisted = Config::try_load_with_fallback(
            &controller.config_path,
            &temp.path().join("missing-global.toml"),
        )
        .unwrap();
        assert_eq!(persisted.agent.max_concurrent_runs, 2);
        assert_eq!(persisted.agent.model, before.config.agent.model);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn skill_guidance_update_keeps_the_active_lease_projection() {
        use claw_api::skill::SkillGuidance;
        let (_temp, services, controller) = test_controller().await;
        let original = controller.lease().await.unwrap();
        let old = original.bind_agent().unwrap().cached_tool_defs.clone();
        let prepared = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    skill_guidance: Some(SkillGuidance::Concise),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        controller.activate(prepared).await.unwrap();
        let current = controller.lease().await.unwrap();
        assert_eq!(
            original.snapshot().agent_config.skill_guidance,
            SkillGuidance::Structured
        );
        assert_eq!(
            current.snapshot().agent_config.skill_guidance,
            SkillGuidance::Concise
        );
        assert!(!Arc::ptr_eq(
            &old,
            &current.bind_agent().unwrap().cached_tool_defs
        ));
        assert!(Arc::ptr_eq(
            &old,
            &original.bind_agent().unwrap().cached_tool_defs
        ));
        assert_eq!(
            serde_json::to_value(original.bind_agent().unwrap().cached_tool_defs.as_ref()).unwrap(),
            serde_json::to_value(old.as_ref()).unwrap()
        );
        assert_ne!(original.fingerprint(), controller.current().fingerprint);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn lease_drain_waits_for_request_owned_snapshot() {
        let (_temp, services, controller) = test_controller().await;
        let lease = controller.lease().await.unwrap();
        assert_eq!(controller.active_lease_count(), 1);
        let drained = controller.drain(Duration::from_millis(10)).await;
        assert!(!drained);
        drop(lease);
        assert!(controller.drain(Duration::from_millis(100)).await);
        assert_eq!(controller.active_lease_count(), 0);
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn closed_controller_rejects_durable_lease_reacquisition() {
        let (_temp, services, controller) = test_controller().await;
        let fingerprint = controller.current().fingerprint.clone();
        controller.close();
        assert!(matches!(
            controller.lease_for(&fingerprint),
            Err(RuntimeControllerError::Closed)
        ));
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn historical_lease_blocks_prepared_workspace_switch_until_released() {
        let (temp, services, controller) = test_controller().await;
        let original = controller.current();
        let update = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    stream: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        controller.activate(update).await.unwrap();
        let before = controller.current();
        let disk = std::fs::read(&controller.config_path).unwrap();
        let root = temp.path().join("next-workspace");
        std::fs::create_dir(&root).unwrap();
        let patch = ConfigPatch {
            workspace: Some(claw_config::WorkspaceConfigPatch {
                root: Some(root.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let prepared = controller.prepare(patch.clone()).await.unwrap();
        let lease = controller.lease_for(&original.fingerprint).unwrap();
        assert!(Arc::ptr_eq(lease.snapshot(), &original));
        assert!(matches!(
            controller.activate(prepared).await,
            Err(RuntimeControllerError::Claw(ClawError::Config(_)))
        ));
        assert!(Arc::ptr_eq(&before, &controller.current()));
        assert_eq!(std::fs::read(&controller.config_path).unwrap(), disk);

        drop(lease);
        let prepared = controller.prepare(patch).await.unwrap();
        controller.activate(prepared).await.unwrap();
        assert_eq!(
            controller.current().config.workspace.root,
            root.canonicalize().unwrap()
        );
        assert!(matches!(
            controller.lease_for(&original.fingerprint),
            Err(RuntimeControllerError::SnapshotNotFound { .. })
        ));
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn historical_lease_locks_active_before_history() {
        let (_temp, services, controller) = test_controller().await;
        let snapshot = controller.current();
        let lease = std::thread::scope(|scope| {
            let history = controller.history.lock().unwrap();
            let reader = scope.spawn(|| controller.lease_for(&snapshot.fingerprint));
            // Pause the reader at history and observe its publication lock without blocking.
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let holds_active = loop {
                if matches!(
                    controller.active.try_write(),
                    Err(std::sync::TryLockError::WouldBlock)
                ) {
                    break true;
                }
                if std::time::Instant::now() >= deadline {
                    break false;
                }
                std::thread::yield_now();
            };
            drop(history);
            let lease = reader.join().unwrap().unwrap();
            assert!(
                holds_active,
                "lease_for must follow the publisher's lock order"
            );
            lease
        });
        assert!(Arc::ptr_eq(lease.snapshot(), &snapshot));
        drop(lease);
        services.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_serializes_with_activation_publication() {
        let (_temp, services, controller) = test_controller().await;
        let controller = Arc::new(controller);
        let activation_held = Arc::new(AtomicBool::new(false));
        let release_activation = Arc::new(AtomicBool::new(false));
        let holder_controller = Arc::clone(&controller);
        let holder_started = Arc::clone(&activation_held);
        let holder_release = Arc::clone(&release_activation);
        let holder_task = tokio::task::spawn_blocking(move || {
            let _activation = holder_controller.activation.lock().unwrap();
            holder_started.store(true, Ordering::Release);
            while !holder_release.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !activation_held.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(activation_held.load(Ordering::Acquire));

        let close_started = Arc::new(AtomicBool::new(false));
        let close_controller = Arc::clone(&controller);
        let close_started_signal = Arc::clone(&close_started);
        let close_task = tokio::task::spawn_blocking(move || {
            close_started_signal.store(true, Ordering::Release);
            close_controller.close();
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !close_started.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(close_started.load(Ordering::Acquire));
        tokio::task::yield_now().await;
        assert!(!controller.closed.load(Ordering::Acquire));

        release_activation.store(true, Ordering::Release);
        holder_task.await.unwrap();
        close_task.await.unwrap();
        assert!(controller.closed.load(Ordering::Acquire));
        services.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn invalid_or_failed_candidates_leave_active_snapshot_unchanged() {
        let (_temp, services, controller) = test_controller().await;
        let before = controller.current();
        let invalid = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    model: Some(String::new()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await;
        assert!(invalid.is_err());
        assert_eq!(controller.current().fingerprint, before.fingerprint);

        let failed = controller
            .prepare(ConfigPatch {
                agent: Some(AgentConfigPatch {
                    model: Some("fail".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(controller.current().generation, before.generation);
        services.shutdown().await.unwrap();
    }
}
