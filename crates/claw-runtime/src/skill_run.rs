//! Provider-visible skill execution tool.
//!
//! Skill selection is a tool call: the model picks one of the skills the
//! host assembled (loading, allowed-tool and capability cross-checks already
//! happened at `RuntimeServices` assembly) and supplies the concrete steps.
//! The tool dispatches every step through the durable graph runner — the
//! same per-step kernel dispatch the host TOML sequences use via
//! `run_sequence_step` — and maps each result with the same conservative
//! vocabulary: a provably side-effect-free failure is
//! `failed_before_effect`, any other failure of an effectful step is
//! `failed_after_effect` and stops the skill without automatic retry.
//!
//! Failure handling stays inside the agent's own loop: a
//! `failed_before_effect` result is reported back to the model, which may
//! retry or re-select within the bounded run budget; a `failed_after_effect`
//! returns an error so the outer durable dispatch of this tool records the
//! side-effect state as uncertain and the run settles `RecoveryRequired`.
//! There is no scheduler here — recovery is just the loop's next bounded
//! iteration.
//!
//! Risk semantics are deliberately argument-sensitive: a skill whose steps
//! all resolve to read-only tools is read-only (so a failed attempt stays a
//! normal tool failure the loop can retry), while any effectful or unknown
//! step keeps the conservative effectful default. The real authorization
//! still happens per step, when the kernel dispatches the step tool.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
#[cfg(test)]
use claw_api::ToolRisk;
use claw_api::{
    Action, ActionKind, ClawError, SkillTemplate, Tool, ToolCompletionEvidence,
    ToolExecutionContext, ToolLimits, ToolLocalWorkLifetime, ToolPolicyHint,
    ToolRecoveryCapabilities, ToolSemantics,
};
use serde_json::{Value, json};

use crate::execution::ExecutionKernel;
use crate::graph::{GraphCommand, GraphOutcome, GraphRunner};
use claw_tools::{SkillDiagnostic, ToolRegistrationError, ToolRegistry};

/// Registered name of the skill execution tool.
pub const SKILL_RUN_TOOL: &str = "skill_run";

/// One model-supplied step of a skill run.
#[derive(Debug, Clone)]
struct SkillStep {
    action: String,
    args: Value,
}

/// Parses the `steps` argument: an array of `{action, args}` objects.
fn parse_steps(arguments: &Value) -> Result<Vec<SkillStep>, ClawError> {
    let raw = arguments
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| ClawError::Tool("missing or invalid skill steps".to_string()))?;
    if raw.is_empty() {
        return Err(ClawError::Tool("skill steps cannot be empty".to_string()));
    }
    raw.iter()
        .enumerate()
        .map(|(index, step)| {
            let action = step
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ClawError::Tool(format!("skill step {index} is missing its action"))
                })?
                .to_string();
            let args = step.get("args").cloned().unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Err(ClawError::Tool(format!(
                    "skill step {index} args must be an object"
                )));
            }
            Ok(SkillStep { action, args })
        })
        .collect()
}

/// Deferred wiring: the tool registers before the kernel exists, so the
/// kernel and its graph runner are filled in right after assembly. Dispatches
/// only happen at runtime, after assembly has completed.
#[derive(Default)]
pub(crate) struct Wiring {
    kernel: OnceLock<Arc<ExecutionKernel>>,
    graph: OnceLock<Arc<GraphRunner>>,
}

impl Wiring {
    fn kernel(&self) -> Result<Arc<ExecutionKernel>, ClawError> {
        self.kernel.get().cloned().ok_or_else(|| {
            ClawError::Execution("skill run tool is not wired to the execution kernel".to_string())
        })
    }

    fn graph(&self) -> Result<Arc<GraphRunner>, ClawError> {
        self.graph.get().cloned().ok_or_else(|| {
            ClawError::Execution("skill run tool is not wired to the graph runner".to_string())
        })
    }
}

/// The skill execution tool the model calls to select and run a skill.
pub(crate) struct SkillRunTool {
    skills: Arc<Vec<SkillTemplate>>,
    diagnostics: Arc<Vec<SkillDiagnostic>>,
    wiring: Arc<Wiring>,
}

impl SkillRunTool {
    /// Build the tool over the host-assembled skill set and its loader
    /// diagnostics. Both snapshots are already final at registration time.
    pub(crate) fn new(
        skills: Arc<Vec<SkillTemplate>>,
        diagnostics: Arc<Vec<SkillDiagnostic>>,
    ) -> (Arc<Self>, Arc<Wiring>) {
        let wiring = Arc::new(Wiring::default());
        (
            Arc::new(Self {
                skills,
                diagnostics,
                wiring: Arc::clone(&wiring),
            }),
            wiring,
        )
    }

    /// Look up the requested skill and refuse anything the assembly did not
    /// cleanly load: unknown ids and skills whose source produced a loader
    /// diagnostic are both rejected before any step is dispatched.
    fn lookup_skill(&self, id: &str) -> Result<&SkillTemplate, ClawError> {
        // A diagnosed source is one the loader refused at assembly time; its
        // id is the parent directory of the SKILL.md path. Refuse the id
        // before dispatch so a model cannot keep proposing a known-broken
        // skill and get a plain "unknown" back.
        if self.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .source
                .parent()
                .and_then(|parent| parent.file_name())
                .map(|name| name == std::ffi::OsStr::new(id))
                .unwrap_or(false)
        }) {
            return Err(ClawError::PermissionDenied(format!(
                "skill '{id}' was rejected at assembly time and cannot be dispatched"
            )));
        }
        self.skills
            .iter()
            .find(|skill| skill.id == id)
            .ok_or_else(|| ClawError::Tool(format!("unknown skill '{id}'")))
    }

    /// Whether every step resolves to a read-only, non-effectful tool.
    /// Unresolvable steps keep the conservative effectful default.
    fn steps_are_read_only(&self, steps: &[SkillStep]) -> bool {
        let Ok(kernel) = self.wiring.kernel() else {
            return false;
        };
        steps.iter().all(|step| {
            kernel.get_tool(&step.action).is_some_and(|tool| {
                let semantics = tool.semantics_for(&step.args);
                semantics.read_only && !semantics.external_side_effect
            })
        })
    }

    fn steps_summary(steps: &[StepRecord]) -> Value {
        Value::Array(
            steps
                .iter()
                .map(|step| {
                    json!({
                        "action": step.action,
                        "outcome": step.outcome,
                        "message": step.message,
                        "replayed": step.replayed,
                    })
                })
                .collect(),
        )
    }

    fn rejected_before_dispatch(&self, skill: &str, step: &SkillStep, index: usize) -> ClawError {
        ClawError::Tool(format!(
            "skill '{skill}' step {index} action '{}' is not in the skill's allowed tools",
            step.action
        ))
    }

    async fn execute_with_scope(
        &self,
        arguments: Value,
        trace_id: &str,
        scope: &str,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        let skill_id = arguments
            .get("skill")
            .and_then(Value::as_str)
            .ok_or_else(|| ClawError::Tool("missing or invalid skill id".to_string()))?;
        let skill = self.lookup_skill(skill_id)?;
        let steps = parse_steps(&arguments)?;
        self.run_steps(skill, steps, trace_id, scope)
            .await
            .map(claw_api::ToolOutput::text)
    }

    async fn run_steps(
        &self,
        skill: &SkillTemplate,
        steps: Vec<SkillStep>,
        trace_id: &str,
        scope: &str,
    ) -> Result<String, ClawError> {
        let graph = self.wiring.graph()?;
        let kernel = self.wiring.kernel()?;
        let mut records: Vec<StepRecord> = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            // Fail-closed re-check at dispatch time: the model-supplied step
            // must be inside the skill's allowed tools.
            if !skill
                .allowed_tools
                .iter()
                .any(|allowed| allowed == &step.action)
            {
                return Err(self.rejected_before_dispatch(&skill.id, step, index));
            }
            let run_id = format!("skill-step:{scope}:{index}");
            let action = Action::new(
                run_id.clone(),
                ActionKind::Custom(step.action.clone()),
                step.action.clone(),
                step.args.clone(),
            );
            let command = GraphCommand::Start {
                run_id: run_id.clone(),
                thread_id: trace_id.to_string(),
                goal: format!("skill '{}' step {index}", skill.id),
                action,
            };
            match graph.command(command).await {
                GraphOutcome::Completed(result) => records.push(StepRecord {
                    action: step.action.clone(),
                    outcome: "done",
                    message: result.output,
                    replayed: false,
                }),
                GraphOutcome::Recovered(output) => records.push(StepRecord {
                    action: step.action.clone(),
                    outcome: "done",
                    message: output,
                    // The committed step record replayed its output instead
                    // of re-running the tool.
                    replayed: true,
                }),
                GraphOutcome::Interrupted(crate::Interrupt::UncertainSideEffect { .. }) => {
                    return Err(ClawError::Tool(format!(
                        "skill '{}' step {index} ({}) failed after its effect window; the \
                         side-effect state is unknown and must not be retried automatically",
                        skill.id, step.action
                    )));
                }
                // A confirmation boundary proves nothing was executed; the
                // skill stops without an effect and reports the boundary.
                GraphOutcome::Interrupted(interrupt) => {
                    records.push(StepRecord {
                        action: step.action.clone(),
                        outcome: "failed_before_effect",
                        message: format!("step stopped at {interrupt:?}"),
                        replayed: false,
                    });
                    return Ok(self.settle(&skill.id, "failed", &records));
                }
                GraphOutcome::Cancelled => {
                    records.push(StepRecord {
                        action: step.action.clone(),
                        outcome: "failed_before_effect",
                        message: "step was cancelled".to_string(),
                        replayed: false,
                    });
                    return Ok(self.settle(&skill.id, "failed", &records));
                }
                GraphOutcome::Failed(error) => {
                    let effectful = kernel.get_tool(&step.action).is_some_and(|tool| {
                        let semantics = tool.semantics_for(&step.args);
                        semantics.external_side_effect && !semantics.read_only
                    });
                    if effectful {
                        return Err(ClawError::Tool(format!(
                            "skill '{}' step {index} ({}) failed after its effect window; the \
                             side-effect state is unknown and must not be retried automatically: \
                             {error}",
                            skill.id, step.action
                        )));
                    }
                    records.push(StepRecord {
                        action: step.action.clone(),
                        outcome: "failed_before_effect",
                        message: error,
                        replayed: false,
                    });
                    return Ok(self.settle(&skill.id, "failed", &records));
                }
            }
        }
        Ok(self.settle(&skill.id, "succeeded", &records))
    }

    fn settle(&self, skill: &str, outcome: &str, records: &[StepRecord]) -> String {
        json!({
            "tool": SKILL_RUN_TOOL,
            "skill": skill,
            "outcome": outcome,
            "steps": Self::steps_summary(records),
        })
        .to_string()
    }
}

struct StepRecord {
    action: String,
    outcome: &'static str,
    message: String,
    replayed: bool,
}

#[async_trait]
impl Tool for SkillRunTool {
    fn name(&self) -> &str {
        SKILL_RUN_TOOL
    }

    fn description(&self) -> &str {
        "Run one host-assembled skill: supply the skill id and an ordered list of steps \
         (action + args) drawn from the skill's allowed tools. Read-only failures are \
         reported back for a bounded retry; a step that fails after its effect window \
         stops the skill without retry."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "skill": {"type": "string", "description": "id of the skill to run"},
                "steps": {
                    "type": "array",
                    "description": "ordered steps; each entry is {\"action\", \"args\"} \
                                   and every action must be in the skill's allowed tools",
                    "items": {
                        "type": "object",
                        "properties": {
                            "action": {"type": "string"},
                            "args": {"type": "object"}
                        },
                        "required": ["action"]
                    }
                }
            },
            "required": ["skill", "steps"]
        })
    }

    fn limits(&self) -> ToolLimits {
        ToolLimits::default()
    }

    fn category(&self) -> &str {
        "skill"
    }

    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Default
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        // The dispatcher itself grants nothing: every step is re-authorized
        // by the kernel when it dispatches the step tool.
        Vec::new()
    }

    fn semantics(&self) -> ToolSemantics {
        // Unknown shape: keep the conservative default.
        ToolSemantics::default()
    }

    fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
        match parse_steps(arguments) {
            Ok(steps) if self.steps_are_read_only(&steps) => ToolSemantics {
                read_only: true,
                idempotent: true,
                destructive: false,
                external_side_effect: false,
                safety_action: false,
            },
            // Effectful, unknown or malformed steps keep the conservative
            // default: the acknowledgment of a dispatcher that may touch
            // devices proves nothing beyond its return.
            _ => ToolSemantics::default(),
        }
    }

    fn recovery_capabilities_for(&self, _arguments: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            // Returning proves the skill's own sub-dispatches finished.
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, arguments: Value) -> Result<String, ClawError> {
        // No-context fallback: a synthetic scope keeps step run ids unique
        // per call without any durable cross-run identity.
        let scope = uuid::Uuid::new_v4().to_string();
        let output = self
            .execute_with_scope(arguments, "skill-run", &scope)
            .await?;
        serde_json::to_string(&output).map_err(|error| ClawError::Serialization(error.to_string()))
    }

    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        // The scope is stable within one agent run: an agent-run resume
        // re-executes the same tool call id, so committed step records
        // replay their outputs instead of re-running the tools.
        self.execute_with_scope(arguments, &context.trace_id, &context.action_id)
            .await
    }
}

/// Register the skill execution tool over the final skill set. The kernel and
/// graph runner are wired right after assembly completes.
pub(crate) fn register_skill_run_tool(
    registry: &mut ToolRegistry,
    skills: Arc<Vec<SkillTemplate>>,
    diagnostics: Arc<Vec<SkillDiagnostic>>,
) -> Result<Arc<Wiring>, ToolRegistrationError> {
    let (tool, wiring) = SkillRunTool::new(skills, diagnostics);
    registry.register_arc(tool)?;
    Ok(wiring)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(id: &str, allowed: &[&str]) -> SkillTemplate {
        SkillTemplate {
            id: id.to_string(),
            description: "test skill".to_string(),
            prompt: "prompt".to_string(),
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            allowed_tools: allowed.iter().map(|name| name.to_string()).collect(),
            required_capabilities: Vec::new(),
            require_confirmation: false,
            contract: None,
            source: std::path::PathBuf::from(format!("/tmp/{id}/SKILL.md")),
            fingerprint: "test".to_string(),
        }
    }

    fn arguments(skill: &str, steps: Value) -> Value {
        json!({"skill": skill, "steps": steps})
    }

    #[test]
    fn semantics_stay_conservative_for_malformed_or_unknown_steps() {
        let tool = SkillRunTool {
            skills: Arc::new(vec![]),
            diagnostics: Arc::new(vec![]),
            wiring: Arc::new(Wiring::default()),
        };
        // Malformed steps keep the effectful default.
        assert!(
            tool.semantics_for(&arguments("s", json!([{"action": "file"}])))
                .external_side_effect
        );
        assert!(
            tool.semantics_for(&json!({"skill": "s", "steps": "nope"}))
                .external_side_effect
        );
        assert!(
            tool.semantics_for(&json!({"skill": "s"}))
                .external_side_effect
        );
    }

    #[test]
    fn parse_steps_requires_actions_and_object_args() {
        assert!(parse_steps(&json!({"steps": []})).is_err());
        assert!(parse_steps(&json!({"steps": [{"args": {}}]})).is_err());
        assert!(parse_steps(&json!({"steps": [{"action": "file", "args": [1]}]})).is_err());
        let parsed = parse_steps(
            &json!({"steps": [{"action": "file"}, {"action": "fetch", "args": {"url": "x"}}]}),
        )
        .expect("valid steps parse");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].action, "file");
        assert_eq!(parsed[1].args["url"], "x");
    }

    #[test]
    fn lookup_rejects_unknown_and_diagnosed_skills() {
        let diagnosed = SkillDiagnostic {
            source: std::path::PathBuf::from("/skills/broken/SKILL.md"),
            message: "bad".to_string(),
        };
        let tool = SkillRunTool {
            skills: Arc::new(vec![skill("known", &["file"])]),
            diagnostics: Arc::new(vec![diagnosed]),
            wiring: Arc::new(Wiring::default()),
        };
        assert!(tool.lookup_skill("known").is_ok());
        let unknown = tool.lookup_skill("missing").unwrap_err();
        assert!(unknown.to_string().contains("unknown skill 'missing'"));
        let rejected = tool.lookup_skill("broken").unwrap_err();
        assert!(
            rejected.to_string().contains("rejected at assembly time"),
            "a diagnosed source must be refused before dispatch: {rejected}"
        );
    }

    #[test]
    fn tool_descriptor_is_stable() {
        let (tool, _wiring) = SkillRunTool::new(Arc::new(vec![]), Arc::new(vec![]));
        assert_eq!(tool.name(), SKILL_RUN_TOOL);
        assert_eq!(tool.category(), "skill");
        assert_eq!(tool.policy_hint(), ToolPolicyHint::Default);
        assert!(tool.required_capabilities().is_empty());
        assert!(tool.limits().max_concurrency >= 1);
        assert_eq!(tool.classify(&json!({})), ToolRisk::Low);
    }
}
