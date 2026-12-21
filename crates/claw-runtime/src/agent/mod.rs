//! Agent loop implementation
//!
//! 拆分自原 agent.rs，按职责分为四个子模块：
//! - `process`：消息处理循环、请求构建、记忆管理
//! - `tools`：工具定义构建与执行
//! - `compression`：上下文压缩

mod compression;
mod kgr;
mod process;
mod reflection;
mod skill_model;
mod tools;

// Re-export KGR types for public API
pub use kgr::{KgrResult, StepAction, ThinkingStep};
pub use process::ModelContextBudget;
pub use skill_model::SkillModelDiscard;

use crate::checkpoint::CheckpointManager;
use crate::context::Context;
use crate::execution::ExecutionKernel;
use crate::graph::{GraphRunner, MemoryCheckpointStore};
use crate::scheduler::{Scheduler, Task};
use crate::{AgentToolProfile, CapabilityProfileError};
use claw_api::ClawError;
use claw_api::{
    Memory, Message, ModelRole, ModelRolePlan, ModelRoleProfile, Provider, RunBudget, Tool,
};
use claw_config::constants::{
    DEFAULT_MAX_TOKENS, EMBEDDED_CONTEXT_WINDOW, EMBEDDED_DEFAULT_TEMPERATURE, EMBEDDED_MAX_TOKENS,
    EMBEDDED_MAX_TOOL_CALLS_PER_TURN, EMBEDDED_MAX_TOOL_CONCURRENCY, EMBEDDED_TOKIO_WORKER_THREADS,
};
use claw_memory::compression::CompressionConfig;
use claw_tools::PolicyGate;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

/// Agent configuration
#[derive(Clone)]
pub struct AgentConfig {
    pub max_iterations: u32,
    pub timeout: Duration,
    pub max_tokens: u32,
    pub model: Option<String>,
    pub temperature: Option<f32>,
    /// Optional nucleus sampling; omitted when the configured value is the
    /// provider default (1.0).
    pub top_p: Option<f32>,
    /// Optional frequency penalty; omitted when zero.
    pub frequency_penalty: Option<f32>,
    /// Optional presence penalty; omitted when zero.
    pub presence_penalty: Option<f32>,
    /// Stop sequences forwarded to providers when non-empty.
    pub stop_sequences: Vec<String>,
    /// Provider request timeout. Zero disables the provider-specific timeout;
    /// the run budget remains authoritative.
    pub request_timeout: Duration,
    /// Additional provider attempts after the initial call.
    pub max_retries: u32,
    pub system_prompt: Option<String>,
    /// Maximum number of tool calls to execute concurrently per iteration.
    /// On embedded devices this is kept low to avoid memory pressure.
    pub max_tool_concurrency: usize,
    /// Maximum number of tool calls accepted across one user turn.
    /// This bounds cumulative tool execution and memory use.
    pub max_tool_calls_per_turn: usize,
    /// Maximum number of runs admitted concurrently by the runtime.
    pub max_concurrent_runs: usize,
    /// Whether this agent is running in embedded/resource-constrained mode.
    pub embedded: bool,
    /// Enable self-reflection after generating a response.
    /// The agent critiques its own output and revises if issues are found.
    /// Based on the Reflexion pattern (Shinn et al., 2023).
    pub enable_reflection: bool,
    /// Maximum number of reflection-revision cycles per response.
    /// Higher values improve quality but increase latency and cost.
    pub max_reflections: u32,
    /// Enable Knowledge-Guided Reasoning (KGR) — a unified engine combining:
    /// - Schema-Guided Reasoning (SGR, 2025): structured thinking with schema constraints
    /// - Process Reward (ICLR 2026): step-by-step quality validation
    /// - Memory-Augmented Reasoning (Mem0/Graphiti, 2025): active memory retrieval during reasoning
    ///
    /// When enabled, the agent reasons in structured thinking blocks,
    /// retrieves relevant knowledge at each step, and validates quality.
    /// Zero-cost when disabled.
    pub enable_kgr: bool,
    /// Maximum thinking steps per reasoning chain in KGR mode.
    pub max_thinking_steps: u32,
    /// Total provider context window, including input, tool definitions, and
    /// reserved output tokens (0 = use the conservative default 120K window).
    pub max_context_tokens: usize,
    /// Stream plain-text responses when the agent has no visible tools.
    ///
    /// Tool-bearing turns stay on the durable request/response path until the
    /// provider adapter exposes a fully verified streamed tool-call contract.
    pub stream: bool,
    pub skill_guidance: claw_api::skill::SkillGuidance,
    /// Explicit model routing plan captured by the runtime lease.
    pub model_roles: ModelRolePlan,
    /// Hard per-run ceilings derived from this immutable configuration.
    pub run_budget: RunBudget,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_iterations: 10,
            timeout: Duration::from_mins(5),
            max_tokens: DEFAULT_MAX_TOKENS,
            model: None,
            temperature: None,
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: Vec::new(),
            request_timeout: Duration::from_secs(120),
            max_retries: 3,
            system_prompt: None,
            skill_guidance: claw_api::skill::SkillGuidance::Structured,
            max_tool_concurrency: usize::MAX,    // unlimited on PC
            max_tool_calls_per_turn: usize::MAX, // unlimited on PC
            max_concurrent_runs: 4,
            embedded: false,
            enable_reflection: false,
            max_reflections: 1,
            enable_kgr: false,
            max_thinking_steps: 5,
            max_context_tokens: 0, // 0 = use default
            stream: false,
            model_roles: default_model_role_plan(),
            run_budget: RunBudget::default(),
        }
    }
}

impl AgentConfig {
    /// Create an embedded-optimized configuration with tighter resource limits.
    ///
    /// Uses lower token budget, reduced concurrency, and more deterministic
    /// temperature to minimize memory and compute requirements.
    #[must_use]
    pub fn for_embedded() -> Self {
        Self {
            skill_guidance: claw_api::skill::SkillGuidance::Structured,
            max_iterations: 5,
            timeout: Duration::from_mins(1),
            max_tokens: EMBEDDED_MAX_TOKENS,
            model: None,
            temperature: Some(EMBEDDED_DEFAULT_TEMPERATURE),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop_sequences: Vec::new(),
            request_timeout: Duration::from_secs(30),
            max_retries: 1,
            system_prompt: None,
            max_tool_concurrency: EMBEDDED_MAX_TOOL_CONCURRENCY,
            max_tool_calls_per_turn: EMBEDDED_MAX_TOOL_CALLS_PER_TURN,
            max_concurrent_runs: 1,
            embedded: true,
            enable_reflection: false,
            max_reflections: 0,
            enable_kgr: false, // disabled on embedded for performance
            max_thinking_steps: 0,
            max_context_tokens: EMBEDDED_CONTEXT_WINDOW,
            stream: false,
            model_roles: default_model_role_plan(),
            run_budget: RunBudget::default(),
        }
    }

    /// Returns `EMBEDDED_TOKIO_WORKER_THREADS` when running in embedded mode.
    /// Useful for configuring the tokio runtime at startup.
    #[must_use]
    pub fn tokio_worker_threads(&self) -> Option<usize> {
        if self.embedded {
            Some(EMBEDDED_TOKIO_WORKER_THREADS)
        } else {
            None
        }
    }

    /// Return the immutable role plan that will be used by a new Agent lease.
    #[must_use]
    pub fn model_role_plan(&self) -> &ModelRolePlan {
        &self.model_roles
    }

    /// Return this run's hard resource budget.
    #[must_use]
    pub fn run_budget(&self) -> &RunBudget {
        &self.run_budget
    }

    /// Replace the role plan after validating all fallback references.
    pub fn with_model_role_plan(mut self, plan: ModelRolePlan) -> Result<Self, ClawError> {
        plan.validate().map_err(ClawError::Config)?;
        self.model_roles = plan;
        Ok(self)
    }

    /// Replace the hard run budget after validating positive limits.
    pub fn with_run_budget(mut self, budget: RunBudget) -> Result<Self, ClawError> {
        budget.validate().map_err(ClawError::Config)?;
        self.run_budget = budget;
        Ok(self)
    }
}

fn default_model_role_plan() -> ModelRolePlan {
    let profile = ModelRoleProfile {
        role: ModelRole::Primary,
        provider: "runtime-default".to_string(),
        model: "provider-default".to_string(),
        context_window: 120_000,
        completion_reserve: 16_384,
        supports_tools: true,
        supports_multimodal: false,
        timeout_ms: 300_000,
        max_concurrency: 1,
        max_calls_per_turn: 10,
        fallback_role: None,
    };
    let mut plan = ModelRolePlan::default();
    if let Err(error) = plan.insert(profile) {
        tracing::error!(%error, "default model role plan rejected");
    }
    plan
}

/// The full provider catalog and dispatch names resolved together for one graph.
/// Request-specific tool hints never modify this projection.
#[derive(Clone)]
pub(crate) struct AgentToolCatalog {
    definitions: Arc<Vec<claw_api::ToolDefinition>>,
    visible_names: Arc<BTreeSet<String>>,
    profile: AgentToolProfile,
    validated_schema: Option<ValidatedSchema>,
}

#[derive(Clone)]
struct ValidatedSchema {
    definitions: Arc<Vec<claw_api::ToolDefinition>>,
    guidance: claw_api::skill::SkillGuidance,
    tokens: usize,
}

impl AgentToolCatalog {
    pub(crate) fn resolve(
        runner: &GraphRunner,
        profile: AgentToolProfile,
        guidance: claw_api::skill::SkillGuidance,
    ) -> Result<Self, ClawError> {
        let mut resolved = profile.resolve(&runner.kernel().tool_catalog()).map_err(
            |error: CapabilityProfileError| ClawError::PermissionDenied(error.to_string()),
        )?;
        for definition in &mut resolved.tool_definitions {
            if definition.function.name == crate::skill_run::SKILL_RUN_TOOL {
                definition.function.description = crate::skill_run::guidance_description(
                    runner.skill_templates(),
                    guidance,
                    Some(&resolved.visible_tools),
                )?;
            }
        }
        let definitions = Arc::new(resolved.tool_definitions);
        let tokens = process::tool_schema_tokens(&definitions)?;
        Ok(Self {
            definitions: Arc::clone(&definitions),
            visible_names: Arc::new(resolved.visible_tools),
            profile,
            validated_schema: Some(ValidatedSchema {
                definitions,
                guidance,
                tokens,
            }),
        })
    }
}

/// Agent loop
pub struct Agent {
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) context: Context,
    pub(crate) config: AgentConfig,
    pub(crate) compression: CompressionConfig,
    /// Whether this lease was explicitly configured with a compression budget.
    /// Default agents keep the hard-budget eviction path only, matching the
    /// previous compressor gate.
    pub(crate) compression_enabled: bool,
    scheduler: Scheduler,
    pub(crate) cached_tool_defs: Arc<Vec<claw_api::ToolDefinition>>,
    validated_schema: Option<ValidatedSchema>,
    /// One declaration projection per lease, shared by previews and tool rounds.
    request_tools: std::sync::Mutex<Option<process::RequestTools>>,
    /// Provider-visible tool names for this immutable Agent lease.  The
    /// execution kernel remains host-owned and policy protected; this set is
    /// an additional fail-closed visibility boundary.
    pub(crate) visible_tool_names: Arc<BTreeSet<String>>,
    pub(crate) tool_profile: AgentToolProfile,
    pub(crate) memory: Option<Arc<dyn Memory>>,
    pub(crate) kernel: ExecutionKernel,
    /// Single policy/checkpoint graph used by every tool-dispatch surface.
    pub(crate) graph_runner: Arc<GraphRunner>,
    /// Optional checkpoint manager for crash recovery.
    /// `None` when checkpointing is disabled (zero-cost).
    pub(crate) checkpoint_manager: Option<Arc<CheckpointManager>>,
    /// True only when graph and conversation checkpoints share persistent host state.
    pub(crate) durable_runtime_bound: bool,
    /// Request-scoped multimodal input. Kept outside historical text messages
    /// so context compression and session storage remain backward compatible.
    pub(crate) pending_input_parts: Option<Arc<Vec<claw_api::ContentPart>>>,
    pub(crate) media_store: Option<Arc<crate::media::MediaStore>>,
    pub(crate) skill_invocations: Option<Vec<claw_api::SkillInvocation>>,
    pub(crate) tool_call: Option<claw_api::ToolCall>,
    /// Host-authenticated identity of the immutable runtime lease used by
    /// this Agent. It is never sourced from provider output or tool
    /// arguments. `None` is retained for compatibility-created agents; a
    /// V2/Guarded device tool must reject such a dispatch.
    pub(crate) snapshot_fingerprint: Option<String>,
    pub(crate) graph_owner: Option<crate::GraphOwner>,
    pub(crate) provider_cancellation: Option<tokio::sync::watch::Receiver<bool>>,
    /// Shared slot for the in-flight provider worker's teardown handles. The
    /// facade registers the slot on the run control and the agent writes the
    /// abort handle, the worker's death signal, and the cancellation unwind's
    /// uncertain-marker write at spawn so a torn-down run can stop a provider
    /// call that is parked past its run's terminal state and await the
    /// release of the admission permits that their work reservations hold.
    pub(crate) provider_worker_abort: Option<crate::facade::ProviderWorkerTeardownSlot>,
    pub(crate) task_budget: Option<claw_api::TaskBudget>,
    /// Trace owning an internally created budget; host-provided budgets have no implicit owner.
    pub(crate) implicit_budget_trace: Option<String>,
    pub(crate) request_ledger: Option<Arc<crate::SessionManager>>,
    /// Volatile per-thread request version clock shared with the facade's
    /// claim path. Skill model calls read it to discard responses that were
    /// issued under a version a newer request has already superseded.
    pub(crate) task_versions: Option<Arc<crate::TaskVersionClock>>,
}

async fn await_provider<T>(
    mut cancellation: Option<tokio::sync::watch::Receiver<bool>>,
    future: impl std::future::Future<Output = T>,
) -> Result<T, ClawError> {
    let Some(receiver) = cancellation.as_mut() else {
        return Ok(future.await);
    };
    tokio::select! {
        biased;
        () = async {
            loop {
                if *receiver.borrow_and_update() {
                    break;
                }
                if receiver.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => Err(ClawError::Agent("run cancelled".to_string())),
        output = future => Ok(output),
    }
}

impl Agent {
    /// Bind the request's shared parent budget to this agent.
    #[must_use]
    pub fn with_task_budget(mut self, budget: claw_api::TaskBudget) -> Self {
        self.task_budget = Some(budget);
        self.implicit_budget_trace = None;
        self
    }

    /// Bind the durable request ledger used to isolate unknown provider work.
    #[must_use]
    pub fn with_request_ledger(mut self, ledger: Arc<crate::SessionManager>) -> Self {
        self.request_ledger = Some(ledger);
        self
    }

    pub(crate) fn provider_cancel_signal(&mut self) -> Option<tokio::sync::watch::Sender<bool>> {
        // The signal stops only the waiter. The provider future remains in its
        // owned worker until it really exits, regardless of adapter support.
        let (sender, receiver) = tokio::sync::watch::channel(false);
        self.provider_cancellation = Some(receiver);
        Some(sender)
    }

    fn context_for_config(config: &AgentConfig) -> Context {
        if config.max_context_tokens == 0 {
            Context::new()
        } else {
            Context::with_token_budget(config.max_context_tokens)
        }
    }

    fn ephemeral_graph_runner(kernel: ExecutionKernel) -> Arc<GraphRunner> {
        Arc::new(GraphRunner::new(
            Arc::new(kernel),
            Arc::new(MemoryCheckpointStore::default()),
        ))
    }

    fn adopt_graph_runner(&mut self, graph_runner: Arc<GraphRunner>) {
        self.kernel = graph_runner.kernel().as_ref().clone();
        self.cached_tool_defs = Arc::new(self.kernel.tool_definitions());
        self.validated_schema = None;
        self.visible_tool_names = Arc::new(self.kernel.tool_names().into_iter().collect());
        self.tool_profile = AgentToolProfile::all();
        self.graph_runner = graph_runner;
    }

    /// Create a new agent
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Vec<Arc<dyn Tool>>,
        config: AgentConfig,
    ) -> Self {
        let definitions = Self::build_tool_definitions(&tools);
        let kernel = ExecutionKernel::with_tools(tools, PolicyGate::default());
        let catalog = AgentToolCatalog {
            definitions,
            visible_names: Arc::new(kernel.tool_names().into_iter().collect()),
            profile: AgentToolProfile::all(),
            validated_schema: None,
        };
        Self::from_graph(
            provider,
            config,
            Self::ephemeral_graph_runner(kernel),
            catalog,
        )
    }

    pub(crate) fn from_graph(
        provider: Arc<dyn Provider>,
        config: AgentConfig,
        graph_runner: Arc<GraphRunner>,
        catalog: AgentToolCatalog,
    ) -> Self {
        let context = Self::context_for_config(&config);
        Self {
            provider,
            context,
            config,
            compression: CompressionConfig::default(),
            compression_enabled: false,
            scheduler: Scheduler::new(),
            cached_tool_defs: catalog.definitions,
            validated_schema: catalog.validated_schema,
            request_tools: std::sync::Mutex::new(None),
            visible_tool_names: catalog.visible_names,
            tool_profile: catalog.profile,
            memory: None,
            kernel: graph_runner.kernel().as_ref().clone(),
            graph_runner,
            checkpoint_manager: None,
            durable_runtime_bound: false,
            pending_input_parts: None,
            media_store: None,
            skill_invocations: None,
            tool_call: None,
            snapshot_fingerprint: None,
            graph_owner: None,
            provider_cancellation: None,
            provider_worker_abort: None,
            task_budget: None,
            implicit_budget_trace: None,
            request_ledger: None,
            task_versions: None,
        }
    }

    /// Attach the deterministic pruning budget for this agent lease.
    #[must_use]
    pub fn with_compression_config(mut self, compression: CompressionConfig) -> Self {
        self.compression = compression;
        self.compression_enabled = true;
        self
    }

    /// Attach the shared volatile per-thread request version clock.
    #[must_use]
    pub(crate) fn with_task_version_clock(mut self, clock: Arc<crate::TaskVersionClock>) -> Self {
        self.task_versions = Some(clock);
        self
    }

    /// Replace the execution kernel used for tool dispatch.
    #[must_use]
    pub fn with_kernel(mut self, kernel: ExecutionKernel) -> Self {
        self.cached_tool_defs = Arc::new(kernel.tool_definitions());
        self.validated_schema = None;
        self.graph_runner = Self::ephemeral_graph_runner(kernel.clone());
        self.kernel = kernel;
        self.durable_runtime_bound = false;
        self
    }

    /// Apply the embedded profile as hard ceilings to an already-built agent.
    ///
    /// User-selected model and system instructions are retained, while resource
    /// and reasoning settings can only become more restrictive.
    #[must_use]
    pub fn constrain_for_embedded(mut self) -> Self {
        let limits = AgentConfig::for_embedded();
        self.config.max_iterations = self.config.max_iterations.min(limits.max_iterations);
        self.config.timeout = self.config.timeout.min(limits.timeout);
        self.config.max_tokens = self.config.max_tokens.min(limits.max_tokens);
        self.config.request_timeout = self.config.request_timeout.min(limits.request_timeout);
        self.config.max_retries = self.config.max_retries.min(limits.max_retries);
        // Embedded admission is a hard host ceiling, independent of the
        // caller-provided AgentConfig used to construct the binding.
        self.config.max_concurrent_runs = 1;
        self.config.temperature = Some(
            self.config
                .temperature
                .unwrap_or(limits.temperature.unwrap_or_default())
                .min(limits.temperature.unwrap_or_default()),
        );
        self.config.max_tool_concurrency = self
            .config
            .max_tool_concurrency
            .min(limits.max_tool_concurrency);
        self.config.max_tool_calls_per_turn = self
            .config
            .max_tool_calls_per_turn
            .min(limits.max_tool_calls_per_turn);
        self.config.run_budget.max_provider_calls = self
            .config
            .run_budget
            .max_provider_calls
            .min(limits.max_iterations);
        self.config.run_budget.max_tool_calls = self
            .config
            .run_budget
            .max_tool_calls
            .min(limits.max_tool_calls_per_turn.max(1));
        self.config.run_budget.max_concurrent_tools = self
            .config
            .run_budget
            .max_concurrent_tools
            .min(limits.max_tool_concurrency.max(1));
        self.config.run_budget.max_duration_ms = self
            .config
            .run_budget
            .max_duration_ms
            .min(u64::try_from(limits.timeout.as_millis()).unwrap_or(u64::MAX));
        self.config.embedded = true;
        self.config.enable_reflection = false;
        self.config.max_reflections = 0;
        self.config.enable_kgr = false;
        self.config.max_thinking_steps = 0;
        self.config.max_context_tokens = if self.config.max_context_tokens == 0 {
            limits.max_context_tokens
        } else {
            self.config
                .max_context_tokens
                .min(limits.max_context_tokens)
        };
        self.context
            .tighten_token_budget(self.config.max_context_tokens);
        self
    }

    /// Use a host-owned graph harness for tool execution.
    #[must_use]
    pub fn with_graph_runner(mut self, graph_runner: Arc<GraphRunner>) -> Self {
        self.adopt_graph_runner(graph_runner);
        self.durable_runtime_bound = false;
        self
    }

    /// Set the memory system for this agent
    #[must_use]
    pub fn with_memory(mut self, memory: Arc<dyn Memory>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Apply an agent-local tool/plugin profile.
    ///
    /// This only changes the provider-visible catalog and the fail-closed
    /// dispatch allow-list for this Agent.  It cannot replace or reconfigure
    /// the kernel, policy gate, graph runner, checkpoint manager, audit chain,
    /// recovery manager, event ledger, or configuration store.
    pub fn with_tool_profile(mut self, profile: AgentToolProfile) -> Result<Self, ClawError> {
        if self.tool_profile == profile && self.validated_schema().is_some() {
            return Ok(self);
        }
        let catalog =
            AgentToolCatalog::resolve(&self.graph_runner, profile, self.config.skill_guidance)?;
        self.cached_tool_defs = catalog.definitions;
        self.validated_schema = catalog.validated_schema;
        self.visible_tool_names = catalog.visible_names;
        self.tool_profile = catalog.profile;
        Ok(self)
    }

    fn validated_schema(&self) -> Option<&ValidatedSchema> {
        self.validated_schema.as_ref().filter(|schema| {
            schema.guidance == self.config.skill_guidance
                && Arc::ptr_eq(&schema.definitions, &self.cached_tool_defs)
        })
    }

    /// Bind request-scoped multimodal input to this immutable Agent lease.
    ///
    /// The parts are validated before being retained and are only used for
    /// the current request/checkpoint. They never replace the host-owned
    /// policy, graph, audit or recovery components.
    pub fn with_input_parts(
        mut self,
        parts: Vec<claw_api::ContentPart>,
    ) -> Result<Self, ClawError> {
        for part in &parts {
            part.validate().map_err(ClawError::Config)?;
        }
        if parts.len() > claw_api::MAX_MULTIMODAL_PARTS {
            return Err(ClawError::Config(format!(
                "multimodal input contains too many parts (maximum {})",
                claw_api::MAX_MULTIMODAL_PARTS
            )));
        }
        self.pending_input_parts = if parts.is_empty() {
            None
        } else {
            Some(Arc::new(parts))
        };
        Ok(self)
    }

    pub(crate) fn bind_saved_input_parts(
        &mut self,
        parts: Vec<claw_api::ContentPart>,
    ) -> Result<(), ClawError> {
        if parts.len() > claw_api::MAX_MULTIMODAL_PARTS {
            return Err(ClawError::ResourceLimit(
                "saved input part count exceeds its original limit".into(),
            ));
        }
        for part in &parts {
            if !matches!(part, claw_api::ContentPart::ImageRef { .. }) {
                part.validate().map_err(ClawError::Config)?;
            }
        }
        self.pending_input_parts = (!parts.is_empty()).then(|| Arc::new(parts));
        Ok(())
    }

    pub(crate) fn with_skill_invocations(
        self,
        invocations: Option<Vec<claw_api::SkillInvocation>>,
    ) -> Result<Self, ClawError> {
        let agent = self.with_restored_skill_invocations(invocations)?;
        if let Some(invocations) = &agent.skill_invocations {
            let tool = agent
                .kernel
                .get_tool(crate::skill_run::SKILL_RUN_TOOL)
                .ok_or_else(|| ClawError::NotFound("skill_run".into()))?;
            tool.validate_arguments(&serde_json::json!({"invocations":invocations}))?;
        }
        Ok(agent)
    }

    pub(crate) fn with_restored_skill_invocations(
        mut self,
        invocations: Option<Vec<claw_api::SkillInvocation>>,
    ) -> Result<Self, ClawError> {
        if let Some(invocations) = &invocations {
            if self.tool_call.is_some() {
                return Err(ClawError::Config(
                    "explicit skills and a single tool request are mutually exclusive".into(),
                ));
            }
            claw_api::skill::validate_invocations(invocations)?;
            if !self
                .visible_tool_names
                .contains(crate::skill_run::SKILL_RUN_TOOL)
            {
                return Err(ClawError::PermissionDenied(
                    "explicit skills are disabled by the original agent profile".into(),
                ));
            }
        }
        self.skill_invocations = invocations;
        Ok(self)
    }

    pub(crate) fn with_tool_call(
        mut self,
        tool_call: Option<claw_api::ToolCall>,
    ) -> Result<Self, ClawError> {
        if let Some(call) = tool_call {
            if self.skill_invocations.is_some() {
                return Err(ClawError::Config(
                    "explicit skills and a single tool request are mutually exclusive".into(),
                ));
            }
            let call = crate::session::normalize_tool_call(&call)?;
            let name = &call.function.name;
            let tool = self
                .kernel
                .get_tool(name)
                .ok_or_else(|| ClawError::NotFound(name.clone()))?;
            if !self.visible_tool_names.contains(name) {
                return Err(ClawError::PermissionDenied(format!(
                    "tool '{name}' is disabled by the original agent profile"
                )));
            }
            let arguments = serde_json::from_str(&call.function.arguments)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            tool.validate_arguments(&arguments)?;
            if tool
                .required_capability_names_for(&arguments)
                .iter()
                .any(|capability| {
                    matches!(
                        capability.as_str(),
                        "device-read" | "device-write" | "device-motion"
                    )
                })
                && self
                    .kernel
                    .recovery_snapshot_for(name, &arguments)
                    .and_then(|snapshot| snapshot.physical_resource)
                    .is_none()
            {
                return Err(ClawError::PermissionDenied(
                    "physical tool has no host-bound resource identity".into(),
                ));
            }
            self.tool_call = Some(call);
        }
        Ok(self)
    }

    /// Attach the immutable runtime identity at the controller boundary.
    ///
    /// This is crate-visible by design: presentation and model code cannot
    /// forge a lease identity through a public Agent builder.
    pub(crate) fn set_trusted_snapshot_fingerprint(&mut self, fingerprint: String) {
        self.snapshot_fingerprint = Some(fingerprint);
    }

    pub(crate) fn set_graph_owner(&mut self, owner: crate::GraphOwner) {
        self.graph_owner = Some(owner);
    }

    /// Return the profile captured by this Agent lease.
    #[must_use]
    pub fn tool_profile(&self) -> &AgentToolProfile {
        &self.tool_profile
    }

    /// Set the checkpoint manager for crash recovery
    #[must_use]
    pub fn with_checkpoint(mut self, manager: Arc<CheckpointManager>) -> Self {
        self.checkpoint_manager = Some(manager);
        self.durable_runtime_bound = false;
        self
    }

    /// Bind the two durable execution components as one invariant-preserving unit.
    ///
    /// A volatile graph store is rejected instead of being mislabeled as
    /// crash-safe. This keeps embedded/custom hosts honest about persistence.
    pub fn with_durable_runtime(
        mut self,
        graph_runner: Arc<GraphRunner>,
        checkpoint_manager: Arc<CheckpointManager>,
    ) -> Result<Self, ClawError> {
        self.adopt_graph_runner(graph_runner);
        self.bind_durable_checkpoints(checkpoint_manager)
    }

    pub(crate) fn bind_durable_checkpoints(
        mut self,
        checkpoint_manager: Arc<CheckpointManager>,
    ) -> Result<Self, ClawError> {
        if !self.graph_runner.has_durable_store() {
            return Err(ClawError::Agent(
                "durable runtime requires a persistent graph checkpoint store".to_string(),
            ));
        }
        self.checkpoint_manager = Some(checkpoint_manager);
        self.durable_runtime_bound = true;
        Ok(self)
    }

    /// Whether crash-safe conversation and tool recovery are both active.
    #[must_use]
    pub fn has_durable_runtime(&self) -> bool {
        self.durable_runtime_bound && self.checkpoint_manager.is_some()
    }

    /// Check if memory is configured
    #[must_use]
    pub fn has_memory(&self) -> bool {
        self.memory.is_some()
    }

    #[must_use]
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    #[must_use]
    pub fn context_token_budget(&self) -> usize {
        self.context.token_budget()
    }

    /// Get the conversation history as an owned Vec (bounded by max context size).
    #[must_use]
    pub fn messages(&self) -> Vec<Message> {
        self.context.messages()
    }

    /// Get conversation history as a shared Arc slice (zero-copy).
    ///
    /// 2026 optimization: clone is O(1) — only bumps the Arc reference count.
    /// Prefer this over `messages()` when you only need read access.
    #[must_use]
    pub fn messages_arc(&self) -> std::sync::Arc<Vec<Arc<Message>>> {
        self.context.messages_arc()
    }

    /// Clear the conversation history
    pub fn clear(&mut self) {
        self.context.clear();
    }

    /// Replace conversation history at a host boundary (for example, a TUI
    /// undo snapshot) while preserving this agent's configured hard budget.
    pub fn replace_messages(&mut self, messages: Vec<Message>) {
        self.context.replace_messages(messages);
        self.context.compress_to_fit();
    }

    /// Evict the oldest unpinned context messages until the configured budget
    /// is satisfied. Hosts use this explicit boundary before persisting a
    /// compressed conversation snapshot.
    pub fn compress_to_fit(&mut self) -> usize {
        self.context.compress_to_fit()
    }

    /// Update the model identifier while retaining bounded conversation state.
    /// Hosts must also replace the provider when the identifier selects a new
    /// provider family.
    pub fn set_model(&mut self, model: String) -> Result<(), ClawError> {
        let model = model.trim();
        if model.is_empty() || model.len() > 256 {
            return Err(ClawError::Config(
                "model identifier must contain 1-256 bytes".to_string(),
            ));
        }
        self.config.model = Some(model.to_string());
        Ok(())
    }

    /// Return the currently configured model identifier.
    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.config.model.as_deref()
    }

    /// Replace the provider implementation without discarding context,
    /// scheduler state, memory, policy, or durable recovery bindings.
    pub fn replace_provider(&mut self, provider: Arc<dyn Provider>) {
        self.provider = provider;
    }

    /// Enqueue a task for later processing
    ///
    /// # Errors
    ///
    /// Returns `ClawError` if the task queue is full or the scheduler fails.
    pub async fn enqueue_task(&self, task: Task) -> Result<(), ClawError> {
        self.scheduler.enqueue(task).await
    }

    /// Process the next legacy chat task. Runtime requests must enter through
    /// `RuntimeFacade`; queued tasks carry no durable request identity.
    pub async fn process_next_task(&mut self) -> Option<Result<String, ClawError>> {
        let task = self.scheduler.dequeue().await?;
        let ephemeral = !self.durable_runtime_bound
            && self.checkpoint_manager.is_none()
            && self.graph_owner.is_none()
            && self.snapshot_fingerprint.is_none()
            && (self.task_budget.is_none() || self.implicit_budget_trace.is_some());
        Some(match task {
            Task::Chat(message) if ephemeral => self.process(&message).await,
            _ => Err(ClawError::Scheduler(
                "scheduled execution unavailable without a durable request identity; submit through RuntimeFacade"
                    .into(),
            )),
        })
    }

    /// Get the number of pending tasks in the scheduler
    pub async fn pending_tasks(&self) -> usize {
        self.scheduler.size().await
    }
}

#[cfg(test)]
mod provider_cancellation_tests {
    use super::await_provider;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::{oneshot, watch};

    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn cancellation_before_provider_poll_stops_the_call() {
        let (cancel, receiver) = watch::channel(false);
        cancel.send_replace(true);
        assert!(await_provider(Some(receiver), async { 42 }).await.is_err());
    }

    #[tokio::test]
    async fn closed_channel_without_cancellation_allows_the_call() {
        let (cancel, receiver) = watch::channel(false);
        drop(cancel);
        assert_eq!(
            await_provider(Some(receiver), async { 42 }).await.ok(),
            Some(42)
        );
    }

    #[tokio::test]
    async fn cancellation_drops_the_inflight_provider_future() {
        let (cancel, receiver) = watch::channel(false);
        let (entered, ready) = oneshot::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let guard = Dropped(Arc::clone(&dropped));
        let task = tokio::spawn(async move {
            await_provider(Some(receiver), async move {
                let _guard = guard;
                let _ = entered.send(());
                std::future::pending::<()>().await;
            })
            .await
        });
        ready.await.expect("provider future started");
        cancel.send_replace(true);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), task)
                .await
                .expect("provider task timed out")
                .expect("provider task joined")
                .is_err()
        );
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod tests;
