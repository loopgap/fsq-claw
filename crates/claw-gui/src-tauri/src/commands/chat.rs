//! Chat commands - message sending, streaming, history management

//! Canonical durable chat commands.
//!
//! The GUI starts work through `start_run` / `start_multimodal_run` and
//! consumes the application-lifecycle `runtime-event` bridge. There is
//! deliberately no compatibility path that blocks on a second event
//! consumption loop: a blocking waiter could not distinguish a `Cancelling`
//! notice from the durable `Cancelled` terminal state and would report a run
//! as finished while its agent task was still in flight.

use crate::state::{AppState, ChatMessage};
use claw_api::{ClawError, CommandRequest, ContentPart, Message, Role, RuntimeErrorInfo};
use claw_runtime::RunStartError;
use tauri::State;

const MAX_GUI_MESSAGE_BYTES: usize = 1024 * 1024;

/// Core error information plus the admission outcome of this native invocation.
/// A rejection cannot disprove a durable claim from an earlier lost reply.
#[derive(Debug, serde::Serialize)]
pub struct RunAdmissionError {
    #[serde(flatten)]
    error: RuntimeErrorInfo,
    request_not_admitted: bool,
}

impl RunAdmissionError {
    fn before_runtime(error: ClawError) -> Self {
        Self {
            error: RuntimeErrorInfo::from_error(&error),
            request_not_admitted: true,
        }
    }

    fn from_start(failure: RunStartError) -> Self {
        Self {
            error: failure.error.runtime_error_info(),
            request_not_admitted: failure.request_not_admitted,
        }
    }
}

/// Start the canonical durable run used by the GUI event stream.
#[tauri::command]
pub async fn start_run(
    state: State<'_, AppState>,
    thread_id: String,
    request_id: String,
    content: String,
    agent_id: Option<String>,
) -> Result<String, RunAdmissionError> {
    start_run_inner(&state, thread_id, request_id, content, agent_id, Vec::new()).await
}

/// Start a canonical run with request-scoped multimodal parts. The command is
/// used by the GUI composer and remains a thin RuntimeFacade adapter; input
/// validation, persistence, provider mapping, and event publication stay in
/// the shared runtime boundary.
#[tauri::command]
pub async fn start_multimodal_run(
    state: State<'_, AppState>,
    thread_id: String,
    request_id: String,
    content: String,
    input_parts: Vec<ContentPart>,
    agent_id: Option<String>,
) -> Result<String, RunAdmissionError> {
    start_run_inner(
        &state,
        thread_id,
        request_id,
        content,
        agent_id,
        input_parts,
    )
    .await
}

async fn start_run_inner(
    state: &AppState,
    thread_id: String,
    request_id: String,
    content: String,
    agent_id: Option<String>,
    input_parts: Vec<ContentPart>,
) -> Result<String, RunAdmissionError> {
    state
        .ensure_open()
        .map_err(|error| RunAdmissionError::before_runtime(ClawError::Execution(error)))?;
    validate_thread_id(&thread_id)
        .map_err(|error| RunAdmissionError::before_runtime(ClawError::Config(error)))?;
    validate_request_id(&request_id)
        .map_err(|error| RunAdmissionError::before_runtime(ClawError::Config(error)))?;
    if !content.trim().is_empty() || input_parts.is_empty() {
        validate_content(&content)?;
    }
    let fingerprint = state.facade.current_snapshot().fingerprint.clone();
    let request = CommandRequest {
        skill_invocations: None,
        thread_id,
        request_id,
        user_message: content,
        snapshot_fingerprint: fingerprint,
        agent_id,
        input_parts,
    };
    let accepted = state
        .facade
        .start_with_admission(request)
        .await
        .map_err(RunAdmissionError::from_start)?;
    let run_id = accepted.run_id.clone();
    if accepted.replay {
        let snapshot = state
            .facade
            .get_run_snapshot(&run_id)
            .await
            .map_err(|error| RunAdmissionError::from_start(error.into()))?;
        crate::state::emit_runtime_snapshot(&state.app, snapshot);
    }
    Ok(run_id)
}

/// Cancel the original durable run instead of aborting a presentation task.
#[tauri::command]
pub async fn cancel_run(
    state: State<'_, AppState>,
    run_id: String,
    reason: Option<String>,
    request_id: Option<String>,
) -> Result<(), String> {
    if let Some(request_id) = request_id {
        validate_request_id(&request_id)?;
        let snapshot = state
            .facade
            .get_run_snapshot(&run_id)
            .await
            .map_err(|error| error.to_string())?;
        if snapshot.request_id != request_id {
            return Err("request_id does not match the durable run".to_string());
        }
    }
    state
        .facade
        .cancel(&run_id, reason.as_deref().unwrap_or("cancelled by user"))
        .await
        .map_err(|error| error.to_string())
}

/// Resume the original durable run after the Run Center has collected an
/// explicit operator decision. This never creates a second provider request.
#[tauri::command]
pub async fn resume_run(
    state: State<'_, AppState>,
    run_id: String,
    request_id: String,
    approved: bool,
) -> Result<String, String> {
    state.ensure_open()?;
    validate_request_id(&request_id)?;
    let snapshot = state
        .facade
        .get_run_snapshot(&run_id)
        .await
        .map_err(|error| error.to_string())?;
    if snapshot.request_id != request_id {
        return Err("request_id does not match the durable run".to_string());
    }
    let accepted = state
        .facade
        .resume(&run_id, approved)
        .await
        .map_err(|error| error.to_string())?;
    if accepted.replay {
        let snapshot = state
            .facade
            .get_run_snapshot(&run_id)
            .await
            .map_err(|error| error.to_string())?;
        crate::state::emit_runtime_snapshot(&state.app, snapshot);
    }
    Ok(run_id)
}

#[tauri::command]
pub async fn get_latest_run_snapshot(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<Option<claw_api::RunSnapshot>, RuntimeErrorInfo> {
    state
        .ensure_open()
        .map_err(|error| RuntimeErrorInfo::from_error(&ClawError::Execution(error)))?;
    validate_thread_id(&thread_id)
        .map_err(|error| RuntimeErrorInfo::from_error(&ClawError::Config(error)))?;
    state
        .facade
        .get_latest_run_snapshot(&thread_id)
        .await
        .map_err(|error| error.runtime_error_info())
}

/// Project original input only; the user explicitly edits and submits a new request.
#[tauri::command]
pub async fn get_failed_run_input(
    state: State<'_, AppState>,
    thread_id: String,
    run_id: String,
) -> Result<claw_api::RunInput, RuntimeErrorInfo> {
    state
        .ensure_open()
        .map_err(|error| RuntimeErrorInfo::from_error(&ClawError::Execution(error)))?;
    validate_thread_id(&thread_id)
        .map_err(|error| RuntimeErrorInfo::from_error(&ClawError::Config(error)))?;
    state
        .facade
        .get_failed_run_input(&thread_id, &run_id)
        .await
        .map_err(|error| error.runtime_error_info())
}

#[tauri::command]
pub async fn get_run_snapshot(
    state: State<'_, AppState>,
    run_id: String,
) -> Result<claw_api::RunSnapshot, String> {
    state
        .facade
        .get_run_snapshot(&run_id)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_runtime_lifecycle(
    state: State<'_, AppState>,
) -> Result<claw_api::RuntimeLifecycleSnapshot, String> {
    state
        .facade
        .try_lifecycle()
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn acknowledge_run(
    state: State<'_, AppState>,
    run_id: String,
    request_id: Option<String>,
) -> Result<(), String> {
    if let Some(request_id) = request_id {
        validate_request_id(&request_id)?;
        let snapshot = state
            .facade
            .get_run_snapshot(&run_id)
            .await
            .map_err(|error| error.to_string())?;
        if snapshot.request_id != request_id {
            return Err("request_id does not match the durable run".to_string());
        }
    }
    state
        .facade
        .acknowledge(&run_id)
        .await
        .map_err(|error| error.to_string())
}

/// Get chat history
#[tauri::command]
pub async fn get_history(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<Vec<ChatMessage>, String> {
    validate_thread_id(&thread_id)?;
    let session = state
        .facade
        .get_session(&thread_id)
        .await
        .map_err(|error| format!("Could not load thread: {error}"))?
        .ok_or_else(|| format!("Thread '{thread_id}' was not found"))?;
    Ok(session
        .messages
        .iter()
        .map(|message| to_chat_message(message, &thread_id, None))
        .collect())
}

/// Clear chat history
#[tauri::command]
pub async fn clear_history(state: State<'_, AppState>, thread_id: String) -> Result<(), String> {
    validate_thread_id(&thread_id)?;
    state
        .facade
        .save_session_messages(&thread_id, &[])
        .await
        .map_err(|error| format!("Could not clear thread: {error}"))?;
    tracing::info!("Cleared durable history for thread {thread_id}");
    Ok(())
}

fn validate_content(content: &str) -> Result<(), RunAdmissionError> {
    if content.trim().is_empty() {
        return Err(RunAdmissionError::before_runtime(ClawError::Config(
            "Message cannot be empty".to_string(),
        )));
    }
    if content.len() > MAX_GUI_MESSAGE_BYTES {
        return Err(RunAdmissionError::before_runtime(ClawError::ResourceLimit(
            format!(
                "Message is too large ({} bytes; maximum {MAX_GUI_MESSAGE_BYTES} bytes)",
                content.len()
            ),
        )));
    }
    Ok(())
}

fn validate_thread_id(thread_id: &str) -> Result<(), String> {
    if thread_id.trim().is_empty() || thread_id.len() > 128 {
        return Err("A valid thread_id is required".to_string());
    }
    Ok(())
}

fn validate_request_id(request_id: &str) -> Result<(), String> {
    if request_id.trim().is_empty() || request_id.len() > 128 {
        return Err("A valid request_id is required".to_string());
    }
    Ok(())
}

pub(crate) fn to_chat_message(
    message: &Message,
    thread_id: &str,
    timestamp: Option<String>,
) -> ChatMessage {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "system",
        Role::Tool => "tool",
    };
    ChatMessage {
        id: uuid::Uuid::new_v4().to_string(),
        role: role.to_string(),
        content: message.content.text_projection().into_owned(),
        timestamp,
        tool_calls: message
            .tool_calls
            .as_ref()
            .and_then(|calls| serde_json::to_value(calls).ok())
            .and_then(|value| value.as_array().cloned()),
        usage: None,
        thread_id: Some(thread_id.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_content_has_a_structured_pre_admission_error() {
        for content in [
            "x".repeat(MAX_GUI_MESSAGE_BYTES + 1),
            "中".repeat(MAX_GUI_MESSAGE_BYTES / 3 + 1),
        ] {
            let error = validate_content(&content).unwrap_err();
            let value = serde_json::to_value(error).unwrap();
            assert_eq!(value["code"], "resource_limit");
            assert_eq!(value["request_not_admitted"], true);
            assert_eq!(value["retryable"], false);
        }
        assert!(validate_content(&"x".repeat(MAX_GUI_MESSAGE_BYTES)).is_ok());
    }

    #[test]
    fn runtime_admission_outcome_is_preserved() {
        for request_not_admitted in [true, false] {
            let failure = RunStartError {
                error: claw_runtime::RuntimeFacadeError::Busy {
                    scope: "original".into(),
                    limit: 1,
                    active: 1,
                },
                request_not_admitted,
            };
            let value = serde_json::to_value(RunAdmissionError::from_start(failure)).unwrap();
            assert_eq!(value["code"], "busy");
            assert_eq!(value["retryable"], true);
            assert_eq!(value["request_not_admitted"], request_not_admitted);
        }
    }
}
