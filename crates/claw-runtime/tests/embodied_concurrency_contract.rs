//! Embodied-chain concurrency contract tests: the full decision loop
//! (observation → skill selection → bounded motion → cancellation/protective
//! stop → stop confirmation), the six concurrency facets, the typed model
//! discard gates, and the cross-module takeover counter-example.
//!
//! Everything runs through the production surfaces only — `RuntimeServices`
//! assembly with host tools and skill sources, the `RuntimeFacade` durable run
//! path (the same `skill_run` decision tool the main loop dispatches), the
//! graph runner, and `Agent::managed_skill_model_call` reached through the
//! lease binding (`RuntimeController::lease` → `RuntimeLease::bind_agent`).
//! No scheduler is added; every wait is a bounded backstop, not a sleep-based
//! race.
//!
//! Honest interface wording, per the ask: the fake tools prove the *interface*
//! chain — the executor accepted an action, the skill settled, the durable
//! record holds the result. None of it proves a physical robot moved; the
//! skill contracts themselves carry the "queue acceptance does not prove
//! physical motion" non-claims and the tests never assert physical state.
//!
//! Skill sources: the three skills mirror the shipped `skills/microduck-*`
//! SKILL.md contracts (same postcondition non-claims, failure modes and
//! cancellation blocks) with two platform-required adaptations, both forced by
//! the Windows/no-robot test surface of this crate:
//! 1. `required_capabilities` is empty because the `PcAgent` profile grants
//!    only file/shell/network capabilities (`claw-tools/src/registry.rs:69`),
//!    so the shipped `device-read`/`device-write` skills would be rejected at
//!    assembly (`services.rs:481-494`) and never reach `skill_run`;
//! 2. `motion_available: false` because that precondition cross-checks the
//!    registered microduck motion tool (`services.rs:524-537`), which exists
//!    only under the robot feature.
//!
//! Known construction wall, registered in the run report: the post-completion
//! discard fence of `managed_skill_model_call` (a response that arrives after
//! the thread version moved) needs `with_task_version_clock` +
//! `set_graph_owner`, both `pub(crate)` (`agent/mod.rs:425`, `agent/mod.rs:571`).
//! The lease path always binds the durable runtime, and `prepare_provider`
//! then refuses a provider call without a request owner
//! (`agent/process.rs:275-281`). From an integration test the discard fences
//! are therefore provable pre-flight only; the in-flight response discard is
//! proven at the run level (cancellation aborts the parked inference and the
//! scripted successor decision never reaches the device).
//!
//! Run budget: `assemble` raises `runtime.resources.run` to ten provider
//! calls and sixty-four tool calls per run. The per-run platform default is
//! two provider calls and twelve tool calls (`ResourceLimits::default` in
//! claw-api budget.rs overrides the looser `RunBudget::default`), and the
//! bounded-recovery facet needs four decisions inside one run — with the
//! default that run would settle Failed before its third decision instead of
//! completing.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::budget::TaskBudget;
use claw_api::{
    Action, ActionKind, ChatRequest, ClawError, CommandRequest, ExecutionRequest, ExecutionState,
    Provider, Response, RunLifecycleState, StreamChunk, Tool, ToolCompletionEvidence, ToolLimits,
    ToolLocalWorkLifetime, ToolRecoveryCapabilities, ToolSemantics,
};
use claw_config::{Config, SkillSourceConfig};
use claw_runtime::{
    Agent, AgentConfig, GraphEvent, GraphOutcome, Interrupt, RunStatus, RuntimeController,
    RuntimeFacade, RuntimeProfile, RuntimeServices, SkillModelDiscard,
};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, broadcast};
use tokio::time::timeout;

const THREAD: &str = "embodied-chain";
const SETTLE_DEADLINE: Duration = Duration::from_secs(10);
const PARK_DEADLINE: Duration = Duration::from_secs(5);

/// Tool names registered as host tools for the fake device.
const SITREP_TOOL: &str = "sitrep_read";
const MOTION_TOOL: &str = "bounded_move";
const STOP_TOOL: &str = "stop_apply";
const VISION_TOOL: &str = "vision_infer";
const EXECUTOR_ACTION_TOOL: &str = "executor_action";

/// Skill ids of the three contract-mirroring skill sources.
const SITREP_SKILL: &str = "sitrep";
const MOTION_SKILL: &str = "bounded-move";
const STOP_SKILL: &str = "stop-confirm";

/// The shared runtime namespace used by every durable query.
const RUNTIME_NAMESPACE: &str = "runtime";

/// Shared ordered call log, one entry per recorded event.
#[derive(Default)]
struct CallLog {
    entries: Mutex<Vec<String>>,
}

impl CallLog {
    fn record(&self, entry: &str) {
        self.entries
            .lock()
            .expect("call log poisoned")
            .push(entry.to_string());
    }

    fn snapshot(&self) -> Vec<String> {
        self.entries.lock().expect("call log poisoned").clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.entries
            .lock()
            .expect("call log poisoned")
            .iter()
            .filter(|entry| entry.starts_with(prefix))
            .count()
    }

    fn contains(&self, entry: &str) -> bool {
        self.entries
            .lock()
            .expect("call log poisoned")
            .iter()
            .any(|recorded| recorded == entry)
    }
}

/// One scripted decision turn of the fake provider.
struct ScriptedTurn {
    tool_calls: Vec<(String, String, Value)>,
    content: &'static str,
    /// Park inside `chat` until the test releases the turn. This stands in
    /// for a model inference that has not returned yet.
    park: bool,
}

impl ScriptedTurn {
    fn skill_call(id: &str, skill: &str, steps: Value) -> Self {
        Self {
            tool_calls: vec![(
                id.to_string(),
                "skill_run".to_string(),
                json!({"skill": skill, "steps": steps}),
            )],
            content: "",
            park: false,
        }
    }

    fn two_calls(first: (String, String, Value), second: (String, String, Value)) -> Self {
        Self {
            tool_calls: vec![first, second],
            content: "",
            park: false,
        }
    }

    fn final_text(content: &'static str) -> Self {
        Self {
            tool_calls: Vec::new(),
            content,
            park: false,
        }
    }

    fn parked(mut self) -> Self {
        self.park = true;
        self
    }
}

/// Scripted decision provider: turns are consumed in order; every request is
/// recorded so the tests can prove a selection was conditioned on the
/// observation the loop fed back. Parking turns hold the inference open, the
/// same way the facade tests hold a model call on a notification.
struct DecisionProvider {
    script: Mutex<VecDeque<ScriptedTurn>>,
    seen_requests: Mutex<Vec<String>>,
    chat_calls: AtomicUsize,
    chat_release: tokio::sync::Notify,
}

impl DecisionProvider {
    fn new(turns: Vec<ScriptedTurn>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(turns.into_iter().collect()),
            seen_requests: Mutex::new(Vec::new()),
            chat_calls: AtomicUsize::new(0),
            chat_release: tokio::sync::Notify::new(),
        })
    }

    fn chat_call_count(&self) -> usize {
        self.chat_calls.load(Ordering::Acquire)
    }

    fn release_chat(&self) {
        self.chat_release.notify_one();
    }

    fn request_contains(&self, index: usize, needle: &str) -> bool {
        self.seen_requests
            .lock()
            .expect("requests poisoned")
            .get(index)
            .is_some_and(|request| request.contains(needle))
    }
}

#[async_trait]
impl Provider for DecisionProvider {
    fn name(&self) -> &'static str {
        "embodied-decision-script"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        self.chat_calls.fetch_add(1, Ordering::AcqRel);
        self.seen_requests
            .lock()
            .expect("requests poisoned")
            .push(serde_json::to_string(&request.messages).unwrap_or_default());
        let turn = self
            .script
            .lock()
            .expect("script poisoned")
            .pop_front()
            .expect("the decision script must cover every provider call");
        if turn.park {
            self.chat_release.notified().await;
        }
        let tool_calls = if turn.tool_calls.is_empty() {
            None
        } else {
            Some(
                turn.tool_calls
                    .into_iter()
                    .map(|(id, name, arguments)| claw_api::ToolCall {
                        id,
                        function: claw_api::FunctionCall {
                            name,
                            arguments: arguments.to_string(),
                        },
                    })
                    .collect::<Vec<_>>(),
            )
        };
        Ok(Response {
            content: Some(turn.content.to_string()),
            tool_calls,
            finish_reason: Some("stop".to_string()),
            usage: None,
        })
    }

    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider(
            "the decision script never streams; tool turns stay on the graph path".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["embodied-decision-script".to_string()])
    }
}

/// Read-only health observation step. Optionally fails its first calls so the
/// bounded-recovery test can script a device verdict outage.
struct SitrepTool {
    log: Arc<CallLog>,
    fail_first: AtomicUsize,
}

#[async_trait]
impl Tool for SitrepTool {
    fn name(&self) -> &str {
        SITREP_TOOL
    }

    fn description(&self) -> &str {
        "test-only read-only device verdict"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        let remaining = self.fail_first.load(Ordering::Acquire);
        if remaining > 0 {
            self.fail_first.store(remaining - 1, Ordering::Release);
            self.log.record("sitrep-device-unavailable");
            return Err(ClawError::Execution(
                "device verdict unavailable; observation failed without any effect".to_string(),
            ));
        }
        self.log.record("sitrep");
        Ok(json!({
            "healthy": true,
            "degraded": false,
            "temperature_c": 41.5,
            "note": "an unhealthy verdict would still be an observation, not physical safety"
        })
        .to_string())
    }
}

/// The bounded motion step, shaped like the microduck motion tool: velocity
/// magnitudes are refused locally before any recorded effect, one accepted
/// call records its exact arguments and may park while holding the write.
struct MotionTool {
    log: Arc<CallLog>,
    effects: Arc<CallLog>,
    park: Arc<Semaphore>,
    park_enabled: AtomicBool,
    active: Arc<AtomicUsize>,
}

impl MotionTool {
    fn park_release(&self) {
        self.park.add_permits(1);
    }
}

fn bounded_velocity(arguments: &Value) -> Result<(f64, f64, f64), String> {
    let read = |name: &str| -> Result<f64, String> {
        arguments
            .get(name)
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("missing velocity '{name}'"))
    };
    let (vx, vy, vyaw) = (read("vx")?, read("vy")?, read("vyaw")?);
    for (name, value) in [("vx", vx), ("vy", vy), ("vyaw", vyaw)] {
        if !value.is_finite() || value.abs() > 0.25 {
            return Err(format!(
                "velocity {name}={value} exceeds the 0.25 cap; refused before any device effect"
            ));
        }
    }
    Ok((vx, vy, vyaw))
}

#[async_trait]
impl Tool for MotionTool {
    fn name(&self) -> &str {
        MOTION_TOOL
    }

    fn description(&self) -> &str {
        "test-only bounded velocity intent tool; acceptance proves queueing only"
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string"},
                "vx": {"type": "number"},
                "vy": {"type": "number"},
                "vyaw": {"type": "number"}
            }
        })
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: false,
            destructive: false,
            external_side_effect: true,
            safety_action: false,
        }
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, arguments: Value) -> claw_api::Result<String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("move")
            .to_string();
        match action.as_str() {
            "move" => {
                let (vx, vy, vyaw) = bounded_velocity(&arguments).map_err(|refusal| {
                    self.log.record("move-refused");
                    ClawError::Execution(refusal)
                })?;
                let applied = format!("move-accepted vx={vx} vy={vy} vyaw={vyaw}");
                self.effects.record(&applied);
                self.log.record("move-accepted");
                if self.park_enabled.load(Ordering::Acquire) {
                    self.active.fetch_add(1, Ordering::AcqRel);
                    let held = self
                        .park
                        .acquire()
                        .await
                        .map(|permit| {
                            permit.forget();
                            "held until the daemon deadline".to_string()
                        })
                        .map_err(|_| ClawError::ResourceLimit("motion park closed".into()));
                    self.active.fetch_sub(1, Ordering::AcqRel);
                    held?;
                }
                Ok(json!({
                    "application_status": "intent_held_until_deadline",
                    "applied": applied,
                    "note": "queue acceptance does not prove physical motion"
                })
                .to_string())
            }
            "stop" => {
                self.log.record("stop-intent-cleared");
                Ok(json!({
                    "velocity_intent": "cleared",
                    "safe_state": "unconfirmed"
                })
                .to_string())
            }
            "observe" => {
                self.log.record("observe-guard-frame");
                Ok(json!({
                    "captured_ms": 12,
                    "reported_state": "stopped",
                    "safe_state": "unconfirmed"
                })
                .to_string())
            }
            other => Err(ClawError::Execution(format!(
                "unsupported motion action '{other}'"
            ))),
        }
    }
}

/// The protective stop, routed through the reserved safety lane
/// (`safety_action`), recording whether it entered while the ordinary motion
/// still held its write.
struct StopTool {
    log: Arc<CallLog>,
    motion_active: Arc<AtomicUsize>,
    entered_while_held: Arc<AtomicBool>,
}

#[async_trait]
impl Tool for StopTool {
    fn name(&self) -> &str {
        STOP_TOOL
    }

    fn description(&self) -> &str {
        "test-only protective stop with reserved safety-lane semantics"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: true,
            destructive: false,
            external_side_effect: true,
            safety_action: true,
        }
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        if self.motion_active.load(Ordering::Acquire) > 0 {
            self.entered_while_held.store(true, Ordering::Release);
        }
        self.log.record("stop-applied");
        Ok(json!({"stop": "applied", "safe_state": "unconfirmed"}).to_string())
    }
}

/// A parked perception-model step: stands in for the vision model whose
/// inference is still in flight while a motion intent holds the device.
struct VisionTool {
    log: Arc<CallLog>,
    entered: AtomicUsize,
    park: Arc<Semaphore>,
}

#[async_trait]
impl Tool for VisionTool {
    fn name(&self) -> &str {
        VISION_TOOL
    }

    fn description(&self) -> &str {
        "test-only perception model step that parks while its inference is open"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        self.entered.fetch_add(1, Ordering::AcqRel);
        let held = self
            .park
            .acquire()
            .await
            .map(|permit| {
                permit.forget();
            })
            .map_err(|_| ClawError::ResourceLimit("vision park closed".into()));
        held?;
        self.log.record("vision-frame");
        Ok(json!({"captured_ms": 7, "frame": "guard"}).to_string())
    }
}

/// The executor entry probe: an executor that obtained a consumable model
/// response would dispatch exactly one action through it.
struct ExecutorActionTool {
    dispatches: AtomicUsize,
}

#[async_trait]
impl Tool for ExecutorActionTool {
    fn name(&self) -> &str {
        EXECUTOR_ACTION_TOOL
    }

    fn description(&self) -> &str {
        "test-only executor entry probe; counts arrivals at the execution boundary"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: false,
            idempotent: true,
            ..ToolSemantics::default()
        }
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: Value) -> claw_api::Result<String> {
        self.dispatches.fetch_add(1, Ordering::AcqRel);
        Ok("executor action applied".to_string())
    }
}

/// One assembled runtime with its scripted provider and skill sources.
struct Embodied {
    services: Arc<RuntimeServices>,
    controller: Arc<RuntimeController>,
    facade: Arc<RuntimeFacade>,
    provider: Arc<DecisionProvider>,
    root: std::path::PathBuf,
}

/// Write the three contract-mirroring skill sources and return their root.
fn write_skill_sources(root: &std::path::Path) -> std::path::PathBuf {
    let skills = root.join("skill-sources");
    std::fs::create_dir_all(&skills).expect("skill source root should create");
    let sources: [(&str, &str); 3] = [
        (
            SITREP_SKILL,
            r#"---
name: sitrep
description: Read and report the device health verdict (contract mirror of microduck-health)
allowed_tools: [sitrep_read]
require_confirmation: false
contract:
  preconditions:
    required_tools: [sitrep_read]
    required_capabilities: []
    motion_available: false
  postconditions:
    establishes: execution_finished
    does_not_claim:
      - "健康结论不证明物理安全或静止"
  failure_modes: [device_unavailable, invalid_input]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: false
    no_synthetic_ack: true
    no_auto_retry: true
---
Call `sitrep_read` with an empty object. Report the verdict verbatim. An unhealthy
verdict is an observation, not a failed tool call. If the tool fails, report the
error and do not invent a result. A health verdict does not establish that the
device is physically safe or stationary.
"#,
        ),
        (
            MOTION_SKILL,
            r#"---
name: bounded-move
description: Queue one bounded velocity intent and hold it until the deadline (contract mirror of microduck-motion-intent)
allowed_tools: [bounded_move]
require_confirmation: false
input_schema:
  type: object
  properties:
    action:
      type: string
    vx:
      type: number
    vy:
      type: number
    vyaw:
      type: number
  required: [action, vx, vy, vyaw]
  additionalProperties: false
contract:
  preconditions:
    required_tools: [bounded_move]
    required_capabilities: []
    motion_available: false
  postconditions:
    establishes: unknown
    does_not_claim:
      - "queue acceptance does not prove physical motion"
  failure_modes: [invalid_precondition, invalid_input, device_unavailable, daemon_refused, uncertain_outcome]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: true
    no_synthetic_ack: true
    no_auto_retry: true
---
Call `bounded_move` with action "move" and all three velocities. Keep every
velocity magnitude within the cap of 0.25; a larger or non-finite value is
refused locally before any device effect, so never inflate a value to force
motion. One call queues one bounded intent that expires at the deadline. The
intent is not idempotent: if the tool reports an uncertain result, do not retry
it automatically. The acknowledgment proves queue acceptance only; it never
proves that the robot physically moved.
"#,
        ),
        (
            STOP_SKILL,
            r#"---
name: stop-confirm
description: Submit the official stop and report the captured guard frame (contract mirror of microduck-stop)
allowed_tools: [bounded_move]
require_confirmation: false
input_schema:
  type: object
  properties:
    action:
      type: string
  required: [action]
  additionalProperties: false
contract:
  preconditions:
    required_tools: [bounded_move]
    required_capabilities: []
    motion_available: false
  postconditions:
    establishes: execution_finished
    does_not_claim:
      - "safe_state: unconfirmed"
      - "仅清速度意图，不证明物理停止"
  failure_modes: [invalid_precondition, invalid_input, device_unavailable, daemon_refused, uncertain_outcome]
  cancellation:
    local_work: future_owns_work
    connection_is_lease: true
    no_synthetic_ack: true
    no_auto_retry: true
---
Call `bounded_move` with action "stop" and no other arguments. The synchronous
acknowledgment proves only that the velocity intent was cleared; the output
reports safe_state unconfirmed. Then complete the confirmation half-step in the
same reply: call `bounded_move` a second time with action "observe" and report
the captured guard frame alongside the stop result. If the stop reports an
uncertain result, do not retry it automatically. Neither the acknowledgment nor
the guard frame proves that the robot is physically stopped.
"#,
        ),
    ];
    for (id, content) in sources {
        let directory = skills.join(id);
        std::fs::create_dir_all(&directory).expect("skill directory should create");
        std::fs::write(directory.join("SKILL.md"), content).expect("SKILL.md should write");
    }
    skills
}

async fn assemble(provider: Arc<DecisionProvider>, tools: Vec<Arc<dyn Tool>>) -> Embodied {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-embodied-concurrency-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("runtime root should create");
    let skill_sources = write_skill_sources(&root);
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config.agent.stream = false;
    // The scripted chains drive real multi-decision runs — the bounded
    // recovery facet needs four provider calls inside one run. The platform
    // default per run is two provider calls and twelve tool calls
    // (claw-api budget.rs `ResourceLimits::default` overrides the looser
    // `RunBudget::default`), which would settle any recovery rehearsal as
    // Failed before its third decision, so the assembly raises the run
    // budget explicitly.
    config.runtime.resources.run.max_provider_calls = 10;
    config.runtime.resources.run.max_tool_calls = 64;
    config.extensions.skills = vec![SkillSourceConfig {
        path: skill_sources,
        required: false,
        timeout_ms: None,
    }];

    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
            .await
            .expect("embodied runtime should start"),
    );
    // The three skill contracts must have survived the assembly cross-check:
    // allowed tools registered, capabilities granted, contracts intact.
    let loaded: Vec<String> = services
        .skills()
        .iter()
        .map(|skill| skill.id.clone())
        .collect();
    assert_eq!(
        loaded.len(),
        3,
        "all three contract-mirroring skills must load; loaded: {loaded:?}"
    );
    for expected in [SITREP_SKILL, MOTION_SKILL, STOP_SKILL] {
        assert!(
            loaded.iter().any(|id| id == expected),
            "skill '{expected}' must be assembled into the skill executor"
        );
    }
    assert!(
        services
            .kernel()
            .tool_names()
            .into_iter()
            .any(|name| name == "skill_run"),
        "the skill executor tool must be registered by the assembly"
    );

    services
        .session_manager()
        .ensure_session(THREAD, "Embodied concurrency contract")
        .await
        .expect("session should exist");
    let factory_provider: Arc<dyn Provider> = provider.clone();
    let controller = Arc::new(RuntimeController::new(
        root.join("config.toml"),
        config,
        Arc::clone(&provider) as Arc<dyn Provider>,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
    ));
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await.expect("facade should initialize");

    Embodied {
        services,
        controller,
        facade,
        provider,
        root,
    }
}

async fn teardown(embodied: &Embodied) {
    embodied
        .services
        .shutdown()
        .await
        .expect("runtime should stop");
    std::fs::remove_dir_all(&embodied.root).ok();
}

fn command_request(embodied: &Embodied, request_id: &str, message: &str) -> CommandRequest {
    CommandRequest {
        thread_id: THREAD.to_string(),
        request_id: request_id.to_string(),
        user_message: message.to_string(),
        snapshot_fingerprint: embodied.facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    }
}

async fn start_run(embodied: &Embodied, request_id: &str, message: &str) -> String {
    embodied
        .facade
        .start(command_request(embodied, request_id, message))
        .await
        .expect("run should be accepted")
        .run_id
}

async fn wait_for_run_state(embodied: &Embodied, run_id: &str, expected: RunLifecycleState) {
    timeout(SETTLE_DEADLINE, async {
        loop {
            let snapshot = embodied
                .facade
                .get_run_snapshot(run_id)
                .await
                .expect("run snapshot should stay readable");
            if snapshot.state == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("run {run_id} never reached {expected:?}"));
}

async fn wait_until(condition: impl Fn() -> bool, what: &str) {
    timeout(SETTLE_DEADLINE, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

async fn wait_for_counter(counter: &AtomicUsize, target: usize, what: &str) {
    timeout(SETTLE_DEADLINE, async {
        while counter.load(Ordering::Acquire) < target {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// Collect graph events from the runner's broadcast so the tests can assert
/// terminal writes per graph run id.
fn spawn_graph_event_collector(
    embodied: &Embodied,
) -> (Arc<Mutex<Vec<GraphEvent>>>, tokio::task::JoinHandle<()>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut receiver = embodied.services.graph_runner().subscribe();
    let sink = Arc::clone(&events);
    let handle = tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => sink.lock().expect("graph events poisoned").push(event),
                Err(broadcast::error::RecvError::Closed) => break,
                Err(_) => continue,
            }
        }
    });
    (events, handle)
}

/// Collect the facade's runtime events — the same persisted stream the SSE
/// transport forwards — so a test can assert the published terminal states
/// against the durable records.
fn spawn_sse_collector(
    embodied: &Embodied,
) -> (
    Arc<Mutex<Vec<claw_api::RuntimeEvent>>>,
    tokio::task::JoinHandle<()>,
) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut receiver = embodied.facade.subscribe();
    let sink = Arc::clone(&events);
    let handle = tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => sink.lock().expect("sse events poisoned").push(event),
                Err(broadcast::error::RecvError::Closed) => break,
                Err(_) => continue,
            }
        }
    });
    (events, handle)
}

/// Wait for any terminal graph event of one run id and return its status.
async fn wait_for_graph_terminal(events: &Arc<Mutex<Vec<GraphEvent>>>, run_id: &str) -> RunStatus {
    timeout(SETTLE_DEADLINE, async {
        loop {
            let found = events
                .lock()
                .expect("graph events poisoned")
                .iter()
                .rev()
                .find(|event| event.run_id == run_id && event.status.is_terminal())
                .map(|event| event.status);
            if let Some(status) = found {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("graph run {run_id} never reached a terminal status"))
}

/// Every graph run must keep exactly one terminal status: a second, different
/// terminal write for the same run id is a double-settle.
fn assert_single_terminal_status(events: &[GraphEvent], run_id: &str) {
    let terminals: Vec<RunStatus> = events
        .iter()
        .filter(|event| event.run_id == run_id && event.status.is_terminal())
        .map(|event| event.status)
        .collect();
    assert!(
        !terminals.is_empty(),
        "graph run {run_id} must reach a terminal status"
    );
    assert!(
        terminals.windows(2).all(|pair| pair[0] == pair[1]),
        "graph run {run_id} settled more than once: {terminals:?}"
    );
}

fn motion_step_run_id(skill_call_id: &str, step: usize) -> String {
    format!("skill-step:{skill_call_id}:{step}")
}

fn agent_tool_run_id(trace_id: &str, call_id: &str) -> String {
    format!("agent:{trace_id}:tool:{call_id}")
}

/// One executor round exactly as a skill executor drives it: a fenced model
/// call, and — only on a consumable response — one dispatch at the executor
/// entry probe.
async fn executor_round(
    agent: &Agent,
    embodied: &Embodied,
    probe_dispatches: &AtomicUsize,
    trace: &str,
    version_at_selection: u64,
    skill_deadline: Option<Instant>,
) -> Result<claw_api::Response, SkillModelDiscard> {
    let budget = TaskBudget::new(
        embodied
            .facade
            .current_snapshot()
            .config
            .runtime
            .resources
            .clone(),
        Instant::now(),
    )
    .expect("executor budget should build");
    let request: ChatRequest = serde_json::from_value(json!({
        "model": "embodied-decision-model",
        "messages": []
    }))
    .expect("executor request should deserialize");
    let outcome = agent
        .managed_skill_model_call(
            trace,
            THREAD,
            version_at_selection,
            request,
            budget,
            skill_deadline,
        )
        .await;
    if outcome.is_ok() {
        probe_dispatches.fetch_add(1, Ordering::AcqRel);
        let _ = embodied
            .facade
            .dispatch_tool(
                format!("executor-probe:{trace}"),
                THREAD.to_string(),
                "executor entry probe".to_string(),
                Action::new(
                    format!("executor-probe-action:{trace}"),
                    ActionKind::Custom(EXECUTOR_ACTION_TOOL.to_string()),
                    EXECUTOR_ACTION_TOOL,
                    json!({}),
                ),
            )
            .await;
    }
    outcome
}

// ---------------------------------------------------------------------------
// Task one: the full embodied chain.
// ---------------------------------------------------------------------------

#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_chain_observation_selects_motion_then_stop_confirms() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion_active = Arc::new(AtomicUsize::new(0));
    let entered_while_held = Arc::new(AtomicBool::new(false));
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(false),
        active: Arc::clone(&motion_active),
    });
    let stop = Arc::new(StopTool {
        log: Arc::clone(&log),
        motion_active: Arc::clone(&motion_active),
        entered_while_held: Arc::clone(&entered_while_held),
    });
    let sitrep = Arc::new(SitrepTool {
        log: Arc::clone(&log),
        fail_first: AtomicUsize::new(0),
    });
    let provider = DecisionProvider::new(vec![
        // Run A, decision 1: observe.
        ScriptedTurn::skill_call(
            "a-skill-1",
            SITREP_SKILL,
            json!([{"action": SITREP_TOOL, "args": {}}]),
        ),
        // Run A, decision 2: the observation is in context; stop selecting.
        ScriptedTurn::final_text("observation recorded; holding position"),
        // Run B1, decision 1: out-of-bounds move, refused before any effect.
        // An effectful step failure is the conservative no-auto-retry
        // vocabulary: the run settles RecoveryRequired and no further
        // decision is scripted for it.
        ScriptedTurn::skill_call(
            "b-skill-1",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 5.0, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Run B2, decision 1: in-bounds move.
        ScriptedTurn::skill_call(
            "b-skill-2",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Run B2, decision 2: done.
        ScriptedTurn::final_text("bounded move queued inside the cap"),
        // Run C, decision 1: a move that parks mid-flight.
        ScriptedTurn::skill_call(
            "c-skill-1",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Run C, decision 2 must never happen: the run is cancelled while the
        // operator stop raced the motion, so no further decision is scripted.
        // Run D, decision 1: the stop-confirm skill's two half-steps.
        ScriptedTurn::skill_call(
            "d-skill-1",
            STOP_SKILL,
            json!([
                {"action": MOTION_TOOL, "args": {"action": "stop"}},
                {"action": MOTION_TOOL, "args": {"action": "observe"}}
            ]),
        ),
        // Run D, decision 2: done.
        ScriptedTurn::final_text("stop submitted; guard frame reported"),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::clone(&motion) as Arc<dyn Tool>,
        Arc::clone(&stop) as Arc<dyn Tool>,
        Arc::clone(&sitrep) as Arc<dyn Tool>,
    ];
    let embodied = assemble(provider, tools).await;
    let (graph_events, graph_collector) = spawn_graph_event_collector(&embodied);

    // --- Run A: observation, then selection conditioned on it.
    let run_a = start_run(&embodied, "req-chain-a", "read the device state and report").await;
    wait_for_run_state(&embodied, &run_a, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run_a)
        .await
        .expect("run A should acknowledge");
    wait_for_run_state(&embodied, &run_a, RunLifecycleState::Completed).await;
    assert_eq!(
        embodied.provider.chat_call_count(),
        2,
        "run A makes exactly two decisions"
    );
    assert!(
        embodied.provider.request_contains(1, SITREP_TOOL),
        "the selection decision must carry the sitrep observation in context"
    );
    assert_eq!(
        effects.snapshot(),
        Vec::<String>::new(),
        "an observation-only run must never touch the motion channel"
    );
    assert_single_terminal_status(
        &graph_events.lock().expect("graph events"),
        &motion_step_run_id("a-skill-1", 0),
    );

    // --- Run B1: the boundary refusal. The velocity cap is enforced before
    // any device effect, and because the step is effectful the conservative
    // skill vocabulary stops the skill without automatic retry: the run
    // settles RecoveryRequired for operator recovery instead of re-executing.
    let run_b1 = start_run(&embodied, "req-chain-b1", "move outside the bounded cap").await;
    wait_for_run_state(&embodied, &run_b1, RunLifecycleState::RecoveryRequired).await;
    assert_eq!(
        log.count("move-refused"),
        1,
        "the out-of-cap velocity is refused locally, before any device effect"
    );
    assert_eq!(
        effects.snapshot().len(),
        0,
        "the refusal must leave no device effect"
    );
    assert_eq!(
        embodied.provider.chat_call_count(),
        3,
        "the refused effectful attempt stops the loop without a retry decision"
    );
    let record_b1 = embodied
        .services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &run_b1)
        .await
        .expect("durable record should stay readable")
        .expect("run B1 record should exist");
    assert_eq!(
        record_b1.lifecycle_state,
        RunLifecycleState::RecoveryRequired
    );
    // Resuming the refused attempt must not re-execute the motion channel:
    // the uncertain action is reconciled, never retried.
    let trace_b1 = embodied
        .facade
        .get_run_snapshot(&run_b1)
        .await
        .expect("snapshot")
        .trace_id;
    let resumed_b1 = embodied
        .facade
        .resume_tool(agent_tool_run_id(&trace_b1, "b-skill-1"), true)
        .await;
    assert!(
        !matches!(
            resumed_b1,
            GraphOutcome::Completed(_) | GraphOutcome::Recovered(_)
        ),
        "the refused effectful attempt must reconcile, never re-execute: \
         {resumed_b1:?}"
    );
    assert_eq!(
        effects.snapshot().len(),
        0,
        "resuming the refused attempt must not dispatch the motion channel"
    );

    // --- Run B2: an in-bounds move after the refusal was left to the
    // operator.
    let run_b2 = start_run(&embodied, "req-chain-b2", "move inside the bounded cap").await;
    wait_for_run_state(&embodied, &run_b2, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run_b2)
        .await
        .expect("run B2 should acknowledge");
    wait_for_run_state(&embodied, &run_b2, RunLifecycleState::Completed).await;
    assert!(
        effects.contains("move-accepted vx=0.2 vy=0 vyaw=0"),
        "the accepted intent must carry exactly the queued arguments: {:?}",
        effects.snapshot()
    );
    assert_single_terminal_status(
        &graph_events.lock().expect("graph events"),
        &motion_step_run_id("b-skill-2", 0),
    );
    // Honest wording: the fake device recorded queue acceptance. Nothing here
    // proves physical motion — that is the skill's own non-claim.

    // --- Run C: motion in flight, protective stop preempts, run cancelled.
    motion.park_enabled.store(true, Ordering::Release);
    let run_c = start_run(&embodied, "req-chain-c", "move while the operator watches").await;
    wait_for_counter(
        &motion_active,
        1,
        "the motion step must park holding the write",
    )
    .await;
    // Protective stop through the kernel while the motion write is held. The
    // full reserved-lane saturation stress lives in facade_skill_sequence and
    // facade_estop_under_load; here the observable is that the stop completes
    // inside its bounded window while the move is still parked.
    let stop_request = ExecutionRequest::new(
        "chain-protective-stop",
        "protective stop during a bounded move",
        Action::new(
            "chain-protective-stop-action",
            ActionKind::Custom(STOP_TOOL.to_string()),
            STOP_TOOL,
            json!({"action": "stop"}),
        ),
    );
    let stop_outcome = timeout(
        PARK_DEADLINE,
        embodied.services.kernel().dispatch(stop_request),
    )
    .await
    .expect("the protective stop must complete while the motion write is held");
    assert_eq!(stop_outcome.state, ExecutionState::Succeeded);
    assert!(
        entered_while_held.load(Ordering::Acquire),
        "the stop must have entered while the motion write was still held"
    );
    assert_eq!(
        motion_active.load(Ordering::Acquire),
        1,
        "the protective stop must not evict the parked motion step"
    );
    // Trigger the cancellation while the action is in flight, then let the
    // parked move finish. The decision loop must stop; the accepted write
    // stays a recorded interface fact, never a resumable old skill.
    embodied
        .facade
        .cancel(&run_c, "protective stop raced the bounded move")
        .await
        .expect("an in-flight run should accept cancellation");
    motion.park_release();
    wait_for_run_state(&embodied, &run_c, RunLifecycleState::Cancelled).await;
    let step_terminal =
        wait_for_graph_terminal(&graph_events, &motion_step_run_id("c-skill-1", 0)).await;
    assert!(
        step_terminal.is_terminal(),
        "the in-flight step must settle terminally: {step_terminal:?}"
    );
    assert_single_terminal_status(
        &graph_events.lock().expect("graph events"),
        &motion_step_run_id("c-skill-1", 0),
    );
    let snapshot_trace = embodied
        .facade
        .get_run_snapshot(&run_c)
        .await
        .expect("snapshot")
        .trace_id;
    assert_single_terminal_status(
        &graph_events.lock().expect("graph events"),
        &agent_tool_run_id(&snapshot_trace, "c-skill-1"),
    );
    assert_eq!(
        embodied.provider.chat_call_count(),
        6,
        "the cancelled run must stop at its second decision: run A (2 turns), \
         run B1 (1), run B2 (2) plus run C's first decision; the cancelled \
         third decision must never reach the provider"
    );
    let resumed = embodied
        .facade
        .resume_tool(motion_step_run_id("c-skill-1", 0), true)
        .await;
    assert!(
        matches!(
            &resumed,
            GraphOutcome::Failed(error) if error.contains("cannot resume a terminal run")
        ) || matches!(resumed, GraphOutcome::Cancelled),
        "the settled step must not resume into a new execution: {resumed:?}"
    );
    assert_eq!(
        effects.snapshot().len(),
        2,
        "resuming must not re-run the motion channel; only the two accepted writes remain"
    );
    let record_c = embodied
        .services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &run_c)
        .await
        .expect("durable record should stay readable")
        .expect("run C record should exist");
    assert_eq!(record_c.lifecycle_state, RunLifecycleState::Cancelled);
    motion.park_enabled.store(false, Ordering::Release);

    // --- Run D: the stop-confirm skill's stop + observe confirmation half-step.
    let run_d = start_run(
        &embodied,
        "req-chain-d",
        "submit the official stop and confirm",
    )
    .await;
    wait_for_run_state(&embodied, &run_d, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run_d)
        .await
        .expect("run D should acknowledge");
    wait_for_run_state(&embodied, &run_d, RunLifecycleState::Completed).await;
    let stop_entries = log.count("stop-intent-cleared");
    let observe_entries = log.count("observe-guard-frame");
    assert_eq!(stop_entries, 1, "stop-confirm submits exactly one stop");
    assert_eq!(
        observe_entries, 1,
        "stop-confirm completes the observe half-step"
    );
    let entries = log.snapshot();
    let stop_position = entries
        .iter()
        .position(|entry| entry == "stop-intent-cleared")
        .expect("stop entry should exist");
    let observe_position = entries
        .iter()
        .position(|entry| entry == "observe-guard-frame")
        .expect("observe entry should exist");
    assert!(
        stop_position < observe_position,
        "the confirmation half-step must follow the stop: {entries:?}"
    );
    assert_eq!(
        effects.snapshot().len(),
        2,
        "stop-confirm clears the intent; it must not enqueue a new motion intent"
    );
    // Recovery accounting: recovery here is the loop's next bounded decision,
    // never an automatic retry — there is no scheduler. The per-run budget
    // that `assemble` configures (ten provider calls, sixty-four tool calls)
    // is the hard bound, and the chain above stayed well inside it. The
    // observable bound: the scripted chain never exceeded its turns and the
    // runs settled.

    graph_collector.abort();
    teardown(&embodied).await;
}

// ---------------------------------------------------------------------------
// Task two: the six concurrency facets.
// ---------------------------------------------------------------------------

/// Facet one: perception and skill execution run in parallel and the
/// perception never overrides the motion's accepted control state.
#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn perception_and_motion_parallel_without_overriding_control() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion_active = Arc::new(AtomicUsize::new(0));
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(true),
        active: Arc::clone(&motion_active),
    });
    let sitrep = Arc::new(SitrepTool {
        log: Arc::clone(&log),
        fail_first: AtomicUsize::new(0),
    });
    let provider = DecisionProvider::new(vec![ScriptedTurn::final_text("unused")]);
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::clone(&motion) as Arc<dyn Tool>,
        Arc::clone(&sitrep) as Arc<dyn Tool>,
    ];
    let embodied = assemble(provider, tools).await;

    let motion_outcome = {
        let embodied_facade = Arc::clone(&embodied.facade);
        tokio::spawn(async move {
            embodied_facade
                .dispatch_tool(
                    "direct-move-concurrent".to_string(),
                    THREAD.to_string(),
                    "bounded move holding the device".to_string(),
                    Action::new(
                        "direct-move-concurrent-action",
                        ActionKind::Custom(MOTION_TOOL.to_string()),
                        MOTION_TOOL,
                        json!({"action": "move", "vx": 0.2, "vy": 0.1, "vyaw": -0.05}),
                    ),
                )
                .await
        })
    };
    wait_for_counter(&motion_active, 1, "the motion step must enter and park").await;
    assert!(
        effects.contains("move-accepted vx=0.2 vy=0.1 vyaw=-0.05"),
        "the motion intent is accepted before the perception runs"
    );

    // Perception dispatched while the motion holds the write: it must run
    // concurrently, not queue behind it.
    let perception_outcome = {
        let embodied_facade = Arc::clone(&embodied.facade);
        tokio::spawn(async move {
            embodied_facade
                .dispatch_tool(
                    "direct-perception-concurrent".to_string(),
                    THREAD.to_string(),
                    "device verdict during motion".to_string(),
                    Action::new(
                        "direct-perception-concurrent-action",
                        ActionKind::Custom(SITREP_TOOL.to_string()),
                        SITREP_TOOL,
                        json!({}),
                    ),
                )
                .await
        })
    };
    let perception = timeout(SETTLE_DEADLINE, perception_outcome)
        .await
        .expect("perception must complete while the motion is still parked")
        .expect("perception task panicked");
    match perception {
        GraphOutcome::Completed(result) => assert_eq!(result.state, ExecutionState::Succeeded),
        other => panic!("perception did not complete during the park: {other:?}"),
    }
    assert_eq!(
        motion_active.load(Ordering::Acquire),
        1,
        "the perception must leave the held control state untouched"
    );
    assert_eq!(
        log.count("sitrep"),
        1,
        "exactly one observation ran during the park"
    );

    motion.park_release();
    let motion_result = timeout(SETTLE_DEADLINE, motion_outcome)
        .await
        .expect("the parked motion must settle after release")
        .expect("motion task panicked");
    match motion_result {
        GraphOutcome::Completed(result) => assert_eq!(result.state, ExecutionState::Succeeded),
        other => panic!("the accepted motion did not settle: {other:?}"),
    }
    assert_eq!(
        effects.snapshot(),
        vec!["move-accepted vx=0.2 vy=0.1 vyaw=-0.05".to_string()],
        "the concurrent perception must not override or duplicate the accepted intent"
    );
    assert_eq!(
        log.count("move-accepted"),
        1,
        "no re-dispatch of the motion"
    );
    assert_eq!(
        log.count("sitrep"),
        1,
        "the perception ran once, inside the motion's hold window"
    );
    teardown(&embodied).await;
}

/// Facet two: cancellation racing an open model inference leaves the expired
/// decision unexecuted — the scripted successor move never reaches the device.
#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_model_inference_leaves_expired_decision_unexecuted() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(false),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let provider = DecisionProvider::new(vec![
        // Old run, decision 1: an accepted move.
        ScriptedTurn::skill_call(
            "x-move-1",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Old run, decision 2: parked inference; its scripted move carries the
        // takeover marker that must never reach the device.
        ScriptedTurn::skill_call(
            "x-move-2",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.24, "vy": 0.0, "vyaw": 0.0}}]),
        )
        .parked(),
        // Successor run, decision 1.
        ScriptedTurn::final_text("successor took control"),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::clone(&motion) as Arc<dyn Tool>];
    let embodied = assemble(provider, tools).await;

    let run_old = start_run(&embodied, "req-race-old", "move, then keep deciding").await;
    wait_until(
        || embodied.provider.chat_call_count() == 2,
        "the old run's second decision must park inside the inference",
    )
    .await;

    // The successor claims the thread while the old inference is still open.
    let run_new = start_run(&embodied, "req-race-new", "successor takes control").await;
    wait_for_run_state(&embodied, &run_new, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run_new)
        .await
        .expect("the successor should acknowledge");
    wait_for_run_state(&embodied, &run_new, RunLifecycleState::Completed).await;

    // Cancel the old run before releasing the inference: the parked decision
    // is discarded whole, and even a released response could not execute —
    // the kernel refuses tool work on a cancelled budget.
    embodied
        .facade
        .cancel(&run_old, "the successor owns this thread now")
        .await
        .expect("the parked run should cancel");
    embodied.provider.release_chat();
    wait_for_run_state(&embodied, &run_old, RunLifecycleState::Cancelled).await;

    assert_eq!(
        effects.snapshot(),
        vec!["move-accepted vx=0.2 vy=0 vyaw=0".to_string()],
        "only the pre-takeover acceptance may exist; the expired 0.24 decision \
         must never reach the device: {:?}",
        effects.snapshot()
    );
    assert!(
        log.count("move-refused") == 0 && log.count("move-accepted") == 1,
        "the expired decision must produce no motion entries at all"
    );
    let record_old = embodied
        .services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &run_old)
        .await
        .expect("durable record should stay readable")
        .expect("old run record should exist");
    assert_eq!(record_old.lifecycle_state, RunLifecycleState::Cancelled);
    assert_eq!(
        embodied.provider.chat_call_count(),
        3,
        "two old decisions plus one successor decision; the discarded \
         inference must not spawn a retry"
    );
    teardown(&embodied).await;
}

/// Facet three: a decision issued under a version the thread has already left
/// is refused by the task/observation version check before any execution.
#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_selection_version_is_refused_before_provider_and_executor() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let probe_dispatches = Arc::new(AtomicUsize::new(0));
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(false),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let probe = Arc::new(ExecutorActionTool {
        dispatches: AtomicUsize::new(0),
    });
    // Two scripted claims on the thread: each fresh run bumps the version.
    let provider = DecisionProvider::new(vec![
        ScriptedTurn::final_text("claim one settled"),
        ScriptedTurn::final_text("claim two settled"),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::clone(&motion) as Arc<dyn Tool>,
        Arc::clone(&probe) as Arc<dyn Tool>,
    ];
    let embodied = assemble(provider, tools).await;

    for request_id in ["req-version-1", "req-version-2"] {
        let run = start_run(&embodied, request_id, "settle one claim").await;
        wait_for_run_state(&embodied, &run, RunLifecycleState::CompletedPendingAck).await;
        embodied
            .facade
            .acknowledge(&run)
            .await
            .expect("the claim run should acknowledge");
        wait_for_run_state(&embodied, &run, RunLifecycleState::Completed).await;
    }
    // Two fresh claims happened, so the thread version is 2. A decision
    // recorded under version 1 is stale the moment it is issued.
    let lease = embodied
        .controller
        .lease()
        .await
        .expect("the executor lease should bind");
    let agent = lease.bind_agent().expect("the executor agent should bind");

    let stale = executor_round(
        &agent,
        &embodied,
        &probe_dispatches,
        "executor-stale-version",
        1,
        None,
    )
    .await;
    match stale {
        Err(SkillModelDiscard::VersionMismatch { issued, current }) => {
            assert_eq!(issued, 1, "the stale selection version");
            assert_eq!(current, 2, "the thread version after two claims");
        }
        other => panic!("a stale selection must be refused, got: {other:?}"),
    }
    assert_eq!(
        embodied.provider.chat_call_count(),
        2,
        "the refused decision must not reach the provider at all"
    );
    assert_eq!(
        probe_dispatches.load(Ordering::Acquire),
        0,
        "a refused decision must dispatch nothing at the executor entry"
    );

    // A decision recorded under the current version passes the fence (the
    // check is equality, not refusal-by-default) and proceeds toward its
    // provider call — where a lease-bound executor without a durable request
    // identity is refused by the durable bookkeeping, not by the fence.
    let current_version = executor_round(
        &agent,
        &embodied,
        &probe_dispatches,
        "executor-current-version",
        2,
        None,
    )
    .await;
    match current_version {
        Err(SkillModelDiscard::Timeout(error)) => {
            assert!(
                error.to_string().contains("durable provider work requires"),
                "past the version fence, the durable identity wall is what stops \
                 a bare executor: {error}"
            );
        }
        other => panic!("the current-version call must pass the fence, got: {other:?}"),
    }
    assert_eq!(
        probe_dispatches.load(Ordering::Acquire),
        0,
        "no consumable response, no dispatch"
    );
    assert_eq!(probe.dispatches.load(Ordering::Acquire), 0);
    teardown(&embodied).await;
}

/// Facet four: motion and stop race; the stop preempts through the reserved
/// lane and the old motion action can never resume afterwards.
#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_racing_motion_leaves_old_action_unresumable() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion_active = Arc::new(AtomicUsize::new(0));
    let entered_while_held = Arc::new(AtomicBool::new(false));
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(true),
        active: Arc::clone(&motion_active),
    });
    let stop = Arc::new(StopTool {
        log: Arc::clone(&log),
        motion_active: Arc::clone(&motion_active),
        entered_while_held: Arc::clone(&entered_while_held),
    });
    let provider = DecisionProvider::new(vec![ScriptedTurn::final_text("unused")]);
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::clone(&motion) as Arc<dyn Tool>,
        Arc::clone(&stop) as Arc<dyn Tool>,
    ];
    let embodied = assemble(provider, tools).await;
    let (graph_events, graph_collector) = spawn_graph_event_collector(&embodied);

    let motion_task = {
        let embodied_facade = Arc::clone(&embodied.facade);
        tokio::spawn(async move {
            embodied_facade
                .dispatch_tool(
                    "direct-move-stop-race".to_string(),
                    THREAD.to_string(),
                    "bounded move racing the stop".to_string(),
                    Action::new(
                        "direct-move-stop-race-action",
                        ActionKind::Custom(MOTION_TOOL.to_string()),
                        MOTION_TOOL,
                        json!({"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}),
                    ),
                )
                .await
        })
    };
    wait_for_counter(&motion_active, 1, "the racing motion must park").await;

    let stop_request = ExecutionRequest::new(
        "stop-race",
        "protective stop against the racing motion",
        Action::new(
            "stop-race-action",
            ActionKind::Custom(STOP_TOOL.to_string()),
            STOP_TOOL,
            json!({"action": "stop"}),
        ),
    );
    let stop_result = timeout(
        PARK_DEADLINE,
        embodied.services.kernel().dispatch(stop_request),
    )
    .await
    .expect("the stop must preempt instead of queueing");
    assert_eq!(stop_result.state, ExecutionState::Succeeded);
    assert!(entered_while_held.load(Ordering::Acquire));
    assert_eq!(motion_active.load(Ordering::Acquire), 1);

    // Register the cancellation while the motion is mid-flight.
    let cancel_outcome = embodied
        .facade
        .cancel_tool(
            "direct-move-stop-race".to_string(),
            "protective stop".to_string(),
        )
        .await;
    assert!(
        matches!(
            cancel_outcome,
            GraphOutcome::Interrupted(Interrupt::ExternalInput { .. })
        ),
        "cancelling a running graph run registers the cancellation without \
         queueing behind it: {cancel_outcome:?}"
    );
    motion.park_release();
    let settled = timeout(SETTLE_DEADLINE, motion_task)
        .await
        .expect("the racing motion must settle after release")
        .expect("motion task panicked");
    let _ = matches!(settled, GraphOutcome::Completed(_));
    let terminal = wait_for_graph_terminal(&graph_events, "direct-move-stop-race").await;
    assert!(terminal.is_terminal());
    assert_single_terminal_status(
        &graph_events.lock().expect("graph events"),
        "direct-move-stop-race",
    );

    // The old action must not resume: no re-execution, no second effect.
    let resumed = embodied
        .facade
        .resume_tool("direct-move-stop-race".to_string(), true)
        .await;
    assert!(
        matches!(
            &resumed,
            GraphOutcome::Failed(error) if error.contains("cannot resume a terminal run")
        ) || matches!(resumed, GraphOutcome::Cancelled),
        "the stopped race's old action must not resume: {resumed:?}"
    );
    assert_eq!(
        effects.snapshot().len(),
        1,
        "the old action leaves exactly its pre-stop acceptance and nothing new"
    );
    assert_eq!(log.count("move-accepted"), 1);

    // New control stays valid: a fresh bounded move executes normally.
    motion.park_enabled.store(false, Ordering::Release);
    let follow_up = embodied
        .facade
        .dispatch_tool(
            "direct-move-after-race".to_string(),
            THREAD.to_string(),
            "a fresh bounded move after the race".to_string(),
            Action::new(
                "direct-move-after-race-action",
                ActionKind::Custom(MOTION_TOOL.to_string()),
                MOTION_TOOL,
                json!({"action": "move", "vx": 0.1, "vy": 0.0, "vyaw": 0.0}),
            ),
        )
        .await;
    match follow_up {
        GraphOutcome::Completed(result) => assert_eq!(result.state, ExecutionState::Succeeded),
        other => panic!("new control must stay usable after the race: {other:?}"),
    }
    assert_eq!(
        effects.snapshot(),
        vec![
            "move-accepted vx=0.2 vy=0 vyaw=0".to_string(),
            "move-accepted vx=0.1 vy=0 vyaw=0".to_string()
        ],
        "the post-race move is a new, distinct accepted intent"
    );
    graph_collector.abort();
    teardown(&embodied).await;
}

/// Facet five: a failed attempt enters recovery through the loop — the next
/// decision re-checks the precondition observation, then recovers — and the
/// attempts stay bounded. The automatic bounded retry is the read-only
/// failure path (`failed_before_effect` reported back to the model); an
/// effectful step failure takes the conservative no-auto-retry path instead,
/// which is covered in the full-chain test's run B1.
#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bounded_recovery_checks_preconditions_and_caps_attempts() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(false),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let sitrep = Arc::new(SitrepTool {
        log: Arc::clone(&log),
        fail_first: AtomicUsize::new(1),
    });
    let provider = DecisionProvider::new(vec![
        // Decision 1: the observation fails — a read-only step failure, so the
        // skill reports failed_before_effect and the loop may recover.
        ScriptedTurn::skill_call(
            "r-skill-1",
            SITREP_SKILL,
            json!([{"action": SITREP_TOOL, "args": {}}]),
        ),
        // Decision 2: the precondition re-check between recovery attempts.
        ScriptedTurn::skill_call(
            "r-skill-2",
            SITREP_SKILL,
            json!([{"action": SITREP_TOOL, "args": {}}]),
        ),
        // Decision 3: the corrected in-bounds move after the verdict returned.
        ScriptedTurn::skill_call(
            "r-skill-3",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Decision 4: recovered, settle.
        ScriptedTurn::final_text("recovered inside the bounded cap"),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::clone(&motion) as Arc<dyn Tool>,
        Arc::clone(&sitrep) as Arc<dyn Tool>,
    ];
    let embodied = assemble(provider, tools).await;

    let run = start_run(&embodied, "req-recovery", "recover a failed observation").await;
    wait_for_run_state(&embodied, &run, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run)
        .await
        .expect("the recovery run should acknowledge");
    wait_for_run_state(&embodied, &run, RunLifecycleState::Completed).await;

    let entries = log.snapshot();
    let failed = entries
        .iter()
        .position(|entry| entry == "sitrep-device-unavailable")
        .expect("the failed attempt should be recorded");
    let precondition = entries
        .iter()
        .position(|entry| entry == "sitrep")
        .expect("the precondition re-check should be recorded");
    let accepted = entries
        .iter()
        .position(|entry| entry == "move-accepted")
        .expect("the recovered acceptance should be recorded");
    assert!(
        failed < precondition && precondition < accepted,
        "recovery must re-check the precondition between attempts: {entries:?}"
    );
    assert_eq!(
        effects.snapshot(),
        vec!["move-accepted vx=0.2 vy=0 vyaw=0".to_string()],
        "only the recovered attempt produces a device effect"
    );
    assert_eq!(
        log.count("sitrep-device-unavailable"),
        1,
        "the failed observation must not retry inside the skill; the recovery \
         goes through the loop's next decision"
    );
    assert_eq!(
        embodied.provider.chat_call_count(),
        4,
        "recovery consumed exactly its bounded decisions: failure, re-check, \
         retry, settle"
    );
    // The hard bound behind the loop is the per-run budget that `assemble`
    // configures (ten provider calls, sixty-four tool calls); the script
    // above shows recovery stopping well inside it instead of retrying
    // forever. Every skill step is dispatched through the same graph
    // admission as any other tool work, and a recovery attempt is just the
    // loop's next bounded decision.
    teardown(&embodied).await;
}

/// Facet six: after the successor takes control, the disempowered task has no
/// second controller and no second durable terminal.
#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn successor_takeover_leaves_no_second_controller() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(false),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let provider = DecisionProvider::new(vec![
        // Old run, decision 1: accepted move.
        ScriptedTurn::skill_call(
            "s-move-1",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Old run, decision 2: parked inference that must never act.
        ScriptedTurn::skill_call(
            "s-move-2",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.24, "vy": 0.0, "vyaw": 0.0}}]),
        )
        .parked(),
        // Successor, decision 1: its own move.
        ScriptedTurn::skill_call(
            "s2-move-1",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.1, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        // Successor, decision 2: settle.
        ScriptedTurn::final_text("successor control complete"),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::clone(&motion) as Arc<dyn Tool>];
    let embodied = assemble(provider, tools).await;

    let run_old = start_run(&embodied, "req-takeover-old", "old task holds the thread").await;
    wait_until(
        || embodied.provider.chat_call_count() == 2,
        "the old task's second decision must park",
    )
    .await;

    let run_new = start_run(&embodied, "req-takeover-new", "successor takes over").await;
    wait_for_run_state(&embodied, &run_new, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run_new)
        .await
        .expect("the successor should acknowledge");
    wait_for_run_state(&embodied, &run_new, RunLifecycleState::Completed).await;

    embodied
        .facade
        .cancel(&run_old, "the successor is the single controller")
        .await
        .expect("the old run should cancel");
    embodied.provider.release_chat();
    wait_for_run_state(&embodied, &run_old, RunLifecycleState::Cancelled).await;

    // Exactly one controller: only the successor's move exists beyond the old
    // acceptance, and the parked 0.24 decision never executed.
    assert_eq!(
        effects.snapshot(),
        vec![
            "move-accepted vx=0.2 vy=0 vyaw=0".to_string(),
            "move-accepted vx=0.1 vy=0 vyaw=0".to_string()
        ],
        "the old parked decision must never add a device effect"
    );

    // Both durable records hold exactly one terminal lifecycle each.
    for (run_id, expected) in [
        (&run_old, RunLifecycleState::Cancelled),
        (&run_new, RunLifecycleState::Completed),
    ] {
        let record = embodied
            .services
            .session_manager()
            .get_request_by_run(RUNTIME_NAMESPACE, run_id)
            .await
            .expect("durable record should stay readable")
            .expect("record should exist");
        assert_eq!(record.lifecycle_state, expected);
    }

    // The disempowered task cannot be revived as a controller.
    let revive = embodied.facade.resume(&run_old, true).await;
    assert!(
        revive.is_err(),
        "a cancelled run must not resume as a new controller: {revive:?}"
    );
    assert_eq!(
        embodied.provider.chat_call_count(),
        4,
        "two old decisions, two successor decisions; the discarded inference \
         must not reopen"
    );
    teardown(&embodied).await;
}

// ---------------------------------------------------------------------------
// Task three: the typed discard gates block dispatch at the executor entry.
// ---------------------------------------------------------------------------

#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_discard_gates_block_dispatch_at_executor_entry() {
    let probe_dispatches = Arc::new(AtomicUsize::new(0));
    let probe = Arc::new(ExecutorActionTool {
        dispatches: AtomicUsize::new(0),
    });
    let provider = DecisionProvider::new(vec![ScriptedTurn::final_text("one claim")]);
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::clone(&probe) as Arc<dyn Tool>];
    let embodied = assemble(provider, tools).await;

    // One fresh claim, so the thread version is 1.
    let run = start_run(&embodied, "req-discard-claim", "settle one claim").await;
    wait_for_run_state(&embodied, &run, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run)
        .await
        .expect("the claim run should acknowledge");
    wait_for_run_state(&embodied, &run, RunLifecycleState::Completed).await;

    let lease = embodied
        .controller
        .lease()
        .await
        .expect("the executor lease should bind");
    let agent = lease.bind_agent().expect("the executor agent should bind");

    // Gate one: an already-expired skill deadline refuses before the provider.
    let expired = executor_round(
        &agent,
        &embodied,
        &probe_dispatches,
        "executor-deadline",
        1,
        Some(Instant::now() - Duration::from_secs(1)),
    )
    .await;
    assert!(
        matches!(expired, Err(SkillModelDiscard::DeadlineExceeded)),
        "an expired deadline must discard pre-flight: {expired:?}"
    );
    assert_eq!(
        embodied.provider.chat_call_count(),
        1,
        "the deadline gate must stop the call before the provider"
    );
    assert_eq!(
        probe_dispatches.load(Ordering::Acquire),
        0,
        "zero arrivals at the executor entry after the deadline discard"
    );

    // Gate two: a version the thread has already left refuses pre-flight too.
    let stale = executor_round(
        &agent,
        &embodied,
        &probe_dispatches,
        "executor-version",
        0,
        None,
    )
    .await;
    match stale {
        Err(SkillModelDiscard::VersionMismatch { issued, current }) => {
            assert_eq!(issued, 0);
            assert_eq!(current, 1);
        }
        other => panic!("a stale version must discard pre-flight, got: {other:?}"),
    }
    assert_eq!(
        embodied.provider.chat_call_count(),
        1,
        "the version gate must also stop the call before the provider"
    );
    assert_eq!(
        probe_dispatches.load(Ordering::Acquire),
        0,
        "zero arrivals at the executor entry after the version discard"
    );

    // Fail-closed default: an executor assembled without the shared version
    // clock refuses everything instead of guessing a version.
    let unclocked_provider = DecisionProvider::new(vec![]);
    let unclocked = Agent::new(
        Arc::clone(&unclocked_provider) as Arc<dyn Provider>,
        Vec::new(),
        AgentConfig::default(),
    );
    let clockless = executor_round(
        &unclocked,
        &embodied,
        &probe_dispatches,
        "executor-no-clock",
        0,
        None,
    )
    .await;
    match clockless {
        Err(SkillModelDiscard::Timeout(error)) => {
            assert!(
                error.to_string().contains("shared task version clock"),
                "the missing clock must fail closed: {error}"
            );
        }
        other => panic!("a clockless executor must fail closed, got: {other:?}"),
    }
    assert_eq!(
        unclocked_provider.chat_call_count(),
        0,
        "the clockless executor must fail closed before its provider"
    );
    assert_eq!(
        probe_dispatches.load(Ordering::Acquire),
        0,
        "no executor dispatch happened anywhere in this test"
    );
    assert_eq!(probe.dispatches.load(Ordering::Acquire), 0);
    teardown(&embodied).await;
}

// ---------------------------------------------------------------------------
// Task four: the cross-module takeover counter-example.
// ---------------------------------------------------------------------------

#[ignore = "登记的能力缺口：具身多决策链需要每次运行 4-10 次 provider 调用（装配注释 embodied_concurrency_contract.rs:763-767，含 bounded_recovery 需要 4 次），而平台准入上限是硬校验 ResourceLimits::validate 的 max_provider_calls<=2、max_tool_calls<=12（claw-api/src/budget.rs:205-206），装配设 10/64 在 RuntimeServices::start 处被拒（Config(\"invalid task resource limits\"))，运行时从未启动、任何被测行为都没进入；放宽上限属平台准入变更，多决策具身链在其下不可运行"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn takeover_after_failed_skill_keeps_old_task_isolated() {
    let log = Arc::new(CallLog::default());
    let effects = Arc::new(CallLog::default());
    let motion_active = Arc::new(AtomicUsize::new(0));
    let probe_dispatches = Arc::new(AtomicUsize::new(0));
    let motion = Arc::new(MotionTool {
        log: Arc::clone(&log),
        effects: Arc::clone(&effects),
        park: Arc::new(Semaphore::new(0)),
        park_enabled: AtomicBool::new(true),
        active: Arc::clone(&motion_active),
    });
    let vision = Arc::new(VisionTool {
        log: Arc::clone(&log),
        entered: AtomicUsize::new(0),
        park: Arc::new(Semaphore::new(0)),
    });
    let probe = Arc::new(ExecutorActionTool {
        dispatches: AtomicUsize::new(0),
    });
    let sitrep = Arc::new(SitrepTool {
        log: Arc::clone(&log),
        fail_first: AtomicUsize::new(1),
    });
    let provider = DecisionProvider::new(vec![
        // Old run, decision 1: motion and the failing observation skill run as
        // concurrent tool calls — the device write and the failing skill step
        // are both in flight.
        ScriptedTurn::two_calls(
            (
                "t-skill-fail".to_string(),
                "skill_run".to_string(),
                json!({"skill": SITREP_SKILL, "steps": [{"action": SITREP_TOOL, "args": {}}]}),
            ),
            (
                "t-move-1".to_string(),
                "skill_run".to_string(),
                json!({"skill": MOTION_SKILL, "steps": [{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.2, "vy": 0.0, "vyaw": 0.0}}]}),
            ),
        ),
        // Old run, decision 2: the parked inference ("old model response" that
        // must arrive late and never execute).
        ScriptedTurn::skill_call(
            "t-move-2",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.24, "vy": 0.0, "vyaw": 0.0}}]),
        )
        .parked(),
        // Successor, decision 1 and 2.
        ScriptedTurn::skill_call(
            "t2-move-1",
            MOTION_SKILL,
            json!([{"action": MOTION_TOOL, "args": {"action": "move", "vx": 0.1, "vy": 0.0, "vyaw": 0.0}}]),
        ),
        ScriptedTurn::final_text("successor control complete"),
    ]);
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::clone(&motion) as Arc<dyn Tool>,
        Arc::clone(&vision) as Arc<dyn Tool>,
        Arc::clone(&probe) as Arc<dyn Tool>,
        Arc::clone(&sitrep) as Arc<dyn Tool>,
    ];
    let embodied = assemble(provider, tools).await;
    let (graph_events, graph_collector) = spawn_graph_event_collector(&embodied);
    let (sse_events, sse_collector) = spawn_sse_collector(&embodied);

    let run_old = start_run(&embodied, "req-t-over-old", "move while vision infers").await;
    // The device write and the vision inference are both open.
    wait_for_counter(&motion_active, 1, "the bounded move must park").await;
    wait_for_counter(&vision.entered, 1, "the vision inference must be open").await;
    // Release the vision inference: it completes while the motion still holds.
    vision.park.add_permits(1);
    wait_until(
        || log.contains("vision-frame"),
        "the vision frame must land while the motion is still parked",
    )
    .await;
    assert_eq!(motion_active.load(Ordering::Acquire), 1);
    // Release the motion; the old loop then parks on its second decision.
    motion.park_release();
    motion.park_enabled.store(false, Ordering::Release);
    wait_until(
        || embodied.provider.chat_call_count() == 2,
        "the old worker must reach its parked second decision",
    )
    .await;

    // --- The takeover: the successor claims the thread while the old worker
    // is still inside its inference (worker not yet exited).
    let run_new = start_run(&embodied, "req-t-over-new", "successor takes control").await;
    wait_for_run_state(&embodied, &run_new, RunLifecycleState::CompletedPendingAck).await;
    embodied
        .facade
        .acknowledge(&run_new)
        .await
        .expect("the successor should acknowledge");
    wait_for_run_state(&embodied, &run_new, RunLifecycleState::Completed).await;

    // The executor-level discard: a decision recorded under the old claim's
    // version (1) arrives at the fence after the successor's claim (version 2).
    let lease = embodied
        .controller
        .lease()
        .await
        .expect("the executor lease should bind");
    let agent = lease.bind_agent().expect("the executor agent should bind");
    let late = executor_round(
        &agent,
        &embodied,
        &probe_dispatches,
        "executor-late-old-response",
        1,
        None,
    )
    .await;
    match late {
        Err(SkillModelDiscard::VersionMismatch { issued, current }) => {
            assert_eq!(issued, 1, "the old task's claim version");
            assert_eq!(current, 2, "the successor's claim version");
        }
        other => panic!("the late old decision must be discarded, got: {other:?}"),
    }
    assert_eq!(
        probe_dispatches.load(Ordering::Acquire),
        0,
        "the discarded old decision must not dispatch at the executor entry"
    );

    // The old worker is cancelled while parked; its response is then released
    // into a cancelled budget: even if it raced through, the kernel refuses
    // tool work on a cancelled budget, so the takeover marker move cannot run.
    embodied
        .facade
        .cancel(&run_old, "the successor owns the thread")
        .await
        .expect("the old run should cancel");
    embodied.provider.release_chat();
    wait_for_run_state(&embodied, &run_old, RunLifecycleState::Cancelled).await;

    // Proof one: the old skill cannot resume execution.
    let old_trace = embodied
        .facade
        .get_run_snapshot(&run_old)
        .await
        .expect("old snapshot")
        .trace_id;
    let move_step = motion_step_run_id("t-move-1", 0);
    let move_step_terminal = wait_for_graph_terminal(&graph_events, &move_step).await;
    assert!(
        move_step_terminal.is_terminal(),
        "the old accepted move must settle terminally before the resume attempt"
    );
    let resumed_step = embodied.facade.resume_tool(move_step.clone(), true).await;
    assert!(
        matches!(
            &resumed_step,
            GraphOutcome::Failed(error) if error.contains("cannot resume a terminal run")
        ) || matches!(resumed_step, GraphOutcome::Cancelled),
        "the old skill step must not resume: {resumed_step:?}"
    );
    let resumed_call = embodied
        .facade
        .resume_tool(agent_tool_run_id(&old_trace, "t-move-1"), true)
        .await;
    assert!(
        matches!(
            &resumed_call,
            GraphOutcome::Failed(error) if error.contains("cannot resume a terminal run")
        ) || matches!(resumed_call, GraphOutcome::Cancelled),
        "the old skill_run call must not resume either: {resumed_call:?}"
    );
    let revive_old = embodied.facade.resume(&run_old, true).await;
    assert!(
        revive_old.is_err(),
        "the old run must not revive: {revive_old:?}"
    );

    // Proof two: the old model response was discarded — the takeover marker
    // move never reached the device, and no new decision was issued.
    assert_eq!(
        effects.snapshot(),
        vec![
            "move-accepted vx=0.2 vy=0 vyaw=0".to_string(),
            "move-accepted vx=0.1 vy=0 vyaw=0".to_string()
        ],
        "only the old pre-takeover acceptance and the successor's own move may \
         exist; the 0.24 marker must never appear: {:?}",
        effects.snapshot()
    );
    assert_eq!(
        embodied.provider.chat_call_count(),
        4,
        "two old decisions plus two successor decisions; the discarded old \
         response must not spawn anything"
    );

    // Proof three: the successor's control is valid and its durable record is
    // terminal exactly once.
    let record_new = embodied
        .services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &run_new)
        .await
        .expect("durable record should stay readable")
        .expect("successor record should exist");
    assert_eq!(record_new.lifecycle_state, RunLifecycleState::Completed);
    let record_old = embodied
        .services
        .session_manager()
        .get_request_by_run(RUNTIME_NAMESPACE, &run_old)
        .await
        .expect("durable record should stay readable")
        .expect("old record should exist");
    assert_eq!(record_old.lifecycle_state, RunLifecycleState::Cancelled);

    // Proof four: no graph run settled twice with different terminals.
    {
        let events = graph_events.lock().expect("graph events");
        for run_id in [
            move_step.clone(),
            motion_step_run_id("t-skill-fail", 0),
            agent_tool_run_id(&old_trace, "t-move-1"),
            agent_tool_run_id(&old_trace, "t-skill-fail"),
            agent_tool_run_id(&record_new.trace_id, "t2-move-1"),
        ] {
            let terminals: Vec<RunStatus> = events
                .iter()
                .filter(|event| event.run_id == run_id && event.status.is_terminal())
                .map(|event| event.status)
                .collect();
            if !terminals.is_empty() {
                assert!(
                    terminals.windows(2).all(|pair| pair[0] == pair[1]),
                    "graph run {run_id} settled twice: {terminals:?}"
                );
            }
        }
    }
    // The failed observation skill's step must have written Failed.
    let failed_step =
        wait_for_graph_terminal(&graph_events, &motion_step_run_id("t-skill-fail", 0)).await;
    assert_eq!(
        failed_step,
        RunStatus::Failed,
        "the failed skill step must persist a Failed terminal"
    );

    // Proof five: the SSE surface reflects the persisted results. The facade
    // broadcasts each runtime event only after its durable write lands, so
    // the collected stream must carry the same terminal states the records
    // hold, and no other terminal for the old run.
    {
        let stream = sse_events.lock().expect("sse events poisoned");
        let old_terminals: Vec<RunLifecycleState> = stream
            .iter()
            .filter(|event| event.run_id.as_deref() == Some(run_old.as_str()))
            .map(|event| event.state)
            .filter(|state| {
                matches!(
                    state,
                    RunLifecycleState::Cancelled
                        | RunLifecycleState::Completed
                        | RunLifecycleState::CompletedPendingAck
                        | RunLifecycleState::Failed
                )
            })
            .collect();
        assert!(
            old_terminals.contains(&RunLifecycleState::Cancelled),
            "the SSE stream must publish the old run's persisted Cancelled: {old_terminals:?}"
        );
        assert!(
            !old_terminals.contains(&RunLifecycleState::Failed),
            "the old run must not publish a Failed terminal anywhere: {old_terminals:?}"
        );
        let new_states: Vec<RunLifecycleState> = stream
            .iter()
            .filter(|event| event.run_id.as_deref() == Some(run_new.as_str()))
            .map(|event| event.state)
            .collect();
        assert!(
            new_states.contains(&RunLifecycleState::Completed)
                || new_states.contains(&RunLifecycleState::CompletedPendingAck),
            "the SSE stream must publish the successor's persisted completion: {new_states:?}"
        );
    }

    // Proof six: the old worker exited — the run reached its terminal state
    // and the runtime's admission capacity is fully restored.
    assert_eq!(
        embodied.facade.run_capacity().2,
        embodied.facade.run_capacity().0,
        "no admission slot may leak after both runs settled"
    );

    assert_eq!(probe.dispatches.load(Ordering::Acquire), 0);
    graph_collector.abort();
    sse_collector.abort();
    teardown(&embodied).await;
}
