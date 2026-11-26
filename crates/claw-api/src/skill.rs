//! Skill support for Claw Agent runtime.
//!
//! A skill is a data-only workflow definition loaded from a `SKILL.md` file.
//! It carries no executable closure and no local code reference: the graph
//! runtime interprets the prompt and invokes only the explicitly allowed
//! catalog tools, so the tool registry, policy gate and audit chain stay the
//! single source of truth for what a skill is allowed to do.

use crate::error::ClawError;
use crate::tool::{ToolCompletionEvidence, ToolLocalWorkLifetime};
use serde::{Deserialize, Serialize};

/// Provider-visible skill catalog projection; execution and authorization are unchanged.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkillGuidance {
    #[default]
    Structured,
    Concise,
}
use serde_json::Value;
use std::path::PathBuf;

/// Data-only workflow definition loaded from a `SKILL.md` file.
///
/// Templates deliberately do not contain an executable closure or local code
/// reference. The graph runtime interprets the prompt and invokes only the
/// explicitly allowed catalog tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillTemplate {
    pub id: String,
    pub description: String,
    pub prompt: String,
    pub input_schema: Value,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub require_confirmation: bool,
    pub source: PathBuf,
    /// SHA-256 fingerprint for change detection only; it is not provenance
    /// authentication.
    pub fingerprint: String,
    /// Optional host-verifiable contract. Absent for legacy skill files; a
    /// present contract is cross-checked against the host assembly before the
    /// template is offered.
    #[serde(default)]
    pub contract: Option<SkillContract>,
    /// Fixed data-only steps. Guidance without this definition is not executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<SkillExecution>,
}

/// Explicit invocation used by model-selected and model-free skill requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillInvocation {
    pub skill: String,
    pub arguments: Value,
}

/// An ordered plan frozen with the skill template's source fingerprint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillExecution {
    pub steps: Vec<SkillExecutableStep>,
    #[serde(default)]
    pub predicate: SkillPredicate,
}

/// One registered tool call with bounded, deterministic argument bindings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillExecutableStep {
    pub action: String,
    #[serde(default)]
    pub args: std::collections::BTreeMap<String, SkillArgument>,
}

/// No expressions, scripts or arbitrary code are evaluated by a binding.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case", deny_unknown_fields)]
pub enum SkillArgument {
    Literal { value: Value },
    Input { name: String },
    StepField { step: usize, pointer: String },
}

/// Finite checks implemented by the runtime; none claims physical target attainment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillPredicate {
    #[default]
    StepsFinished,
    MicroduckHealth,
    MicroduckMotionObserved,
    MicroduckStopIntentCleared,
}

/// Tools and capabilities the host must have registered and granted before a
/// skill's prompt may be offered for execution.
///
/// Preconditions are host-verifiable facts, not model-facing hints: runtime
/// assembly cross-checks them against the registered tool catalog and the
/// granted capability set, and drops the skill with a diagnostic when they do
/// not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillPreconditions {
    /// Catalog tools the host must have registered.
    pub required_tools: Vec<String>,
    /// Capabilities the host must have granted to the runtime.
    pub required_capabilities: Vec<String>,
    /// Whether the skill assumes the bounded Microduck motion channel is
    /// assembled. The assembly verifies this against the registered motion
    /// tool instead of trusting the declaration.
    pub motion_available: bool,
}

/// What a successful skill run establishes and what it must never claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillPostcondition {
    /// Completion evidence the underlying tool return can actually carry.
    /// A data-only skill cannot claim [`ToolCompletionEvidence::
    /// PhysicalTargetObserved`]; the loader rejects it.
    pub establishes: ToolCompletionEvidence,
    /// Explicit non-claims that hold after every successful run, stated in
    /// the skill's own reporting vocabulary.
    pub does_not_claim: Vec<String>,
}

/// Failure modes a skill declares it can surface. A data-only skill never
/// executes local code, so every mode maps onto an underlying tool or daemon
/// outcome rather than a skill-side decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillFailureMode {
    /// The host assembly could not satisfy the declared preconditions.
    InvalidPrecondition,
    /// Arguments the tool or daemon must refuse before any side effect.
    InvalidInput,
    /// The device or its socket could not be reached.
    DeviceUnavailable,
    /// The daemon explicitly refused the request.
    DaemonRefused,
    /// A side-effecting action may have been sent without a trustworthy
    /// acknowledgment; it must not be retried automatically.
    UncertainOutcome,
}

/// Cancellation guarantees for the skill's underlying tool calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillCancellation {
    /// Lifetime of the tool future's local work.
    pub local_work: ToolLocalWorkLifetime,
    /// Whether dropping the underlying transport connection is itself the
    /// revoke path (connection-as-lease), as on the Microduck agent channel.
    pub connection_is_lease: bool,
    /// No fabricated acknowledgment may stand in for a lost one.
    pub no_synthetic_ack: bool,
    /// An uncertain or lost action must never be retried automatically.
    pub no_auto_retry: bool,
}

/// Host-verifiable contract of one skill: preconditions, postconditions,
/// declared failure modes and cancellation guarantees.
///
/// The contract is data, not enforcement; enforcement stays in the tool
/// registry, the policy gate and the audit chain. Runtime assembly drops a
/// skill whose contract preconditions the host cannot satisfy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillContract {
    /// Preconditions the host verifies at assembly time.
    pub preconditions: SkillPreconditions,
    /// Postconditions and non-claims of a successful run.
    pub postconditions: SkillPostcondition,
    /// Failure modes the skill can surface.
    pub failure_modes: Vec<SkillFailureMode>,
    /// Cancellation guarantees of the underlying tool calls.
    pub cancellation: SkillCancellation,
}

/// Skill error type
#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    #[error("Skill not found: {0}")]
    NotFound(String),

    #[error("Checksum verification failed: {0}")]
    ChecksumFailed(String),

    #[error("Policy violation: {0}")]
    PolicyViolation(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Parse error: {0}")]
    Parse(String),

    #[error("Tool error: {0}")]
    Tool(#[from] ClawError),
}

/// Validate the bounded request shape shared by explicit and model-selected skills.
pub fn validate_invocations(invocations: &[SkillInvocation]) -> crate::Result<()> {
    if invocations.is_empty() || invocations.len() > 12 {
        return Err(crate::ClawError::Config(
            "skill request must contain between 1 and 12 invocations".into(),
        ));
    }
    for invocation in invocations {
        if invocation.skill.trim().is_empty() || !invocation.arguments.is_object() {
            return Err(crate::ClawError::Config(
                "skill invocation requires a name and object arguments".into(),
            ));
        }
    }
    crate::budget::serialized_json_size(invocations, 256 * 1024)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_skill_error_display() {
        let err = SkillError::NotFound("test".into());
        assert_eq!(err.to_string(), "Skill not found: test");
    }
}
