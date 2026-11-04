//! Skill support for Claw Agent runtime.
//!
//! A skill is a data-only workflow definition loaded from a `SKILL.md` file.
//! It carries no executable closure and no local code reference: the graph
//! runtime interprets the prompt and invokes only the explicitly allowed
//! catalog tools, so the tool registry, policy gate and audit chain stay the
//! single source of truth for what a skill is allowed to do.

use crate::error::ClawError;
use serde::{Deserialize, Serialize};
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_skill_error_display() {
        let err = SkillError::NotFound("test".into());
        assert_eq!(err.to_string(), "Skill not found: test");
    }
}
