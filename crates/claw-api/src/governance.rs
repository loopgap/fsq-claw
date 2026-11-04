//! Contracts for human approval of high-risk autonomous changes.
//!
//! Autonomous iteration may propose changes, but presentation layers and
//! background loops must never treat a proposal as an authorization.  The
//! runtime persists the proposal and requires an explicit reviewer before an
//! approved change can be applied.

use serde::{Deserialize, Serialize};

/// High-risk domains that are never implicitly applied by an autonomous loop.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceDomain {
    Prompt,
    Model,
    Permission,
    Plugin,
    Source,
    WorkspaceRule,
}

/// Durable state of one governance proposal.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceStatus {
    Proposed,
    Approved,
    Rejected,
    Applied,
    Stale,
}

/// Explicit operator decision for one proposal.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceDecision {
    Approve,
    Reject,
}

/// Metadata-only proposal. Raw prompts, model replies, source contents and
/// secrets are intentionally excluded; fingerprints refer to the exact
/// candidate held by the caller/runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GovernanceProposal {
    pub proposal_id: String,
    pub domain: GovernanceDomain,
    pub target: String,
    pub summary: String,
    pub before_fingerprint: String,
    pub after_fingerprint: String,
    pub requested_by: String,
    pub status: GovernanceStatus,
    pub reviewer_id: Option<String>,
    pub audit_reference: Option<String>,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub applied_at: Option<String>,
}

impl GovernanceProposal {
    /// Return whether the proposal has passed the explicit approval gate.
    #[must_use]
    pub const fn is_approved(&self) -> bool {
        matches!(self.status, GovernanceStatus::Approved)
    }
}
