//! Runtime-side validation and fingerprinting for governance proposals.

use claw_api::{GovernanceDomain, GovernanceProposal};
use claw_config::ConfigPatch;
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Fingerprint a serialized candidate without retaining its contents in the
/// governance ledger. Structured inputs used by the runtime are serialized in
/// stable field order and are bounded before they reach this function.
pub fn fingerprint_serializable<T: Serialize>(value: &T) -> Result<String, claw_api::ClawError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| claw_api::ClawError::Serialization(error.to_string()))?;
    let digest = Sha256::digest(bytes);
    Ok(format!("sha256:{digest:x}"))
}

/// Return the high-risk domain of a configuration patch, if any.
#[must_use]
pub fn config_patch_risk(patch: &ConfigPatch) -> Option<GovernanceDomain> {
    patch
        .agent
        .as_ref()
        .and_then(|agent| agent.model.as_ref())
        .map(|_| GovernanceDomain::Model)
}

/// Validate a proposal actor before it is recorded as an audit subject.
pub fn validate_governance_actor(actor: &str) -> Result<(), claw_api::ClawError> {
    let trimmed = actor.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(claw_api::ClawError::Config(
            "governance actor must contain 1-128 bytes".to_string(),
        ));
    }
    Ok(())
}

/// Validate a target and prevent autonomous proposals from escaping the
/// managed workspace or smuggling path traversal into the audit ledger.
pub fn validate_governance_target(
    domain: GovernanceDomain,
    target: &str,
) -> Result<(), claw_api::ClawError> {
    let target = target.trim();
    if target.is_empty() || target.len() > 256 {
        return Err(claw_api::ClawError::Config(
            "governance target must contain 1-256 bytes".to_string(),
        ));
    }

    match domain {
        GovernanceDomain::Source | GovernanceDomain::WorkspaceRule => {
            let normalized = target.replace('\\', "/");
            let is_absolute = normalized.starts_with('/')
                || normalized.starts_with("./")
                || normalized
                    .as_bytes()
                    .get(1)
                    .is_some_and(|byte| *byte == b':');
            let has_parent = normalized.split('/').any(|segment| segment == "..");
            let managed = normalized == "AGENTS.md"
                || normalized == "CLAUDE.md"
                || normalized == ".github/copilot-instructions.md"
                || normalized == "CONTRIBUTING.md"
                || normalized == "Cargo.toml"
                || normalized == "Cargo.lock"
                || normalized == ".gitignore"
                || normalized == ".gitattributes"
                || ["docs/", "crates/", "scripts/", "tests/", "benches/"]
                    .iter()
                    .any(|prefix| normalized.starts_with(prefix));
            if is_absolute || has_parent || !managed {
                return Err(claw_api::ClawError::PermissionDenied(format!(
                    "governance target '{target}' is outside managed workspace roots"
                )));
            }
        }
        GovernanceDomain::Model => {
            if target != "config.agent.model" {
                return Err(claw_api::ClawError::Config(
                    "model governance target must be config.agent.model".to_string(),
                ));
            }
        }
        GovernanceDomain::Permission | GovernanceDomain::Plugin => {
            if !target.starts_with("agent:") || !target.ends_with("/tool-profile") {
                return Err(claw_api::ClawError::Config(
                    "tool governance target must be agent:<id>/tool-profile".to_string(),
                ));
            }
        }
        GovernanceDomain::Prompt => {
            if !target.starts_with("prompt:") {
                return Err(claw_api::ClawError::Config(
                    "prompt governance target must start with prompt:".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Validate a complete metadata-only proposal before persistence.
pub fn validate_proposal(proposal: &GovernanceProposal) -> Result<(), claw_api::ClawError> {
    if proposal.proposal_id.trim().is_empty() || proposal.proposal_id.len() > 128 {
        return Err(claw_api::ClawError::Config(
            "proposal_id must contain 1-128 bytes".to_string(),
        ));
    }
    validate_governance_target(proposal.domain, &proposal.target)?;
    validate_governance_actor(&proposal.requested_by)?;
    if proposal.summary.trim().is_empty() || proposal.summary.len() > 512 {
        return Err(claw_api::ClawError::Config(
            "governance summary must contain 1-512 bytes".to_string(),
        ));
    }
    for (name, fingerprint) in [
        ("before_fingerprint", &proposal.before_fingerprint),
        ("after_fingerprint", &proposal.after_fingerprint),
    ] {
        if fingerprint.trim().is_empty() || fingerprint.len() > 256 {
            return Err(claw_api::ClawError::Config(format!(
                "{name} must contain 1-256 bytes"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_targets_are_workspace_scoped() {
        assert!(
            validate_governance_target(GovernanceDomain::Source, "crates/claw-api/src/lib.rs")
                .is_ok()
        );
        assert!(validate_governance_target(GovernanceDomain::Source, "../secrets.env").is_err());
        assert!(
            validate_governance_target(GovernanceDomain::WorkspaceRule, "D:/rules.md").is_err()
        );
    }

    #[test]
    fn model_and_profile_targets_are_explicit() {
        assert!(validate_governance_target(GovernanceDomain::Model, "config.agent.model").is_ok());
        assert!(validate_governance_target(GovernanceDomain::Model, "model-name").is_err());
        assert!(
            validate_governance_target(GovernanceDomain::Permission, "agent:one/tool-profile")
                .is_ok()
        );
        assert!(validate_governance_target(GovernanceDomain::Plugin, "plugin:one").is_err());
    }
}
