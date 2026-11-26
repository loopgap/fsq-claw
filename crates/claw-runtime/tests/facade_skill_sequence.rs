//! Fixed SOP sources compile to the canonical skill request and durable graph.
//! Tests cover ordered leaf execution, failure propagation, uncertain effects,
//! and rejection of an extension claiming the builtin safety lane.
//! Actual builtin stop preemption is exercised by facade_estop_under_load.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    Action, ActionKind, ChatRequest, ClawError, ExecutionRequest, ExecutionState, Provider,
    Response, StreamChunk, Tool, ToolCompletionEvidence, ToolLimits, ToolLocalWorkLifetime,
    ToolRecoveryCapabilities, ToolSemantics,
};
use claw_config::Config;
use claw_runtime::{
    RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices, SopSequenceState,
};
use serde_json::json;
use tokio::sync::Semaphore;

const PROBE_TOOL: &str = "seq_probe";
const READ_ONLY_FAIL_TOOL: &str = "seq_read_only_fail";
const EFFECT_FAIL_TOOL: &str = "seq_effect_fail";
const PARKED_MOTION_TOOL: &str = "seq_skill_move";
const EMERGENCY_STOP_TOOL: &str = "seq_skill_stop";

/// The parked sequence step is the only ordinary-lane occupant.
const PARKED_WIDTH: usize = 1;
const PARK_DEADLINE: Duration = Duration::from_secs(2);
/// Same bounded window the kernel stress and the facade estop gate grant a
/// safety action.
const ESTOP_DEADLINE: Duration = Duration::from_secs(1);
const SETTLE_DEADLINE: Duration = Duration::from_secs(5);

/// Shared call log: every fake tool appends one entry per execution, so the
/// tests can assert exact order and that skipped steps never ran.
#[derive(Default)]
struct CallLog {
    calls: Mutex<Vec<String>>,
}

impl CallLog {
    fn record(&self, label: &str) {
        self.calls
            .lock()
            .expect("call log poisoned")
            .push(label.to_string());
    }

    fn snapshot(&self) -> Vec<String> {
        self.calls.lock().expect("call log poisoned").clone()
    }
}

/// Minimal provider: sequence dispatches never chat, but the facade assembly
/// requires a controller with one.
struct StubProvider;

#[async_trait]
impl Provider for StubProvider {
    fn name(&self) -> &'static str {
        "skill-sequence-stub"
    }

    async fn is_available(&self) -> bool {
        true
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<Response, ClawError> {
        Ok(Response {
            content: Some("stub".to_string()),
            tool_calls: None,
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
            "skill sequence stub does not stream".to_string(),
        ))
    }

    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }

    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["skill-sequence-stub".to_string()])
    }
}

/// Read-only probe step: succeeds and records its `label` argument.
struct SequenceProbeTool {
    log: Arc<CallLog>,
}

#[async_trait]
impl Tool for SequenceProbeTool {
    fn name(&self) -> &str {
        PROBE_TOOL
    }

    fn description(&self) -> &str {
        "test-only read-only probe step"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, arguments: serde_json::Value) -> claw_api::Result<String> {
        let label = arguments
            .get("label")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("probe");
        self.log.record(label);
        Ok(format!("probe {label} done"))
    }
}

/// Read-only step that always fails: nothing can have been applied, so the
/// sequence must settle on the `Failed` terminal.
struct SequenceReadOnlyFailTool {
    log: Arc<CallLog>,
}

#[async_trait]
impl Tool for SequenceReadOnlyFailTool {
    fn name(&self) -> &str {
        READ_ONLY_FAIL_TOOL
    }

    fn description(&self) -> &str {
        "test-only read-only step that always fails"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: true,
            idempotent: true,
            external_side_effect: false,
            ..ToolSemantics::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        self.log.record("read-only-fail");
        Err(ClawError::Execution("read-only step failed".to_string()))
    }
}

/// Effectful step that always fails: the effect state is unknown afterwards,
/// so the sequence must settle `Uncertain` and stop without retry.
struct SequenceEffectFailTool {
    log: Arc<CallLog>,
}

#[async_trait]
impl Tool for SequenceEffectFailTool {
    fn name(&self) -> &str {
        EFFECT_FAIL_TOOL
    }

    fn description(&self) -> &str {
        "test-only effectful step that always fails"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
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

    fn recovery_capabilities_for(
        &self,
        _arguments: &serde_json::Value,
    ) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        self.log.record("effect-fail");
        Err(ClawError::Execution(
            "effectful step failed after its effect window".to_string(),
        ))
    }
}

/// Ordinary effectful step shaped like a motion skill: one per-tool permit,
/// parks while holding it so the test controls exactly when the ordinary lane
/// frees up.
struct SequenceParkedMotionTool {
    active: Arc<AtomicUsize>,
    release: Arc<Semaphore>,
    log: Arc<CallLog>,
}

#[async_trait]
impl Tool for SequenceParkedMotionTool {
    fn name(&self) -> &str {
        PARKED_MOTION_TOOL
    }

    fn description(&self) -> &str {
        "test-only ordinary motion step that parks while holding its permit"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits {
            max_concurrency: PARKED_WIDTH,
            ..ToolLimits::default()
        }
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

    fn recovery_capabilities_for(
        &self,
        _arguments: &serde_json::Value,
    ) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        self.active.fetch_add(1, Ordering::AcqRel);
        self.log.record("move");
        let result = self
            .release
            .acquire()
            .await
            .map(|permit| {
                // One-shot release token; forgetting it keeps the harness in
                // control of exactly one unpark per release call.
                permit.forget();
                "move applied".to_string()
            })
            .map_err(|_| ClawError::ResourceLimit("parked step release closed".into()));
        self.active.fetch_sub(1, Ordering::AcqRel);
        result
    }
}

/// Test-only emergency stop with the `robot_control.emergency_stop` semantics:
/// `safety_action` routes it through the reserved safety lane and skips
/// ordinary admission. Records whether it entered while the ordinary lane was
/// not fully held — that would be starvation, not preemption.
struct SequenceEmergencyStopTool {
    normal_active: Arc<AtomicUsize>,
    entry_unsaturated: Arc<AtomicBool>,
    log: Arc<CallLog>,
}

#[async_trait]
impl Tool for SequenceEmergencyStopTool {
    fn name(&self) -> &str {
        EMERGENCY_STOP_TOOL
    }

    fn description(&self) -> &str {
        "test-only emergency stop proving the reserved lane during a sequence"
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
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

    fn recovery_capabilities_for(
        &self,
        _arguments: &serde_json::Value,
    ) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _arguments: serde_json::Value) -> claw_api::Result<String> {
        if self.normal_active.load(Ordering::Acquire) != PARKED_WIDTH {
            self.entry_unsaturated.store(true, Ordering::Release);
        }
        self.log.record("stop");
        Ok("stop applied".to_string())
    }
}

/// Assemble one runtime with host-selected fake tools. Each test builds its
/// own runtime so kernel health state cannot leak between scenarios.
async fn assemble(
    tools: Vec<Arc<dyn Tool>>,
    source: &str,
) -> (Arc<RuntimeServices>, Arc<RuntimeFacade>, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "claw-runtime-skill-sequence-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let source_path = root.join("workflow.toml");
    std::fs::write(&source_path, source).unwrap();
    let mut config = Config::default();
    config.workspace.root = root.clone();
    config.workspace.logs_dir = root.join("logs");
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.sqlite3");
    config
        .extensions
        .skills
        .push(claw_config::SkillSourceConfig {
            path: source_path,
            required: true,
            timeout_ms: None,
        });
    let services = Arc::new(
        RuntimeServices::start_with_tools(&config, RuntimeProfile::PcAgent, tools)
            .await
            .expect("runtime should start"),
    );
    let provider: Arc<dyn Provider> = Arc::new(StubProvider);
    let factory_provider = Arc::clone(&provider);
    let controller = Arc::new(
        RuntimeController::new(
            root.join("config.toml"),
            config,
            provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    (services, facade, root)
}

async fn teardown(services: &Arc<RuntimeServices>, root: &std::path::Path) {
    services.shutdown().await.expect("runtime should stop");
    std::fs::remove_dir_all(root).ok();
}

async fn observe_sequence(
    facade: &Arc<RuntimeFacade>,
    root: &std::path::Path,
    name: &str,
) -> claw_api::Result<claw_runtime::sop::SopSequenceOutcome> {
    use sqlx::Connection;
    let accepted = facade
        .dispatch_skill_sequence(name)
        .await
        .map_err(|error| ClawError::Execution(error.to_string()))?;
    let snapshot = tokio::time::timeout(SETTLE_DEADLINE, async {
        loop {
            let snapshot = facade.get_run_snapshot(&accepted.run_id).await.unwrap();
            if snapshot.state.is_terminal() || snapshot.recovery_required {
                break snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|error| ClawError::Execution(error.to_string()))?;
    let state = if snapshot.recovery_required {
        SopSequenceState::Uncertain
    } else if snapshot.state == claw_api::RunLifecycleState::Failed {
        SopSequenceState::Failed
    } else {
        let message = snapshot
            .messages
            .iter()
            .rev()
            .find(|message| message.role == claw_api::Role::Assistant)
            .ok_or_else(|| {
                ClawError::Execution("sequence completed without its recorded report".into())
            })?;
        let report: serde_json::Value = serde_json::from_str(&message.content.text_projection())
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        match report["outcome"].as_str() {
            Some("succeeded") => SopSequenceState::Succeeded,
            Some("failed") => SopSequenceState::Failed,
            Some("unknown") => SopSequenceState::Uncertain,
            _ => {
                return Err(ClawError::Serialization(
                    "sequence report has no outcome".into(),
                ));
            }
        }
    };
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(root.join("runtime/graph-checkpoints.db"))
        .read_only(true);
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let rows: Vec<(Vec<u8>,)> = sqlx::query_as("SELECT tool_actions.data FROM tool_actions JOIN graph_runs USING(run_id) WHERE graph_runs.owner_namespace = 'runtime' AND graph_runs.owner_trace_id = ?")
        .bind(&accepted.trace_id).fetch_all(&mut connection).await.unwrap();
    connection.close().await.unwrap();
    let mut records = rows
        .into_iter()
        .map(|(data,)| serde_json::from_slice::<claw_runtime::ToolActionRecord>(&data))
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    records.retain(|record| record.tool_name != "skill_run");
    records.sort_by_key(|record| record.updated_at);
    let steps = records
        .into_iter()
        .enumerate()
        .map(|(index, record)| {
            let success =
                record.phase == claw_runtime::ToolActionPhase::Committed && record.error.is_none();
            let message = match record.error {
                Some(error) => error.message,
                None => record
                    .output
                    .ok_or_else(|| ClawError::Execution("step has no durable output".into()))?
                    .text_projection(),
            };
            Ok(claw_runtime::sop::StepRecord {
                index,
                action: record.tool_name,
                success,
                message,
            })
        })
        .collect::<claw_api::Result<Vec<_>>>()?;
    Ok(claw_runtime::sop::SopSequenceOutcome {
        name: name.into(),
        state,
        steps,
    })
}

#[tokio::test]
async fn skill_sequence_runs_steps_in_order_and_settles_succeeded() {
    let log = Arc::new(CallLog::default());
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(SequenceProbeTool {
        log: Arc::clone(&log),
    })];
    let source = r#"
[sop.patrol_ok]
trigger = { type = "event", event_type = "test" }
steps = [
    { action = "seq_probe", args = { label = "first" } },
    { action = "seq_probe", args = { label = "second" } },
]
"#;
    let (_services, facade, root) = assemble(tools, source).await;

    let outcome = observe_sequence(&facade, &root, "patrol_ok")
        .await
        .expect("sequence should execute");
    assert_eq!(outcome.state, SopSequenceState::Succeeded);
    assert_eq!(outcome.name, "patrol_ok");
    assert_eq!(outcome.steps.len(), 2);
    assert!(outcome.steps.iter().all(|record| record.success));
    assert_eq!(
        outcome.steps[0].message, "probe first done",
        "每步的结果必须来自对应工具"
    );
    assert_eq!(
        log.snapshot(),
        vec!["first", "second"],
        "步骤必须按定义顺序执行"
    );

    // An unknown sequence name is an error, not a silent empty run.
    assert!(facade.dispatch_skill_sequence("missing").await.is_err());

    teardown(&_services, &root).await;
}

#[tokio::test]
async fn skill_sequence_mid_failure_without_effect_settles_failed() {
    let log = Arc::new(CallLog::default());
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(SequenceProbeTool {
            log: Arc::clone(&log),
        }),
        Arc::new(SequenceReadOnlyFailTool {
            log: Arc::clone(&log),
        }),
    ];
    let source = r#"
[sop.patrol_fails]
trigger = { type = "event", event_type = "test" }
steps = [
    { action = "seq_probe", args = { label = "first" } },
    { action = "seq_read_only_fail", args = {} },
    { action = "seq_probe", args = { label = "never" } },
]
"#;
    let (_services, facade, root) = assemble(tools, source).await;

    let outcome = observe_sequence(&facade, &root, "patrol_fails")
        .await
        .expect("sequence should execute");
    assert_eq!(
        outcome.state,
        SopSequenceState::Failed,
        "只读步骤失败可证明没有副作用，终态为 Failed"
    );
    assert_eq!(outcome.steps.len(), 2, "失败即停，第三步不得尝试");
    assert!(outcome.steps[0].success);
    assert!(!outcome.steps[1].success);
    assert!(outcome.steps[1].message.contains("read-only step failed"));
    assert_eq!(
        log.snapshot(),
        vec!["first", "read-only-fail"],
        "失败步骤之后的工具不得被调用"
    );

    teardown(&_services, &root).await;
}

#[tokio::test]
async fn skill_sequence_mid_failure_with_effect_settles_uncertain() {
    let log = Arc::new(CallLog::default());
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(SequenceProbeTool {
            log: Arc::clone(&log),
        }),
        Arc::new(SequenceEffectFailTool {
            log: Arc::clone(&log),
        }),
    ];
    let source = r#"
[sop.patrol_uncertain]
trigger = { type = "event", event_type = "test" }
steps = [
    { action = "seq_probe", args = { label = "first" } },
    { action = "seq_effect_fail", args = {} },
    { action = "seq_probe", args = { label = "never" } },
]
"#;
    let (_services, facade, root) = assemble(tools, source).await;

    let outcome = observe_sequence(&facade, &root, "patrol_uncertain")
        .await
        .expect("sequence should execute");
    assert_eq!(
        outcome.state,
        SopSequenceState::Uncertain,
        "effectful 步骤失败后副作用状态未知，终态为 Uncertain"
    );
    assert_eq!(outcome.steps.len(), 2);
    assert!(!outcome.steps[1].success);
    assert!(
        outcome.steps[1]
            .message
            .contains("effectful step failed after its effect window")
    );
    assert_eq!(log.snapshot(), vec!["first", "effect-fail"]);

    teardown(&_services, &root).await;
}

#[tokio::test]
async fn untrusted_stop_cannot_claim_safety_lane_during_sequence() {
    let log = Arc::new(CallLog::default());
    let normal_active = Arc::new(AtomicUsize::new(0));
    let entry_unsaturated = Arc::new(AtomicBool::new(false));
    let normal_release = Arc::new(Semaphore::new(0));
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(SequenceParkedMotionTool {
            active: Arc::clone(&normal_active),
            release: Arc::clone(&normal_release),
            log: Arc::clone(&log),
        }),
        Arc::new(SequenceEmergencyStopTool {
            normal_active: Arc::clone(&normal_active),
            entry_unsaturated: Arc::clone(&entry_unsaturated),
            log: Arc::clone(&log),
        }),
        Arc::new(SequenceProbeTool {
            log: Arc::clone(&log),
        }),
    ];
    let source = r#"
[sop.move_then_probe]
trigger = { type = "event", event_type = "test" }
steps = [
    { action = "seq_skill_move", args = {} },
    { action = "seq_probe", args = { label = "after-move" } },
]
"#;
    let (services, facade, root) = assemble(tools, source).await;

    // Start the sequence in the background: step one occupies the ordinary
    // lane and parks there.
    let sequence_task = {
        let facade = Arc::clone(&facade);
        let root = root.clone();
        tokio::spawn(async move {
            observe_sequence(&facade, &root, "move_then_probe")
                .await
                .expect("sequence should execute")
        })
    };
    tokio::time::timeout(PARK_DEADLINE, async {
        while normal_active.load(Ordering::Acquire) < PARKED_WIDTH {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("parked sequence step should enter the ordinary lane");

    // An extension claiming safety_action is rejected before its effect window.
    // It cannot acquire the reserved lane while the sequence remains parked.
    let stop_request = ExecutionRequest::new(
        "sop-estop",
        "emergency stop during a skill sequence",
        Action::new(
            "sop-estop",
            ActionKind::Custom(EMERGENCY_STOP_TOOL.to_string()),
            EMERGENCY_STOP_TOOL,
            json!({}),
        ),
    );
    let stop = tokio::time::timeout(ESTOP_DEADLINE, services.kernel().dispatch(stop_request))
        .await
        .expect("emergency stop was queued behind the parked sequence step");
    assert_ne!(stop.state, ExecutionState::Succeeded);
    assert!(!log.snapshot().iter().any(|entry| entry == "stop"));
    assert!(
        !entry_unsaturated.load(Ordering::Acquire),
        "急停必须在普通车道仍被占满时进入执行，否则属于排队而非插队"
    );
    assert_eq!(
        normal_active.load(Ordering::Acquire),
        PARKED_WIDTH,
        "急停完成时被泊住的序列步骤必须仍然占用普通车道"
    );

    // Free the ordinary lane: the parked step finishes, the sequence advances
    // through its remaining step and settles.
    normal_release.add_permits(PARKED_WIDTH);
    let outcome = tokio::time::timeout(SETTLE_DEADLINE, sequence_task)
        .await
        .expect("sequence should settle after the ordinary lane frees")
        .expect("sequence task panicked");
    assert_eq!(outcome.state, SopSequenceState::Succeeded);
    assert_eq!(outcome.steps.len(), 2);
    assert!(outcome.steps.iter().all(|record| record.success));
    assert_eq!(
        log.snapshot(),
        vec!["move", "after-move"],
        "未受信停止被拒绝，不能插入任何副作用"
    );

    teardown(&services, &root).await;
}
