//! Human approval commands for autonomous high-risk changes.

use crate::state::AppState;
use claw_api::{GovernanceDecision, GovernanceProposal};
use claw_runtime::AgentToolProfile;
use tauri::State;

fn parse_decision(value: &str) -> Result<GovernanceDecision, String> {
    match value.trim() {
        "approve" => Ok(GovernanceDecision::Approve),
        "reject" => Ok(GovernanceDecision::Reject),
        _ => Err("decision must be approve or reject".to_string()),
    }
}

#[tauri::command]
pub async fn list_governance_proposals(
    state: State<'_, AppState>,
) -> Result<Vec<GovernanceProposal>, String> {
    state.ensure_open()?;
    state
        .facade
        .list_governance_proposals()
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn review_governance_change(
    state: State<'_, AppState>,
    proposal_id: String,
    reviewer_id: String,
    decision: String,
) -> Result<GovernanceProposal, String> {
    state.ensure_open()?;
    if proposal_id.trim().is_empty() || proposal_id.len() > 128 {
        return Err("A valid proposal_id is required".to_string());
    }
    if reviewer_id.trim().is_empty() || reviewer_id.len() > 128 {
        return Err("A valid reviewer_id is required".to_string());
    }
    state
        .facade
        .review_governance_change(&proposal_id, parse_decision(&decision)?, &reviewer_id)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn propose_model_change(
    state: State<'_, AppState>,
    model: String,
    requested_by: String,
) -> Result<GovernanceProposal, String> {
    state.ensure_open()?;
    state
        .facade
        .propose_model_change(model, &requested_by)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn apply_model_change(
    state: State<'_, AppState>,
    proposal_id: String,
    model: String,
) -> Result<claw_api::ConfigUpdateResult, String> {
    state.ensure_open()?;
    state
        .facade
        .apply_approved_model_change(&proposal_id, model)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn propose_agent_tool_profile(
    state: State<'_, AppState>,
    agent_id: String,
    profile: AgentToolProfile,
    requested_by: String,
) -> Result<GovernanceProposal, String> {
    state.ensure_open()?;
    state
        .facade
        .propose_agent_tool_profile(&agent_id, profile, &requested_by)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn apply_agent_tool_profile(
    state: State<'_, AppState>,
    proposal_id: String,
    agent_id: String,
    profile: AgentToolProfile,
) -> Result<AgentToolProfile, String> {
    state.ensure_open()?;
    state
        .facade
        .apply_approved_agent_tool_profile(&proposal_id, &agent_id, profile)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::parse_decision;
    use claw_api::GovernanceDecision;

    #[test]
    fn decisions_are_fail_closed() {
        assert_eq!(
            parse_decision("approve").unwrap(),
            GovernanceDecision::Approve
        );
        assert_eq!(
            parse_decision("reject").unwrap(),
            GovernanceDecision::Reject
        );
        assert!(parse_decision("apply").is_err());
    }
}
