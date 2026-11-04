//! Runtime process and task inspection.
//!
//! The GUI is a read-only projection of RuntimeFacade's in-memory controls and
//! durable active requests. It must not manufacture scheduler records locally.

use crate::state::{AppState, TaskInfo};
use tauri::State;

#[tauri::command]
pub async fn list_tasks(state: State<'_, AppState>) -> Result<Vec<TaskInfo>, String> {
    let now = chrono::Utc::now();
    Ok(state
        .facade
        .try_list_run_snapshots()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        // `CompletedPendingAck` is terminal too: it stays in the ACK
        // operation projection, but must not be reported as an active task.
        .filter(|snapshot| !snapshot.state.is_terminal())
        .map(|snapshot| {
            let duration_ms = elapsed_ms(snapshot.started_at.as_deref(), now);
            let status = serde_json::to_value(snapshot.state)
                .ok()
                .and_then(|value| value.as_str().map(ToString::to_string))
                .unwrap_or_else(|| "unknown".to_string());
            TaskInfo {
                id: snapshot.run_id,
                task_type: "agent_run".to_string(),
                status,
                duration_ms,
                agent_id: Some(snapshot.agent_id),
                description: format!("Agent run {}", snapshot.request_id),
            }
        })
        .collect())
}

/// Elapsed wall time since `started_at`, or `None` when the runtime supplied no
/// start time, the timestamp is unparsable, or the span is negative. A negative
/// span means the clock or the stored value is wrong, which is not the same
/// thing as "took no time", so it must not collapse to `Some(0)`.
fn elapsed_ms(started_at: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    started_at
        .and_then(|started| chrono::DateTime::parse_from_rfc3339(started).ok())
        .and_then(|started| {
            u64::try_from((now - started.with_timezone(&chrono::Utc)).num_milliseconds()).ok()
        })
}

// Scheduler capacity/outstanding diagnostics are served by
// `get_system_health`, which the GUI already calls. A separate scheduler
// command duplicated that payload while hardcoding an empty queue, so the
// projection had two disagreeing sources.

#[tauri::command]
pub async fn get_system_health(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let lifecycle = state
        .facade
        .try_lifecycle()
        .await
        .map_err(|error| error.to_string())?;
    let agents = state
        .facade
        .try_list_agents()
        .await
        .map_err(|error| error.to_string())?;
    let (capacity, used, available, rejected_total) = state.facade.run_capacity();
    let outstanding_capacity = state.facade.outstanding_capacity();
    let outstanding_used = state
        .facade
        .services()
        .session_manager()
        .count_outstanding_requests("runtime")
        .await
        .map_err(|error| error.to_string())?;
    let robot = state.facade.services().robot_diagnostics().await;
    Ok(serde_json::json!({
        "agents": {
            "total": agents.len(),
            "running": agents.iter().filter(|agent| agent.status == claw_runtime::RuntimeAgentStatus::Running).count()
        },
        "scheduler": {
            "capacity": capacity,
            "used": used,
            "available": available,
            "rejected_total": rejected_total,
            "outstanding_capacity": outstanding_capacity,
            "outstanding_used": outstanding_used,
            "outstanding_available": outstanding_capacity.saturating_sub(outstanding_used),
            "token_resync_count": state.facade.token_resync_count(),
            "retention_deleted_count": state.facade.retention_deleted_count(),
            "closed": lifecycle.phase != claw_api::LifecyclePhase::Running,
            "phase": lifecycle.phase,
        },
        // The runtime does not expose a context or metrics projection here.
        // Report explicit `null` so the GUI renders Unavailable instead of
        // synthesizing numbers it cannot source.
        "context": serde_json::Value::Null,
        "metrics": serde_json::Value::Null,
        "robot": robot,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(rfc3339: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(rfc3339)
            .expect("fixture timestamp parses")
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn elapsed_ms_is_none_when_no_duration_can_be_sourced() {
        let now = at("2026-01-01T00:00:00Z");

        assert_eq!(elapsed_ms(None, now), None, "missing start time");
        assert_eq!(
            elapsed_ms(Some("not-a-timestamp"), now),
            None,
            "unparsable start time"
        );
        assert_eq!(
            elapsed_ms(Some("2026-01-01T00:00:05Z"), now),
            None,
            "start time in the future must not become 0"
        );
    }

    #[test]
    fn elapsed_ms_keeps_a_measured_zero_distinct_from_no_measurement() {
        let now = at("2026-01-01T00:00:00Z");

        assert_eq!(elapsed_ms(Some("2026-01-01T00:00:00Z"), now), Some(0));
        assert_eq!(elapsed_ms(Some("2025-12-31T23:59:59.500Z"), now), Some(500));
    }
}
