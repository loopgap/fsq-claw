//! Context inspection and explicit runtime compression commands.

use crate::state::AppState;
use claw_api::Role;
use claw_runtime::TokenEstimator;
use tauri::State;

/// Return token counts derived from the active runtime agent context.
/// Return token counts for an explicit durable thread.
#[tauri::command]
pub async fn get_context(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<serde_json::Value, String> {
    let messages = state.messages_for_thread(&thread_id).await?;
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
    let max_tokens = state
        .facade
        .controller()
        .current()
        .agent_config
        .max_context_tokens;
    Ok(serde_json::json!({
        "total_tokens": u32::try_from(total_tokens).unwrap_or(u32::MAX),
        "max_tokens": u32::try_from(max_tokens).unwrap_or(u32::MAX),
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

    let ratio = if before == 0 {
        1.0
    } else {
        after as f64 / before as f64
    };
    Ok(serde_json::json!({
        "before": before,
        "after": after,
        "method": method,
        "entries_removed": removed,
        "ratio": ratio,
    }))
}
