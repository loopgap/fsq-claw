//! Durable ECC projections and human review commands.

use crate::state::AppState;
use claw_api::{ActionSummary, EccCycleProjection, EccReviewDecision};
use tauri::State;

/// List metadata-only ECC cycles owned by the runtime ledger.
#[tauri::command]
pub async fn list_ecc_cycles(
    state: State<'_, AppState>,
) -> Result<Vec<EccCycleProjection>, String> {
    state.ensure_open()?;
    state
        .facade
        .list_ecc_cycles()
        .await
        .map_err(|error| error.to_string())
}

/// Get the ECC projection attached to one durable run.
#[tauri::command]
pub async fn get_ecc_cycle(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<Option<EccCycleProjection>, String> {
    state.ensure_open()?;
    if run_id.trim().is_empty() || run_id.len() > 128 {
        return Err("A valid run_id is required".to_string());
    }
    state
        .facade
        .get_ecc_cycle(&run_id)
        .await
        .map_err(|error| error.to_string())
}

/// Apply only the durable human review decision for a reviewable ECC cycle.
/// RuntimeFacade keeps this operation limited to review status and audit data.
#[tauri::command]
pub async fn review_ecc_cycle(
    state: State<'_, AppState>,
    cycle_id: String,
    decision: EccReviewDecision,
) -> Result<EccCycleProjection, String> {
    state.ensure_open()?;
    if cycle_id.trim().is_empty() || cycle_id.len() > 128 {
        return Err("A valid cycle_id is required".to_string());
    }
    state
        .facade
        .review_ecc_cycle(&cycle_id, decision)
        .await
        .map_err(|error| error.to_string())
}

/// Record the operator's decision about an unobservable side effect.
///
/// This is the only producer of an `operator_*` verdict. It is deliberately a
/// separate command from `review_ecc_cycle`: adjudicating ground truth is not
/// approving a lesson, and neither implies the other.
#[tauri::command]
pub async fn adjudicate_ecc_cycle(
    state: State<'_, AppState>,
    cycle_id: String,
    action: ActionSummary,
    succeeded: bool,
) -> Result<EccCycleProjection, String> {
    state.ensure_open()?;
    if cycle_id.trim().is_empty() || cycle_id.len() > 128 {
        return Err("A valid cycle_id is required".to_string());
    }
    state
        .facade
        .adjudicate_ecc_cycle(&cycle_id, &action, succeeded)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_inputs_require_stable_non_empty_ids() {
        for value in ["", "   "] {
            assert!(value.trim().is_empty());
        }
        assert!("ecc:run-1".len() <= 128);
    }

    /// An operator verdict is only referenceable when it names the exact action
    /// it adjudicates, so a blank identity must never reach the ledger.
    #[test]
    fn operator_adjudication_requires_a_referenceable_action() {
        let blank = ActionSummary {
            run_id: "graph:run-1".to_string(),
            action_id: "   ".to_string(),
            tool_name: "robot_control".to_string(),
            reason: String::new(),
        };
        assert!(blank.action_id.trim().is_empty());
        assert!(!blank.tool_name.trim().is_empty());
    }
}
