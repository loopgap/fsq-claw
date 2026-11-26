//! Binding data for the Microduck skills shipped in the repository `skills/`
//! directory.
//!
//! The `SKILL.md` files are the only source the loader reads; this module
//! mirrors their contract values as typed data so tests can verify that the
//! shipped files and the intended binding stay identical. It carries no
//! executable behavior: a skill remains a prompt the graph runtime
//! interprets, with the tool registry and the policy gate as the only
//! enforcement points.

use std::path::{Path, PathBuf};

use claw_api::microduck::{HEALTH_TOOL, MOTION_CAPABILITY, MOTION_TOOL};
use claw_api::{
    SkillCancellation, SkillContract, SkillFailureMode, SkillPostcondition, SkillPreconditions,
    ToolCompletionEvidence, ToolLocalWorkLifetime,
};

/// Skill id of the shipped health observation report.
pub const MICRODUCK_HEALTH_SKILL: &str = "microduck-health";
/// Skill id of the shipped bounded motion intent.
pub const MICRODUCK_MOTION_INTENT_SKILL: &str = "microduck-motion-intent";
/// Skill id of the shipped controlled stop with state confirmation.
pub const MICRODUCK_STOP_SKILL: &str = "microduck-stop";

/// Directory of the shipped Microduck skill sources.
#[must_use]
pub fn shipped_skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills")
}

/// Failure modes shared by the two motion-channel skills. A motion intent and
/// a stop can both be refused by the daemon, fail on arguments, miss the
/// device, or end uncertain because a side-effecting action was sent without
/// a trustworthy acknowledgment.
fn motion_failure_modes() -> Vec<SkillFailureMode> {
    vec![
        SkillFailureMode::InvalidPrecondition,
        SkillFailureMode::InvalidInput,
        SkillFailureMode::DeviceUnavailable,
        SkillFailureMode::DaemonRefused,
        SkillFailureMode::UncertainOutcome,
    ]
}

/// Cancellation guarantees of the agent-channel skills: each invocation owns
/// its connection, and on this channel dropping the connection is exactly the
/// daemon-visible revoke path.
fn agent_channel_cancellation() -> SkillCancellation {
    SkillCancellation {
        local_work: ToolLocalWorkLifetime::FutureOwnsWork,
        connection_is_lease: true,
        no_synthetic_ack: true,
        no_auto_retry: true,
    }
}

/// Contract of the shipped health observation report: one read-only health
/// call whose finished execution establishes nothing about physical safety.
#[must_use]
pub fn health_contract() -> SkillContract {
    SkillContract {
        preconditions: SkillPreconditions {
            required_tools: vec![HEALTH_TOOL.into()],
            required_capabilities: vec!["device-read".into()],
            motion_available: false,
        },
        postconditions: SkillPostcondition {
            establishes: ToolCompletionEvidence::ExecutionFinished,
            does_not_claim: vec!["健康结论不证明物理安全或静止".into()],
        },
        failure_modes: vec![
            SkillFailureMode::DeviceUnavailable,
            SkillFailureMode::InvalidInput,
        ],
        cancellation: SkillCancellation {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            // The health tool reads one frame and closes the socket; the
            // connection carries no lease and nothing to revoke.
            connection_is_lease: false,
            no_synthetic_ack: true,
            no_auto_retry: true,
        },
    }
}

/// Contract of the shipped bounded motion intent: one non-idempotent `move`
/// whose acknowledgment proves queue acceptance only.
#[must_use]
pub fn motion_intent_contract() -> SkillContract {
    SkillContract {
        preconditions: SkillPreconditions {
            required_tools: vec![MOTION_TOOL.into()],
            required_capabilities: vec![MOTION_CAPABILITY.into()],
            motion_available: true,
        },
        postconditions: SkillPostcondition {
            establishes: ToolCompletionEvidence::ExecutionFinished,
            does_not_claim: vec!["queue acceptance does not prove physical motion".into()],
        },
        failure_modes: motion_failure_modes(),
        cancellation: agent_channel_cancellation(),
    }
}

/// Contract of the shipped controlled stop: one stop call whose synchronous
/// acknowledgment clears the velocity intent only, with bounded fresh guard
/// reads performed by the same tool invocation.
#[must_use]
pub fn stop_contract() -> SkillContract {
    SkillContract {
        preconditions: SkillPreconditions {
            required_tools: vec![MOTION_TOOL.into()],
            required_capabilities: vec![MOTION_CAPABILITY.into()],
            motion_available: true,
        },
        postconditions: SkillPostcondition {
            establishes: ToolCompletionEvidence::ExecutionFinished,
            does_not_claim: vec![
                "safe_state: unconfirmed".into(),
                "仅清速度意图，不证明物理停止".into(),
            ],
        },
        failure_modes: motion_failure_modes(),
        cancellation: agent_channel_cancellation(),
    }
}

#[cfg(test)]
mod tests {
    use crate::skill_loader::load_skill_template_from_dir;
    use serde_json::json;

    use super::*;

    #[test]
    fn shipped_health_skill_binds_the_health_contract() {
        let template =
            load_skill_template_from_dir(&shipped_skills_dir().join(MICRODUCK_HEALTH_SKILL))
                .unwrap();
        assert_eq!(template.id, MICRODUCK_HEALTH_SKILL);
        assert_eq!(template.allowed_tools, [HEALTH_TOOL]);
        assert_eq!(template.required_capabilities, ["device-read"]);
        assert!(!template.require_confirmation);
        // The health call takes an empty object only.
        assert_eq!(
            template.input_schema["properties"],
            json!({}),
            "health takes no arguments"
        );
        assert_eq!(template.input_schema["additionalProperties"], json!(false));
        assert_eq!(template.contract.as_ref(), Some(&health_contract()));
    }

    #[test]
    fn shipped_motion_intent_skill_binds_the_motion_contract() {
        let template =
            load_skill_template_from_dir(&shipped_skills_dir().join(MICRODUCK_MOTION_INTENT_SKILL))
                .unwrap();
        assert_eq!(template.id, MICRODUCK_MOTION_INTENT_SKILL);
        assert_eq!(template.allowed_tools, [MOTION_TOOL]);
        assert_eq!(template.required_capabilities, [MOTION_CAPABILITY]);
        assert!(template.require_confirmation);
        assert_eq!(
            template.input_schema["required"],
            json!(["vx", "vy", "vyaw"])
        );
        assert_eq!(template.input_schema["additionalProperties"], json!(false));
        for (name, kind) in [("vx", "number"), ("vy", "number"), ("vyaw", "number")] {
            assert_eq!(
                template.input_schema["properties"][name]["type"], kind,
                "property '{name}' must be a {kind}"
            );
        }
        let execution = template.execution.as_ref().unwrap();
        assert_eq!(execution.steps.len(), 1);
        assert!(matches!(&execution.steps[0].args["action"],
            claw_api::SkillArgument::Literal { value } if value == "move"));
        assert!(template.prompt.contains("move"));
        assert_eq!(template.contract.as_ref(), Some(&motion_intent_contract()));
    }

    #[test]
    fn shipped_stop_skill_binds_the_stop_contract() {
        let template =
            load_skill_template_from_dir(&shipped_skills_dir().join(MICRODUCK_STOP_SKILL)).unwrap();
        assert_eq!(template.id, MICRODUCK_STOP_SKILL);
        assert_eq!(template.allowed_tools, [MOTION_TOOL]);
        assert_eq!(template.required_capabilities, [MOTION_CAPABILITY]);
        assert!(!template.require_confirmation);
        assert!(template.input_schema["required"].is_null());
        assert_eq!(
            template.input_schema["properties"]["action"]["enum"],
            json!(["stop"])
        );
        assert_eq!(template.input_schema["additionalProperties"], json!(false));
        assert_eq!(
            template.input_schema["properties"]
                .as_object()
                .unwrap()
                .len(),
            1,
            "the stop call takes the action and nothing else"
        );
        assert!(template.prompt.contains("post_observation"));
        assert_eq!(template.contract.as_ref(), Some(&stop_contract()));
    }
}
