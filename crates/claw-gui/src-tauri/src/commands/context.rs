//! Context inspection and explicit runtime compression commands.

use crate::state::AppState;
use claw_api::{Role, budget::ContextBudgetSnapshot};
use claw_runtime::TokenEstimator;
use tauri::State;

/// Numeric presentation of one validated prospective request assembly.
#[derive(serde::Serialize)]
struct ContextBudgetProjection {
    #[serde(flatten)]
    snapshot: ContextBudgetSnapshot,
    /// None means fixed request costs already exceed the context window.
    input_budget_tokens: Option<usize>,
}

fn project_budget(snapshot: ContextBudgetSnapshot) -> Result<ContextBudgetProjection, String> {
    snapshot
        .validate()
        .map_err(|error| format!("Invalid runtime context budget: {error}"))?;
    let fixed = [
        snapshot.output_reserve,
        snapshot.headroom,
        snapshot.system_tokens,
        snapshot.tool_schema_tokens,
        snapshot.input_parts_tokens,
    ]
    .into_iter()
    .try_fold(0usize, usize::checked_add)
    .ok_or_else(|| "Runtime context fixed costs overflowed".to_string())?;
    Ok(ContextBudgetProjection {
        input_budget_tokens: snapshot.context_window.checked_sub(fixed),
        snapshot,
    })
}

/// Return persisted-session estimates and one new-lease request preview.
#[tauri::command]
pub async fn get_context(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<serde_json::Value, String> {
    state.ensure_open()?;
    let (session, snapshot) = state
        .facade
        .session_context_preview(&thread_id)
        .await
        .map_err(|error| format!("Could not preview thread context: {error}"))?;
    let budget = project_budget(snapshot)?;
    let messages = session.messages;
    let total_tokens = TokenEstimator::estimate_messages(&messages);
    let message_tokens = messages
        .iter()
        .filter(|message| !matches!(&message.role, Role::Tool | Role::System))
        .map(TokenEstimator::estimate_message)
        .sum::<usize>();
    let tool_tokens = messages
        .iter()
        .filter(|message| message.role == Role::Tool)
        .map(TokenEstimator::estimate_message)
        .sum::<usize>();
    let system_tokens = messages
        .iter()
        .filter(|message| message.role == Role::System)
        .map(TokenEstimator::estimate_message)
        .sum::<usize>();
    let memory_count = state
        .facade
        .memory_count()
        .await
        .map_err(|error| format!("Could not count long-term memory: {error}"))?;
    Ok(serde_json::json!({
        "total_tokens": u32::try_from(total_tokens).unwrap_or(u32::MAX),
        "max_tokens": u32::try_from(snapshot.context_window).unwrap_or(u32::MAX),
        "message_tokens": u32::try_from(message_tokens).unwrap_or(u32::MAX),
        "tool_tokens": u32::try_from(tool_tokens).unwrap_or(u32::MAX),
        "system_tokens": u32::try_from(system_tokens).unwrap_or(u32::MAX),
        "compression_history": serde_json::Value::Null,
        "memory_layers": {
            "short_term_count": u32::try_from(messages.len()).unwrap_or(u32::MAX),
            "long_term_count": u32::try_from(memory_count).unwrap_or(u32::MAX),
            "episodic_count": null,
            "semantic_vectors": null,
        },
        // The runtime exposes no durable compression-policy projection, and
        // the GUI must not invent one. `null` renders as an explicit
        // Unavailable in the client instead of a fabricated `true`/`0.8`.
        "auto_compress": serde_json::Value::Null,
        "compression_threshold": serde_json::Value::Null,
        "budget": budget,
    }))
}

/// Evict real context messages according to the Agent's configured budget.
#[tauri::command]
pub async fn compress_context(
    state: State<'_, AppState>,
    method: Option<String>,
    thread_id: Option<String>,
) -> Result<serde_json::Value, String> {
    let method = method.unwrap_or_else(|| "budget-fit".to_string());
    if !matches!(
        method.as_str(),
        "budget-fit" | "dream-light" | "dream-rem" | "dream-deep" | "summarize"
    ) {
        return Err(format!("Unsupported context compression method '{method}'"));
    }
    let thread_id = thread_id.ok_or_else(|| {
        "A thread_id is required; context compression cannot target an implicit local buffer"
            .to_string()
    })?;
    let compression = state
        .facade
        .compress_session_to_fit(&thread_id)
        .await
        .map_err(|error| format!("Could not compress thread context: {error}"))?;
    let before = compression.before_tokens;
    let after = compression.after_tokens;
    let removed = compression.entries_removed;
    let budget = project_budget(compression.budget)?;

    let ratio = if before == 0 {
        1.0
    } else {
        after as f64 / before as f64
    };
    Ok(serde_json::json!({
        "before": before,
        "after": after,
        "method": method,
        "effective_method": "budget-fit",
        "entries_removed": removed,
        "ratio": ratio,
        "budget": budget,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::budget::ContextBudgetOutcome;

    fn snapshot() -> ContextBudgetSnapshot {
        ContextBudgetSnapshot {
            context_window: 4096,
            output_reserve: 512,
            headroom: 256,
            system_tokens: 64,
            tool_schema_tokens: 128,
            input_parts_tokens: 0,
            conversation_tokens: 420,
            conversation_messages: 3,
            protected_tokens: 100,
            protected_messages: 1,
            selected_tokens: 200,
            selected_messages: 2,
            request_upper_bound: 1160,
            outcome: ContextBudgetOutcome::Fits,
        }
    }

    #[test]
    fn budget_projection_preserves_snapshot_and_checked_allowance() {
        let original = snapshot();
        let projected = project_budget(original).expect("valid snapshot");
        assert_eq!(projected.snapshot, original);
        let json = serde_json::to_value(projected).expect("serialize projection");
        assert_eq!(json["input_budget_tokens"], 3136);
        assert_eq!(json["context_window"], 4096);
        assert_eq!(json["conversation_tokens"], 420);
        assert_eq!(json["selected_tokens"], 200);
        assert_eq!(json["request_upper_bound"], 1160);
        assert_eq!(json["outcome"], "fits");
    }

    #[test]
    fn budget_projection_preserves_refusals_without_saturating_to_success() {
        for (outcome, window, protected, selected, upper_bound, allowance) in [
            (
                ContextBudgetOutcome::FixedInputExceedsWindow,
                900,
                100,
                0,
                960,
                None,
            ),
            (
                ContextBudgetOutcome::ProtectedContextExceedsWindow,
                1000,
                100,
                0,
                1060,
                Some(40),
            ),
            (
                ContextBudgetOutcome::RequestExceedsWindow,
                1000,
                20,
                200,
                1160,
                Some(40),
            ),
        ] {
            let mut value = snapshot();
            value.outcome = outcome;
            value.context_window = window;
            value.protected_tokens = protected;
            value.selected_tokens = selected;
            value.selected_messages = if selected == 0 { 0 } else { 2 };
            value.request_upper_bound = upper_bound;
            let projected = project_budget(value).expect("valid refusal");
            assert_eq!(projected.snapshot, value);
            assert_eq!(projected.input_budget_tokens, allowance);
        }
    }

    #[test]
    fn budget_projection_rejects_inconsistent_and_overflowing_metadata() {
        let mut inconsistent = snapshot();
        inconsistent.request_upper_bound += 1;
        assert!(project_budget(inconsistent).is_err());
        let mut overflow = snapshot();
        overflow.output_reserve = usize::MAX;
        assert!(project_budget(overflow).is_err());
    }
}
