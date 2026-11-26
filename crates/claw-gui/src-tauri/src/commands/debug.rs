//! Debug and diagnostics commands

use crate::state::{AppState, Metrics};
use claw_runtime::{RuntimeDiagnostics, RuntimeProjectionService};
use serde::Serialize;
use tauri::State;

#[derive(Serialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
    pub module: Option<String>,
    pub run_id: Option<String>,
    pub trace_id: Option<String>,
}

#[tauri::command]
pub async fn get_logs(
    state: State<'_, AppState>,
    level: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<LogEntry>, String> {
    state.ensure_open()?;
    let level = level
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if level.as_ref().is_some_and(|value| value.len() > 32) {
        return Err("log level filter is too long".to_string());
    }
    let limit = usize::try_from(limit.unwrap_or(100).clamp(1, 1_000))
        .map_err(|_| "invalid log limit".to_string())?;
    state
        .facade
        .read_logs(level, limit)
        .await
        .map(|entries| {
            entries
                .into_iter()
                .map(|entry| LogEntry {
                    timestamp: entry.timestamp,
                    level: entry.level,
                    message: entry.message,
                    module: Some(entry.target),
                    run_id: entry.run_id,
                    trace_id: entry.trace_id,
                })
                .collect()
        })
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_metrics(state: State<'_, AppState>) -> Result<Metrics, String> {
    let _ = state;
    Err(
        "Structured metrics projection is unavailable until runtime counters are exposed"
            .to_string(),
    )
}

#[tauri::command]
pub async fn get_state_snapshot(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<serde_json::Value, String> {
    state.ensure_open()?;
    let snapshot = state.facade.current_snapshot();
    let session_count = state
        .facade
        .session_count()
        .await
        .map_err(|error| format!("Could not inspect sessions: {error}"))?;
    let message_count = state.messages_for_thread(&thread_id).await?.len();

    Ok(serde_json::json!({
        "config": {
            "model": snapshot.config.agent.model,
            "theme": snapshot.config.tui.theme,
        },
        "session_count": session_count,
        "active_context_message_count": message_count,
        "metrics": serde_json::Value::Null,
        "timestamp": chrono::Utc::now().to_rfc3339(),
        "snapshot_generation": snapshot.generation,
        "snapshot_fingerprint": snapshot.fingerprint,
    }))
}

#[tauri::command]
pub async fn run_diagnostics(
    state: State<'_, AppState>,
    probe_provider: Option<bool>,
) -> Result<RuntimeDiagnostics, String> {
    state.ensure_open()?;
    Ok(
        RuntimeProjectionService::new(std::sync::Arc::clone(&state.facade))
            .diagnostics_with_probe(probe_provider.unwrap_or(false))
            .await,
    )
}
