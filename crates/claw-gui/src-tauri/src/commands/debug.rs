//! Debug and diagnostics commands

use crate::state::{AppState, Metrics};
use claw_runtime::{RuntimeLogStatus, RuntimeRecoveryStatus};
use serde::Serialize;
use tauri::State;

#[derive(Serialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
    pub module: Option<String>,
}

#[derive(Serialize)]
pub struct DiagnosticsReport {
    pub status: String,
    pub provider_connected: bool,
    pub memory_connected: bool,
    pub config_loaded: bool,
    pub uptime_seconds: u64,
    pub metrics: Option<Metrics>,
    pub log_status: RuntimeLogStatus,
    pub recovery: Option<RuntimeRecoveryStatus>,
    pub issues: Vec<String>,
}

#[tauri::command]
pub async fn get_logs(
    state: State<'_, AppState>,
    level: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<LogEntry>, String> {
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
    }))
}

#[tauri::command]
pub async fn run_diagnostics(state: State<'_, AppState>) -> Result<DiagnosticsReport, String> {
    let provider_connected = state.facade.provider_available().await;
    let memory_connected = state.facade.memory_count().await.is_ok();

    let mut issues = Vec::new();
    if !provider_connected {
        issues.push("No LLM provider configured".to_string());
    }
    if !memory_connected {
        issues.push("Memory system not initialized".to_string());
    }
    let recovery = match state.facade.recovery_status() {
        Ok(status) => {
            if !status.checkpoint.latest_verified {
                issues.push("No verified graph checkpoint backup is available".to_string());
            }
            if !status.memory.latest_verified {
                issues.push("No verified long-term memory backup is available".to_string());
            }
            Some(status)
        }
        Err(error) => {
            issues.push(format!("Recovery projection unavailable: {error}"));
            None
        }
    };
    let log_status = state.facade.log_status();
    if log_status.dropped_records > 0 {
        issues.push(format!(
            "{} diagnostic log records were dropped because the bounded queue was full",
            log_status.dropped_records
        ));
    }
    if log_status.last_error.is_some() {
        issues.push("Diagnostic log writer reported an error".to_string());
    }
    issues.push("Runtime metrics projection is unavailable".to_string());

    Ok(DiagnosticsReport {
        status: if issues.is_empty() {
            "healthy".to_string()
        } else {
            "warning".to_string()
        },
        provider_connected,
        memory_connected,
        config_loaded: true,
        uptime_seconds: state.facade.uptime_seconds(),
        metrics: None,
        log_status,
        recovery,
        issues,
    })
}
