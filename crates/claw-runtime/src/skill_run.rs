//! Host-frozen skill selection and durable step dispatch.
//!
//! The model supplies skill names and inputs. Every leaf uses GraphRunner,
//! the original scope and shared budget; the persisted plan owns its definitions.
//! A finished dispatcher does not prove that a physical target was reached.
//! Nested confirmation and recovery propagation is being completed with the
//! original child identities, rather than restarting the provider.
use sha2::{Digest, Sha256};
use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
#[cfg(test)]
use claw_api::ToolRisk;
use claw_api::{
    Action, ActionKind, ClawError, SkillArgument, SkillInvocation, SkillTemplate, Tool,
    ToolCompletionEvidence, ToolExecutionContext, ToolLimits, ToolLocalWorkLifetime,
    ToolPolicyHint, ToolRecoveryCapabilities, ToolSemantics,
};
use serde_json::{Value, json};
use std::io::Write;

use crate::execution::ExecutionKernel;
use crate::graph::{GraphCommand, GraphOutcome, GraphRunner};
use claw_tools::{SkillDiagnostic, ToolRegistrationError, ToolRegistry};

/// Registered name of the skill execution tool.
pub const SKILL_RUN_TOOL: &str = "skill_run";

/// Host-frozen skill definitions and inputs retained by the durable parent graph.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FrozenSkillPlan {
    /// Ordered original inputs and host-assembled definitions.
    pub invocations: Vec<FrozenSkillInvocation>,
    /// Change detector; authorization remains bound to the original scope.
    pub fingerprint: String,
}

/// One invocation paired with its original template, never a later file reload.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FrozenSkillInvocation {
    /// Original skill name and arguments.
    pub invocation: SkillInvocation,
    /// Original executable definition and its source fingerprint.
    pub template: SkillTemplate,
}

struct PlanHash {
    hash: Sha256,
    bytes: usize,
    limit: usize,
}

impl Write for PlanHash {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .filter(|size| *size <= self.limit)
            .ok_or_else(|| std::io::Error::other("frozen skill plan exceeds its byte budget"))?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl FrozenSkillPlan {
    pub(crate) fn child_action_id(
        &self,
        parent_run: &str,
        action: &str,
        invocation: u64,
        step: usize,
        limit: usize,
    ) -> Result<String, ClawError> {
        let mut identity = PlanHash {
            hash: Sha256::new(),
            bytes: 0,
            limit,
        };
        serde_json::to_writer(
            &mut identity,
            &(parent_run, action, &self.fingerprint, invocation),
        )
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
        Ok(format!("skill:{:x}:{step}", identity.hash.finalize()))
    }
    fn digest(&self, limit: usize) -> Result<(String, usize), ClawError> {
        let mut writer = PlanHash {
            hash: Sha256::new(),
            bytes: 0,
            limit,
        };
        serde_json::to_writer(&mut writer, &self.invocations)
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?;
        Ok((format!("{:x}", writer.hash.finalize()), writer.bytes))
    }

    pub(crate) fn verify(&self, arguments: &Value, limit: usize) -> Result<usize, ClawError> {
        let invocations = parse_invocations(arguments)?;
        if invocations.len() != self.invocations.len()
            || invocations
                .iter()
                .zip(&self.invocations)
                .any(|(input, frozen)| input != &frozen.invocation)
        {
            return Err(ClawError::PermissionDenied(
                "frozen skill inputs do not match the original action".into(),
            ));
        }
        let (fingerprint, bytes) = self.digest(limit)?;
        if fingerprint != self.fingerprint {
            return Err(ClawError::PermissionDenied(
                "frozen skill plan fingerprint mismatch".into(),
            ));
        }
        Ok(bytes)
    }
}

pub(crate) fn freeze_plan(
    skills: &[SkillTemplate],
    arguments: &Value,
    limit: usize,
) -> Result<FrozenSkillPlan, ClawError> {
    let mut frozen = Vec::new();
    for invocation in parse_invocations(arguments)? {
        let template = skills
            .iter()
            .find(|skill| skill.id == invocation.skill)
            .ok_or_else(|| ClawError::Tool(format!("unknown skill '{}'", invocation.skill)))?;
        validate_inputs(template, &invocation.arguments)?;
        if template.execution.is_none() {
            return Err(ClawError::Tool(format!(
                "skill '{}' is guidance only",
                template.id
            )));
        }
        frozen.push(FrozenSkillInvocation {
            invocation,
            template: template.clone(),
        });
    }
    let mut plan = FrozenSkillPlan {
        invocations: frozen,
        fingerprint: String::new(),
    };
    plan.fingerprint = plan.digest(limit)?.0;
    Ok(plan)
}

pub(crate) fn guidance_description(
    skills: &[SkillTemplate],
    guidance: claw_api::skill::SkillGuidance,
    visible_tools: Option<&std::collections::BTreeSet<String>>,
) -> Result<String, ClawError> {
    let entries = skills.iter().filter(|skill| {
        skill.execution.is_none()
            || visible_tools.is_none_or(|visible| validate_skill_visibility(skill, visible).is_ok())
    }).map(|skill| {
        let availability = if skill.execution.is_some() { "executable" } else { "guidance" };
        match guidance {
            claw_api::skill::SkillGuidance::Structured => json!({
                "skill": skill.id, "description": skill.description, "availability": availability,
                "input_schema": skill.input_schema,
                "predicate": skill.execution.as_ref().map(|execution| execution.predicate),
                "required_capabilities": skill.required_capabilities,
                "require_confirmation": skill.require_confirmation,
            }),
            claw_api::skill::SkillGuidance::Concise => json!({
                "skill":skill.id, "description":skill.description, "availability":availability,
                "inputs":skill.input_schema.get("properties"),
            }),
        }
    }).collect::<Vec<_>>();
    claw_api::budget::serialized_json_size(&entries, 256 * 1024)?;
    Ok(format!(
        "Run a listed executable skill with declared arguments. Guidance skills cannot execute. Original task permissions, budget and confirmation apply. Catalog: {}",
        serde_json::to_string(&entries)
            .map_err(|error| ClawError::Serialization(error.to_string()))?
    ))
}

/// Read-only plan projection with unresolved prior-step inputs identified explicitly.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SkillPlanPreview {
    pub snapshot_fingerprint: String,
    pub plan_fingerprint: String,
    pub invocations: Vec<SkillInvocationPreview>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SkillInvocationPreview {
    pub skill: String,
    pub template_fingerprint: String,
    pub predicate: claw_api::SkillPredicate,
    pub require_confirmation: bool,
    pub steps: Vec<SkillStepPreview>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SkillStepPreview {
    pub action: String,
    pub arguments: Value,
    pub unresolved_arguments: std::collections::BTreeMap<String, SkillArgument>,
}

pub(crate) fn preview_plan(
    plan: &FrozenSkillPlan,
    snapshot_fingerprint: String,
) -> Result<SkillPlanPreview, ClawError> {
    let invocations = plan
        .invocations
        .iter()
        .map(|frozen| {
            let execution = frozen.template.execution.as_ref().ok_or_else(|| {
                ClawError::Tool("guidance skill cannot be previewed as executable".into())
            })?;
            let steps = execution
                .steps
                .iter()
                .map(|definition| {
                    let unresolved_arguments = definition
                        .args
                        .iter()
                        .filter(|(_, binding)| matches!(binding, SkillArgument::StepField { .. }))
                        .map(|(name, binding)| (name.clone(), binding.clone()))
                        .collect();
                    let fixed = SkillStep {
                        action: definition.action.clone(),
                        args: definition
                            .args
                            .iter()
                            .filter(|(_, binding)| {
                                !matches!(binding, SkillArgument::StepField { .. })
                            })
                            .map(|(name, binding)| (name.clone(), binding.clone()))
                            .collect(),
                    };
                    Ok(SkillStepPreview {
                        action: definition.action.clone(),
                        arguments: bound_arguments(&fixed, &frozen.invocation.arguments, &[])?,
                        unresolved_arguments,
                    })
                })
                .collect::<Result<Vec<_>, ClawError>>()?;
            Ok(SkillInvocationPreview {
                skill: frozen.invocation.skill.clone(),
                template_fingerprint: frozen.template.fingerprint.clone(),
                predicate: execution.predicate,
                require_confirmation: frozen.template.require_confirmation,
                steps,
            })
        })
        .collect::<Result<Vec<_>, ClawError>>()?;
    let result = SkillPlanPreview {
        snapshot_fingerprint,
        plan_fingerprint: plan.fingerprint.clone(),
        invocations,
    };
    claw_api::budget::serialized_json_size(&result, 256 * 1024)?;
    Ok(result)
}

type SkillStep = claw_api::SkillExecutableStep;

struct PreparedSkill<'a> {
    template: &'a SkillTemplate,
    input: &'a Value,
    index: usize,
}

fn parse_invocations(arguments: &Value) -> Result<Vec<SkillInvocation>, ClawError> {
    claw_api::budget::serialized_json_size(arguments, 256 * 1024)?;
    if arguments.as_object().map(serde_json::Map::len) != Some(1) {
        return Err(ClawError::Tool(
            "skill request must contain only invocations".into(),
        ));
    }
    let invocations: Vec<SkillInvocation> = serde_json::from_value(
        arguments
            .get("invocations")
            .cloned()
            .ok_or_else(|| ClawError::Tool("missing skill invocations".into()))?,
    )
    .map_err(|error| ClawError::Tool(format!("invalid skill invocations: {error}")))?;
    claw_api::skill::validate_invocations(&invocations)?;
    Ok(invocations)
}

pub(crate) fn validate_plan_visibility(
    plan: &FrozenSkillPlan,
    visible_tools: &std::collections::BTreeSet<String>,
) -> Result<(), ClawError> {
    for invocation in &plan.invocations {
        validate_skill_visibility(&invocation.template, visible_tools)?;
    }
    Ok(())
}

fn validate_skill_visibility(
    skill: &SkillTemplate,
    visible_tools: &std::collections::BTreeSet<String>,
) -> Result<(), ClawError> {
    let execution = skill
        .execution
        .as_ref()
        .ok_or_else(|| ClawError::Tool("skill is guidance only".into()))?;
    for step in &execution.steps {
        if !skill.allowed_tools.contains(&step.action) || !visible_tools.contains(&step.action) {
            return Err(ClawError::PermissionDenied(format!(
                "skill step '{}' is disabled by the original skill or agent profile",
                step.action
            )));
        }
    }
    Ok(())
}

fn validate_inputs(skill: &SkillTemplate, input: &Value) -> Result<(), ClawError> {
    let object = input
        .as_object()
        .ok_or_else(|| ClawError::Tool("skill arguments must be an object".into()))?;
    let properties = skill
        .input_schema
        .get("properties")
        .and_then(Value::as_object);
    if let Some(required) = skill.input_schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                return Err(ClawError::Tool(format!(
                    "skill '{}' requires '{name}'",
                    skill.id
                )));
            }
        }
    }
    for (name, value) in object {
        let Some(schema) = properties.and_then(|properties| properties.get(name)) else {
            if skill.input_schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                return Err(ClawError::Tool(format!("unknown skill argument '{name}'")));
            }
            continue;
        };
        let valid = match schema.get("type").and_then(Value::as_str) {
            Some("string") => value.is_string(),
            Some("number") => value.is_number(),
            Some("integer") => value.is_i64() || value.is_u64(),
            Some("boolean") => value.is_boolean(),
            Some("object") => value.is_object(),
            Some("array") => value.is_array(),
            _ => false,
        };
        if !valid {
            return Err(ClawError::Tool(format!(
                "invalid type for skill argument '{name}'"
            )));
        }
        if let Some(allowed) = schema.get("enum")
            && !allowed
                .as_array()
                .is_some_and(|choices| choices.contains(value))
        {
            return Err(ClawError::Tool(format!(
                "skill argument '{name}' is outside its declared enum"
            )));
        }
        for keyword in ["minimum", "maximum"] {
            if let Some(constraint) = schema.get(keyword) {
                let bound = constraint
                    .as_f64()
                    .filter(|bound| bound.is_finite())
                    .ok_or_else(|| ClawError::Tool(format!("invalid '{keyword}' constraint")))?;
                let number = value.as_f64().filter(|number| number.is_finite());
                if number.is_none_or(|number| match keyword {
                    "minimum" => number < bound,
                    _ => number > bound,
                }) {
                    return Err(ClawError::Tool(format!(
                        "skill argument '{name}' violates {keyword} {bound}"
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn bound_arguments(
    definition: &SkillStep,
    input: &Value,
    records: &[&claw_api::ToolOutput],
) -> Result<Value, ClawError> {
    let mut output = serde_json::Map::new();
    for (name, binding) in &definition.args {
        let value = match binding {
            SkillArgument::Literal { value } => value.clone(),
            SkillArgument::Input { name } => input
                .get(name)
                .cloned()
                .ok_or_else(|| ClawError::Tool(format!("missing skill argument '{name}'")))?,
            SkillArgument::StepField { step, pointer } => {
                let record = records
                    .get(*step)
                    .ok_or_else(|| ClawError::Tool("prior skill step is unavailable".into()))?;
                let value = record.structured_value()?;
                value.pointer(pointer).cloned().ok_or_else(|| {
                    ClawError::Tool(format!("prior result has no field '{pointer}'"))
                })?
            }
        };
        output.insert(name.clone(), value);
    }
    Ok(Value::Object(output))
}

/// Deferred wiring: the tool registers before the kernel exists, so the
/// kernel and its graph runner are filled in right after assembly. Dispatches
/// only happen at runtime, after assembly has completed.
#[derive(Default)]
pub(crate) struct Wiring {
    kernel: OnceLock<Weak<ExecutionKernel>>,
    graph: OnceLock<Weak<GraphRunner>>,
    facade: std::sync::Mutex<Weak<crate::RuntimeFacade>>,
}

/// References to the original facade control, never a new admission or budget.
pub(crate) struct RunScope {
    pub owner: crate::GraphOwner,
    pub snapshot_fingerprint: String,
    pub budget: claw_api::TaskBudget,
    pub visible_tools: Arc<std::collections::BTreeSet<String>>,
    pub plan: Arc<FrozenSkillPlan>,
    pub _plan_bytes: claw_api::ByteReservation,
}

impl Wiring {
    pub(crate) fn wire(
        &self,
        kernel: &Arc<ExecutionKernel>,
        graph: &Arc<GraphRunner>,
    ) -> Result<(), ClawError> {
        self.kernel
            .set(Arc::downgrade(kernel))
            .map_err(|_| ClawError::Execution("skill kernel was already wired".into()))?;
        self.graph
            .set(Arc::downgrade(graph))
            .map_err(|_| ClawError::Execution("skill graph was already wired".into()))
    }

    pub(crate) fn bind_facade(&self, facade: &Arc<crate::RuntimeFacade>) -> Result<(), ClawError> {
        let mut binding = self
            .facade
            .lock()
            .map_err(|_| ClawError::Execution("skill facade binding is unavailable".into()))?;
        if binding
            .upgrade()
            .is_some_and(|existing| !Arc::ptr_eq(&existing, facade))
        {
            return Err(ClawError::Execution(
                "runtime services already have a live facade".into(),
            ));
        }
        *binding = Arc::downgrade(facade);
        Ok(())
    }

    pub(crate) fn belongs_to(&self, facade: &crate::RuntimeFacade) -> bool {
        self.facade
            .lock()
            .ok()
            .and_then(|binding| binding.upgrade())
            .is_some_and(|bound| std::ptr::eq(bound.as_ref(), facade))
    }

    async fn scope(
        &self,
        context: &ToolExecutionContext,
        arguments: &Value,
    ) -> Result<RunScope, ClawError> {
        let facade = self
            .facade
            .lock()
            .map_err(|_| ClawError::Execution("skill facade binding is unavailable".into()))?
            .upgrade()
            .ok_or_else(|| {
                ClawError::PermissionDenied("skill has no trusted facade scope".into())
            })?;
        facade.resolve_skill_scope(context, arguments).await
    }

    fn kernel(&self) -> Result<Arc<ExecutionKernel>, ClawError> {
        self.kernel.get().and_then(Weak::upgrade).ok_or_else(|| {
            ClawError::Execution("skill run tool is not wired to the execution kernel".to_string())
        })
    }

    fn graph(&self) -> Result<Arc<GraphRunner>, ClawError> {
        self.graph.get().and_then(Weak::upgrade).ok_or_else(|| {
            ClawError::Execution("skill run tool is not wired to the graph runner".to_string())
        })
    }
}

#[cfg(all(feature = "robot", unix))]
#[async_trait::async_trait]
impl claw_api::extension::MotionScopeResolver for Wiring {
    async fn resolve_motion_scope(
        &self,
        context: &ToolExecutionContext,
        arguments: &Value,
    ) -> Result<claw_api::extension::MotionScope, ClawError> {
        let facade = self
            .facade
            .lock()
            .map_err(|_| ClawError::Execution("original facade binding is unavailable".into()))?
            .upgrade()
            .ok_or_else(|| {
                ClawError::PermissionDenied("motion has no trusted facade scope".into())
            })?;
        facade.resolve_motion_scope(context, arguments).await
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
        wiring: Arc<Wiring>,
    ) -> (Arc<Self>, Arc<Wiring>) {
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
    fn steps_are_read_only(&self, steps: &[(String, Value)]) -> bool {
        let Ok(kernel) = self.wiring.kernel() else {
            return false;
        };
        steps.iter().all(|(action, arguments)| {
            kernel.get_tool(action).is_some_and(|tool| {
                let semantics = tool.semantics_for(arguments);
                semantics.read_only && !semantics.external_side_effect
            })
        })
    }

    fn steps_semantics(&self, steps: &[(String, Value)]) -> ToolSemantics {
        if !self.steps_are_read_only(steps) {
            return ToolSemantics::default();
        }
        let idempotent = self.wiring.kernel().is_ok_and(|kernel| {
            steps.iter().all(|(name, arguments)| {
                kernel
                    .get_tool(name)
                    .is_some_and(|tool| tool.semantics_for(arguments).idempotent)
            })
        });
        ToolSemantics {
            read_only: true,
            idempotent,
            destructive: false,
            external_side_effect: false,
            safety_action: false,
        }
    }

    fn steps_summary(steps: &[StepRecord]) -> Value {
        Value::Array(
            steps
                .iter()
                .map(|step| {
                    json!({
                        "action": step.action,
                        "outcome": step.outcome,
                        "message": step.message.text_projection(),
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
        context: &ToolExecutionContext,
        parent: &RunScope,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        parent.plan.verify(
            &arguments,
            parent
                .budget
                .checkpoint()
                .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
                .limits
                .max_item_bytes,
        )?;
        validate_plan_visibility(&parent.plan, &parent.visible_tools)?;
        let mut reports = Vec::new();
        let mut media_content = Vec::new();
        let mut outcome = "succeeded";
        for (index, frozen) in parent.plan.invocations.iter().enumerate() {
            let report = self
                .run_steps(
                    PreparedSkill {
                        template: &frozen.template,
                        input: &frozen.invocation.arguments,
                        index,
                    },
                    context,
                    parent,
                )
                .await?;
            let report_value = report
                .content
                .iter()
                .find_map(|content| match content {
                    claw_api::ToolContent::Json { value } => Some(value.clone()),
                    _ => None,
                })
                .ok_or_else(|| {
                    ClawError::Serialization("skill report has no structured result".into())
                })?;
            media_content.extend(
                report
                    .content
                    .into_iter()
                    .filter(|content| matches!(content, claw_api::ToolContent::Media { .. })),
            );
            let report = report_value;
            if report["outcome"] == "unknown" {
                outcome = "unknown";
            } else if report["outcome"] != "succeeded" {
                outcome = "failed";
            }
            reports.push(report);
            if outcome != "succeeded" {
                break;
            }
        }
        let mut content = vec![claw_api::ToolContent::Json {
            value: json!({"outcome":outcome,"skills":reports}),
        }];
        content.extend(media_content);
        Ok(claw_api::ToolOutput {
            content,
            is_error: outcome == "failed",
        })
    }

    fn validated_invocations(&self, arguments: &Value) -> Result<Vec<SkillInvocation>, ClawError> {
        let invocations = parse_invocations(arguments)?;
        for invocation in &invocations {
            let skill = self.lookup_skill(&invocation.skill)?;
            validate_inputs(skill, &invocation.arguments)?;
            if skill.execution.is_none() {
                return Err(ClawError::Tool(format!(
                    "skill '{}' is guidance only and cannot execute",
                    skill.id
                )));
            }
        }
        Ok(invocations)
    }

    async fn run_steps(
        &self,
        plan: PreparedSkill<'_>,
        context: &ToolExecutionContext,
        parent: &RunScope,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        let PreparedSkill {
            template: skill,
            input,
            index: invocation_index,
        } = plan;
        let steps = &skill
            .execution
            .as_ref()
            .ok_or_else(|| ClawError::Tool("frozen skill is not executable".into()))?
            .steps;
        let graph = self.wiring.graph()?;
        let kernel = self.wiring.kernel()?;
        // Validate the complete plan before the first step can perform I/O.
        for (index, step) in steps.iter().enumerate() {
            if !skill.allowed_tools.contains(&step.action) {
                return Err(self.rejected_before_dispatch(&skill.id, step, index));
            }
            if !parent.visible_tools.contains(&step.action) {
                return Err(ClawError::PermissionDenied(format!(
                    "skill step '{}' is disabled by the original agent profile",
                    step.action
                )));
            }
        }
        let parent_run = context
            .run_id
            .as_deref()
            .ok_or_else(|| ClawError::PermissionDenied("skill has no durable parent run".into()))?;
        let limit = parent
            .budget
            .checkpoint()
            .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
            .limits
            .max_item_bytes;
        let mut records: Vec<StepRecord> = Vec::new();
        for (index, definition) in steps.iter().enumerate() {
            let outputs: Vec<_> = records.iter().map(|record| &record.message).collect();
            let arguments = bound_arguments(definition, input, &outputs)?;
            // Fail-closed re-check at dispatch time: the model-supplied step
            // must be inside the skill's allowed tools.
            if !skill
                .allowed_tools
                .iter()
                .any(|allowed| allowed == &definition.action)
            {
                return Err(self.rejected_before_dispatch(&skill.id, definition, index));
            }
            let action_id = parent.plan.child_action_id(
                parent_run,
                &context.action_id,
                invocation_index as u64,
                index,
                limit,
            )?;
            let run_id = format!("agent:{}:tool:{action_id}", parent.owner.trace_id);
            let action = Action::new(
                action_id.clone(),
                ActionKind::Custom(definition.action.clone()),
                definition.action.clone(),
                arguments.clone(),
            );
            let command = GraphCommand::StartWithSnapshot {
                run_id: run_id.clone(),
                // Graph checkpoints use the request trace as their internal thread key.
                thread_id: parent.owner.trace_id.clone(),
                goal: format!("skill '{}' step {index}", skill.id),
                action,
                snapshot_fingerprint: parent.snapshot_fingerprint.clone(),
            };
            match graph
                .command_with_owner_and_budget(
                    command,
                    Some(parent.owner.clone()),
                    parent.budget.clone(),
                )
                .await
            {
                GraphOutcome::Completed(result) => records.push(StepRecord {
                    action: definition.action.clone(),
                    outcome: "done",
                    message: result.output,
                    replayed: false,
                }),
                GraphOutcome::Recovered(output) => records.push(StepRecord {
                    action: definition.action.clone(),
                    outcome: "done",
                    message: output,
                    // The committed step record replayed its output instead
                    // of re-running the tool.
                    replayed: true,
                }),
                GraphOutcome::Interrupted(interrupt) => {
                    return Err(interrupt.into_error(parent.owner.trace_id.clone(), run_id));
                }
                GraphOutcome::Cancelled => {
                    records.push(StepRecord {
                        action: definition.action.clone(),
                        outcome: "failed_before_effect",
                        message: claw_api::ToolOutput::error("step was cancelled"),
                        replayed: false,
                    });
                    return Ok(self.settle(skill, "failed", &records));
                }
                GraphOutcome::Failed(error) => {
                    let effectful = kernel.get_tool(&definition.action).is_some_and(|tool| {
                        let semantics = tool.semantics_for(&arguments);
                        semantics.external_side_effect && !semantics.read_only
                    });
                    if effectful {
                        match graph
                            .load_owned_action(&run_id, &action_id, &parent.owner)
                            .await
                        {
                            Ok(None) => {}
                            Ok(Some(_)) | Err(_) => {
                                return Err(ClawError::RecoveryRequired {
                                    trace_id: parent.owner.trace_id.clone(),
                                    run_id,
                                    action_id,
                                    tool_name: definition.action.clone(),
                                });
                            }
                        }
                    }
                    records.push(StepRecord {
                        action: definition.action.clone(),
                        outcome: "failed_before_effect",
                        message: claw_api::ToolOutput::error(error),
                        replayed: false,
                    });
                    return Ok(self.settle(skill, "failed", &records));
                }
            }
        }
        Ok(self.settle(skill, "succeeded", &records))
    }

    fn settle(
        &self,
        skill: &SkillTemplate,
        outcome: &str,
        records: &[StepRecord],
    ) -> claw_api::ToolOutput {
        let outcome = if outcome == "succeeded" {
            self.predicate_outcome(skill, records)
        } else {
            outcome
        };
        let report = json!({
            "tool": SKILL_RUN_TOOL,
            "skill": skill.id,
            "outcome": outcome,
            "steps": Self::steps_summary(records),
            "physical_target_status": "unknown",
        });
        let mut content = vec![claw_api::ToolContent::Json { value: report }];
        for record in records {
            content.extend(
                record
                    .message
                    .content
                    .iter()
                    .filter(|content| matches!(content, claw_api::ToolContent::Media { .. }))
                    .cloned(),
            );
        }
        claw_api::ToolOutput {
            content,
            is_error: outcome == "failed",
        }
    }

    fn predicate_outcome(&self, template: &SkillTemplate, records: &[StepRecord]) -> &'static str {
        let Some(execution) = &template.execution else {
            return "unknown";
        };
        use claw_api::SkillPredicate;
        if execution.predicate == SkillPredicate::StepsFinished {
            return "succeeded";
        }
        let tool = if execution.predicate == SkillPredicate::MicroduckHealth {
            "microduck_health"
        } else {
            "microduck_motion"
        };
        let Ok(kernel) = self.wiring.kernel() else {
            return "unknown";
        };
        if kernel.tool_registration_source(tool) != Some("builtin") {
            return "unknown";
        }
        let Some(record) = records.iter().rev().find(|record| record.action == tool) else {
            return "unknown";
        };
        let Ok(output) = record.message.structured_value() else {
            return "unknown";
        };
        match execution.predicate {
            SkillPredicate::MicroduckHealth => {
                match (output["healthy"].as_bool(), output["degraded"].as_bool()) {
                    (Some(true), Some(false)) => "succeeded",
                    (Some(_), Some(_)) => "failed",
                    _ => "unknown",
                }
            }
            SkillPredicate::MicroduckMotionObserved
                if output["application_status"] == "write_and_fresh_state_observed" =>
            {
                "succeeded"
            }
            SkillPredicate::MicroduckStopIntentCleared
                if output["application_status"] == "velocity_intent_cleared"
                    && output["feedback_status"] == "intent_clear_and_fresh_state_observed" =>
            {
                "succeeded"
            }
            _ => "unknown",
        }
    }
}

struct StepRecord {
    action: String,
    outcome: &'static str,
    message: claw_api::ToolOutput,
    replayed: bool,
}

struct ScopedSkillRunTool {
    executor: SkillRunTool,
    scope: RunScope,
    semantics: ToolSemantics,
}

#[async_trait]
impl Tool for ScopedSkillRunTool {
    fn name(&self) -> &str {
        SKILL_RUN_TOOL
    }
    fn description(&self) -> &str {
        self.executor.description()
    }
    fn parameters(&self) -> Value {
        self.executor.parameters()
    }
    fn category(&self) -> &str {
        "skill"
    }
    fn limits(&self) -> ToolLimits {
        self.executor.limits()
    }
    fn validate_arguments(&self, arguments: &Value) -> Result<(), ClawError> {
        self.scope.plan.verify(
            arguments,
            self.scope
                .budget
                .checkpoint()
                .map_err(|error| ClawError::ResourceLimit(error.to_string()))?
                .limits
                .max_item_bytes,
        )?;
        for frozen in &self.scope.plan.invocations {
            validate_inputs(&frozen.template, &frozen.invocation.arguments)?;
        }
        Ok(())
    }
    fn requires_confirmation(&self) -> bool {
        self.scope
            .plan
            .invocations
            .iter()
            .any(|frozen| frozen.template.require_confirmation)
    }
    fn semantics(&self) -> ToolSemantics {
        self.semantics
    }
    fn semantics_for(&self, _: &Value) -> ToolSemantics {
        self.semantics
    }
    fn recovery_capabilities_for(&self, arguments: &Value) -> ToolRecoveryCapabilities {
        self.executor.recovery_capabilities_for(arguments)
    }
    async fn execute(&self, _: Value) -> Result<String, ClawError> {
        Err(ClawError::PermissionDenied(
            "skill execution requires its original context".into(),
        ))
    }
    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        self.executor
            .execute_with_scope(arguments, context, &self.scope)
            .await
    }
}

#[async_trait]
impl Tool for SkillRunTool {
    async fn execution_snapshot(
        &self,
        arguments: &Value,
        context: &ToolExecutionContext,
    ) -> Result<Option<Arc<dyn Tool>>, ClawError> {
        let scope = self.wiring.scope(context, arguments).await?;
        let steps = scope
            .plan
            .invocations
            .iter()
            .flat_map(|frozen| {
                frozen.template.execution.iter().flat_map(move |execution| {
                    execution.steps.iter().map(move |step| {
                        bound_arguments(step, &frozen.invocation.arguments, &[])
                            .map(|arguments| (step.action.clone(), arguments))
                    })
                })
            })
            .collect::<Result<Vec<_>, _>>();
        let semantics = steps
            .map(|steps| self.steps_semantics(&steps))
            .unwrap_or_default();
        Ok(Some(Arc::new(ScopedSkillRunTool {
            executor: SkillRunTool {
                skills: self.skills.clone(),
                diagnostics: self.diagnostics.clone(),
                wiring: self.wiring.clone(),
            },
            scope,
            semantics,
        })))
    }
    fn name(&self) -> &str {
        SKILL_RUN_TOOL
    }

    fn description(&self) -> &str {
        "Run frozen host skills by name and arguments. Every leaf tool uses the original policy and budget."
    }

    fn validate_arguments(&self, arguments: &Value) -> Result<(), ClawError> {
        self.validated_invocations(arguments).map(|_| ())
    }

    fn classify(&self, arguments: &Value) -> claw_api::ToolRisk {
        match self.validated_invocations(arguments) {
            Ok(invocations)
                if invocations.iter().any(|invocation| {
                    self.lookup_skill(&invocation.skill)
                        .is_ok_and(|skill| skill.require_confirmation)
                }) =>
            {
                claw_api::ToolRisk::Medium
            }
            Ok(_) => claw_api::ToolRisk::Low,
            Err(_) => claw_api::ToolRisk::Critical,
        }
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "invocations": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "skill": {"type": "string"},
                            "arguments": {"type": "object"}
                        },
                        "required": ["skill", "arguments"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["invocations"],
            "additionalProperties": false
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
        let resolved = (|| {
            let invocations = self.validated_invocations(arguments)?;
            let mut steps = Vec::new();
            for invocation in invocations {
                let skill = self.lookup_skill(&invocation.skill)?;
                let execution = skill
                    .execution
                    .as_ref()
                    .ok_or_else(|| ClawError::Tool("guidance is not executable".into()))?;
                for definition in &execution.steps {
                    steps.push((
                        definition.action.clone(),
                        bound_arguments(definition, &invocation.arguments, &[])?,
                    ));
                }
            }
            Ok::<_, ClawError>(steps)
        })();
        resolved
            .map(|steps| self.steps_semantics(&steps))
            .unwrap_or_default()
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
        let _ = arguments;
        Err(ClawError::PermissionDenied(
            "skill execution requires the original trusted request scope".into(),
        ))
    }

    async fn execute_output_with_context(
        &self,
        arguments: Value,
        context: &ToolExecutionContext,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        // The scope is stable within one agent run: an agent-run resume
        // re-executes the same tool call id, so committed step records
        // replay their outputs instead of re-running the tools.
        let parent = self.wiring.scope(context, &arguments).await?;
        self.execute_with_scope(arguments, context, &parent).await
    }
}

/// Register the skill execution tool over the final skill set. The kernel and
/// graph runner are wired right after assembly completes.
pub(crate) fn register_skill_run_tool(
    registry: &mut ToolRegistry,
    skills: Arc<Vec<SkillTemplate>>,
    diagnostics: Arc<Vec<SkillDiagnostic>>,
    wiring: Arc<Wiring>,
) -> Result<Arc<Wiring>, ToolRegistrationError> {
    let (tool, wiring) = SkillRunTool::new(skills, diagnostics, wiring);
    registry.register_arc(tool)?;
    Ok(wiring)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_guidance_modes_share_identical_execution_plans() {
        let mut template = skill("capture", &["echo"]);
        template.execution = Some(claw_api::SkillExecution {
            steps: vec![claw_api::SkillExecutableStep {
                action: "echo".into(),
                args: Default::default(),
            }],
            predicate: claw_api::SkillPredicate::StepsFinished,
        });
        let before = serde_json::to_string(&template).unwrap();
        let input = json!({"invocations":[{"skill":"capture","arguments":{}}]});
        let plan = freeze_plan(std::slice::from_ref(&template), &input, 256 * 1024).unwrap();
        for mode in [
            claw_api::skill::SkillGuidance::Structured,
            claw_api::skill::SkillGuidance::Concise,
        ] {
            let description =
                guidance_description(std::slice::from_ref(&template), mode, None).unwrap();
            assert!(description.contains("capture"));
            assert!(description.contains("Original task permissions"));
            assert_eq!(serde_json::to_string(&template).unwrap(), before);
            assert_eq!(
                freeze_plan(std::slice::from_ref(&template), &input, 256 * 1024)
                    .unwrap()
                    .fingerprint,
                plan.fingerprint
            );
        }
    }

    #[test]
    fn skill_guidance_projects_only_actual_original_lease_dependencies() {
        let mut allowed = skill("allowed", &["echo", "unused_disabled"]);
        allowed.execution = Some(claw_api::SkillExecution {
            steps: vec![claw_api::SkillExecutableStep {
                action: "echo".into(),
                args: Default::default(),
            }],
            predicate: claw_api::SkillPredicate::StepsFinished,
        });
        let mut disabled = allowed.clone();
        disabled.id = "disabled".into();
        disabled.allowed_tools.push("disabled_leaf".into());
        disabled.execution.as_mut().unwrap().steps[0].action = "disabled_leaf".into();
        let mut undeclared = allowed.clone();
        undeclared.id = "undeclared".into();
        undeclared.allowed_tools.clear();
        let skills = vec![allowed, disabled, undeclared, skill("guidance", &[])];
        let visible = std::collections::BTreeSet::from(["echo".into(), "skill_run".into()]);
        let before = serde_json::to_vec(&skills).unwrap();
        let arguments = json!({"invocations":[{"skill":"allowed","arguments":{}}]});
        let fingerprint = freeze_plan(&skills, &arguments, 256 * 1024)
            .unwrap()
            .fingerprint;
        for mode in [
            claw_api::skill::SkillGuidance::Structured,
            claw_api::skill::SkillGuidance::Concise,
        ] {
            let description = guidance_description(&skills, mode, Some(&visible)).unwrap();
            let (_, catalog) = description.split_once("Catalog: ").unwrap();
            let entries: Vec<Value> = serde_json::from_str(catalog).unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0]["skill"], "allowed");
            assert_eq!(entries[0]["availability"], "executable");
            assert_eq!(entries[1]["skill"], "guidance");
            assert_eq!(entries[1]["availability"], "guidance");
            let global = guidance_description(&skills, mode, None).unwrap();
            let (_, global) = global.split_once("Catalog: ").unwrap();
            assert_eq!(serde_json::from_str::<Vec<Value>>(global).unwrap().len(), 4);
            assert_eq!(serde_json::to_vec(&skills).unwrap(), before);
            assert_eq!(
                freeze_plan(&skills, &arguments, 256 * 1024)
                    .unwrap()
                    .fingerprint,
                fingerprint
            );
        }
        let arguments = json!({"invocations":[{"skill":"disabled","arguments":{}}]});
        let plan = freeze_plan(&skills, &arguments, 256 * 1024).unwrap();
        assert!(matches!(
            validate_plan_visibility(&plan, &visible),
            Err(ClawError::PermissionDenied(reason))
                if reason == "skill step 'disabled_leaf' is disabled by the original skill or agent profile"
        ));
    }

    #[test]
    fn stop_parameters_are_checked_before_a_plan_can_dispatch() {
        let mut template = skill("stop", &["microduck_motion"]);
        template.input_schema = json!({"type":"object","properties":{"action":{"type":"string","enum":["stop"]}},"additionalProperties":false});
        assert!(validate_inputs(&template, &json!({})).is_ok());
        assert!(validate_inputs(&template, &json!({"action":"stop"})).is_ok());
        assert!(validate_inputs(&template, &json!({"action":"move"})).is_err());
        assert!(validate_inputs(&template, &json!({"action":1})).is_err());
    }

    #[test]
    fn plan_preview_binds_constants_and_inputs_without_inventing_prior_results() {
        let mut template = skill("preview", &["echo"]);
        template.input_schema = json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false});
        template.execution = Some(claw_api::SkillExecution {
            predicate: claw_api::SkillPredicate::StepsFinished,
            steps: vec![
                SkillStep {
                    action: "echo".into(),
                    args: std::collections::BTreeMap::from([
                        (
                            "name".into(),
                            SkillArgument::Input {
                                name: "name".into(),
                            },
                        ),
                        ("fixed".into(), SkillArgument::Literal { value: json!(3) }),
                    ]),
                },
                SkillStep {
                    action: "echo".into(),
                    args: std::collections::BTreeMap::from([(
                        "prior".into(),
                        SkillArgument::StepField {
                            step: 0,
                            pointer: "/value".into(),
                        },
                    )]),
                },
            ],
        });
        let arguments = json!({"invocations":[{"skill":"preview","arguments":{"name":"duck"}}]});
        let frozen = freeze_plan(&[template], &arguments, 256 * 1024).unwrap();
        let preview = preview_plan(&frozen, "snapshot".into()).unwrap();
        assert_eq!(
            preview.invocations[0].steps[0].arguments,
            json!({"name":"duck","fixed":3})
        );
        assert_eq!(preview.invocations[0].steps[1].arguments, json!({}));
        assert!(matches!(
            &preview.invocations[0].steps[1].unresolved_arguments["prior"],
            SkillArgument::StepField { step: 0, .. }
        ));
        assert_eq!(preview.plan_fingerprint, frozen.fingerprint);
        frozen.verify(&arguments, 256 * 1024).unwrap();
    }

    #[test]
    fn frozen_plan_has_a_stable_bounded_fingerprint_and_detects_changes() {
        let mut template = skill("frozen", &["echo"]);
        template.execution = Some(claw_api::SkillExecution {
            steps: vec![claw_api::SkillExecutableStep {
                action: "echo".into(),
                args: Default::default(),
            }],
            predicate: claw_api::SkillPredicate::StepsFinished,
        });
        let arguments = json!({"invocations":[{"skill":"frozen","arguments":{}}]});
        let plan = freeze_plan(&[template.clone()], &arguments, 256 * 1024).unwrap();
        assert_eq!(
            plan.fingerprint,
            freeze_plan(&[template.clone()], &arguments, 256 * 1024)
                .unwrap()
                .fingerprint
        );
        assert!(plan.verify(&arguments, 256 * 1024).unwrap() > 0);
        assert!(freeze_plan(&[template], &arguments, 8).is_err());
        let mut changed = plan.clone();
        changed.invocations[0].template.prompt = "a later template".into();
        assert!(changed.verify(&arguments, 256 * 1024).is_err());
        assert!(
            plan.verify(
                &json!({"invocations":[{"skill":"frozen","arguments":{"changed":true}}]}),
                256 * 1024
            )
            .is_err()
        );
    }

    #[test]
    fn skill_inputs_enforce_numeric_bounds_before_binding() {
        let mut template = skill("bounded", &[]);
        template.input_schema = json!({
            "type":"object", "properties":{
                "speed":{"type":"number","minimum":-0.25,"maximum":0.25}
            }, "required":["speed"], "additionalProperties":false
        });
        for speed in [-0.25, 0.0, 0.25] {
            assert!(validate_inputs(&template, &json!({"speed":speed})).is_ok());
        }
        for input in [
            json!({"speed":-0.250001}),
            json!({"speed":0.250001}),
            json!({"speed":"0.1"}),
            json!({"speed":null}),
            json!({"speed":0.1,"extra":1}),
            json!({}),
        ] {
            assert!(validate_inputs(&template, &input).is_err(), "{input}");
        }
    }

    #[test]
    fn invalid_skill_arguments_are_denied_before_confirmation() {
        let mut template = skill("bounded", &["scope_echo"]);
        template.input_schema = json!({
            "type":"object", "properties":{
                "speed":{"type":"number","maximum":0.25}
            }, "additionalProperties":false
        });
        template.execution = Some(claw_api::SkillExecution {
            steps: vec![claw_api::SkillExecutableStep {
                action: "scope_echo".into(),
                args: std::collections::BTreeMap::new(),
            }],
            predicate: claw_api::SkillPredicate::StepsFinished,
        });
        let (tool, _) = SkillRunTool::new(
            Arc::new(vec![template]),
            Arc::new(vec![]),
            Arc::new(Wiring::default()),
        );
        let decision = claw_tools::PolicyGate::default().evaluate(
            tool.as_ref(),
            &json!({"invocations":[{"skill":"bounded","arguments":{"speed":1}}]}),
        );
        assert!(
            matches!(decision, claw_api::PolicyDecision::Deny { reason } if reason.contains("maximum"))
        );
    }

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
            execution: None,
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

    #[tokio::test]
    async fn skill_observation_inherits_the_nonrepeatable_read_guarantee() {
        struct Observe;
        #[async_trait]
        impl Tool for Observe {
            fn name(&self) -> &str {
                "capture"
            }
            fn description(&self) -> &str {
                "Capture a new observation"
            }
            fn parameters(&self) -> Value {
                json!({"type":"object"})
            }
            fn semantics(&self) -> ToolSemantics {
                ToolSemantics {
                    read_only: true,
                    idempotent: false,
                    destructive: false,
                    external_side_effect: false,
                    safety_action: false,
                }
            }
            async fn execute(&self, _: Value) -> claw_api::Result<String> {
                panic!("metadata inspection must not capture")
            }
        }
        let kernel = Arc::new(ExecutionKernel::with_tools(
            vec![Arc::new(Observe)],
            claw_tools::PolicyGate::default(),
        ));
        let graph = Arc::new(GraphRunner::new(
            kernel.clone(),
            Arc::new(crate::MemoryCheckpointStore::default()),
        ));
        let tool = SkillRunTool {
            skills: Arc::new(Vec::new()),
            diagnostics: Arc::new(Vec::new()),
            wiring: Arc::new(Wiring::default()),
        };
        tool.wiring.wire(&kernel, &graph).unwrap();
        let semantics = tool.steps_semantics(&[("capture".into(), json!({}))]);
        assert!(semantics.read_only);
        assert!(!semantics.idempotent);
        assert!(!semantics.external_side_effect);
    }

    #[test]
    fn invocation_parser_rejects_primitive_steps_and_invalid_arguments() {
        assert!(parse_invocations(&json!({"steps":[{"action":"file"}]})).is_err());
        assert!(parse_invocations(&json!({"invocations":[]})).is_err());
        assert!(
            parse_invocations(&json!({"invocations":[{"skill":"s","arguments":[1]}]})).is_err()
        );
        assert!(parse_invocations(&json!({"invocations":[{"skill":"","arguments":{}}]})).is_err());
        assert!(
            parse_invocations(&json!({"invocations":[{"skill":"s","arguments":{}}],"steps":[]}))
                .is_err()
        );
        let parsed =
            parse_invocations(&json!({"invocations":[{"skill":"s","arguments":{"input":"x"}}]}))
                .unwrap();
        assert_eq!(parsed[0].skill, "s");
        assert_eq!(parsed[0].arguments["input"], "x");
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
        let (tool, _wiring) = SkillRunTool::new(
            Arc::new(vec![]),
            Arc::new(vec![]),
            Arc::new(Wiring::default()),
        );
        assert_eq!(tool.name(), SKILL_RUN_TOOL);
        assert_eq!(tool.category(), "skill");
        assert_eq!(tool.policy_hint(), ToolPolicyHint::Default);
        assert!(tool.required_capabilities().is_empty());
        assert!(tool.limits().max_concurrency >= 1);
        assert_eq!(tool.classify(&json!({})), ToolRisk::Critical);
        assert!(tool.validate_arguments(&json!({})).is_err());
    }
}
