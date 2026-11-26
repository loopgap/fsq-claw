//! Durable thread/conversation commands.

use crate::commands::chat::to_chat_message;
use crate::state::{AppState, Thread};
use tauri::State;

/// Create a new durable conversation thread.
#[tauri::command]
pub async fn create_thread(
    state: State<'_, AppState>,
    title: String,
    agent_id: Option<String>,
) -> Result<Thread, String> {
    let title = title.trim();
    if title.is_empty() || title.len() > 256 {
        return Err("Thread title must contain 1-256 bytes".to_string());
    }
    if let Some(agent_id) = agent_id.as_deref() {
        state
            .facade
            .try_list_agents()
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|agent| agent.id == agent_id && !agent.archived)
            .ok_or_else(|| format!("Agent '{agent_id}' is unavailable"))?;
    }
    let session = state
        .facade
        .create_session(title)
        .await
        .map_err(|error| format!("Could not create thread: {error}"))?;
    if let Some(agent_id) = agent_id.as_deref() {
        state
            .facade
            .set_session_agent(&session.id, Some(agent_id))
            .await
            .map_err(|error| format!("Could not bind agent to thread: {error}"))?;
    }
    let session = state
        .facade
        .get_session(&session.id)
        .await
        .map_err(|error| format!("Could not reload thread: {error}"))?
        .ok_or_else(|| "Created thread disappeared".to_string())?;
    Ok(to_thread(ThreadProjection {
        id: session.id,
        title: session.name,
        created_at: session.created_at,
        updated_at: session.updated_at,
        message_count: session.messages.len(),
        pinned: session.pinned,
        tags: session.tags,
        agent_id: session.agent_id,
    }))
}

/// List non-archived durable threads.
#[tauri::command]
pub async fn list_threads(state: State<'_, AppState>) -> Result<Vec<Thread>, String> {
    let summaries = state
        .facade
        .list_sessions()
        .await
        .map_err(|error| format!("Could not list threads: {error}"))?;
    Ok(summaries
        .into_iter()
        .map(|summary| {
            to_thread(ThreadProjection {
                id: summary.id,
                title: summary.name,
                created_at: summary.created_at,
                updated_at: summary.updated_at,
                message_count: summary.message_count,
                pinned: summary.pinned,
                tags: summary.tags,
                agent_id: summary.agent_id,
            })
        })
        .collect())
}

/// Get messages for a durable thread.
#[tauri::command]
pub async fn get_thread_messages(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<Vec<crate::state::ChatMessage>, String> {
    let session = state
        .facade
        .get_session(&thread_id)
        .await
        .map_err(|error| format!("Could not load thread: {error}"))?
        .ok_or_else(|| format!("Thread '{thread_id}' not found"))?;
    if session.archived {
        return Err(format!("Thread '{thread_id}' is archived"));
    }
    Ok(session
        .messages
        .iter()
        .map(|message| to_chat_message(message, &thread_id, None))
        .collect())
}

/// Toggle the durable pinned flag.
#[tauri::command]
pub async fn toggle_thread_pin(
    state: State<'_, AppState>,
    thread_id: String,
) -> Result<Thread, String> {
    state
        .facade
        .toggle_session_pin(&thread_id)
        .await
        .map_err(|error| format!("Could not update thread: {error}"))?;
    // Project from the reloaded session, like create_thread and list_threads do.
    // The value toggle_session_pin returns is the outcome of the flip, not the
    // durable state itself; reading the record back keeps one source of truth.
    let session = state
        .facade
        .get_session(&thread_id)
        .await
        .map_err(|error| format!("Could not reload thread: {error}"))?
        .ok_or_else(|| format!("Thread '{thread_id}' not found"))?;
    Ok(to_thread(ThreadProjection {
        id: session.id,
        title: session.name,
        created_at: session.created_at,
        updated_at: session.updated_at,
        message_count: session.messages.len(),
        pinned: session.pinned,
        tags: session.tags,
        agent_id: session.agent_id,
    }))
}

/// Add a durable tag to a thread.
#[tauri::command]
pub async fn tag_thread(
    state: State<'_, AppState>,
    thread_id: String,
    tag: String,
) -> Result<(), String> {
    state
        .facade
        .add_session_tag(&thread_id, &tag)
        .await
        .map(|_| ())
        .map_err(|error| format!("Could not tag thread: {error}"))
}

/// Archive a thread and retain its durable messages for recovery.
#[tauri::command]
pub async fn delete_thread(state: State<'_, AppState>, thread_id: String) -> Result<(), String> {
    state
        .facade
        .archive_session(&thread_id)
        .await
        .map_err(|error| format!("Could not archive thread: {error}"))
}

struct ThreadProjection {
    id: String,
    title: String,
    created_at: String,
    updated_at: String,
    message_count: usize,
    pinned: bool,
    tags: Vec<String>,
    agent_id: Option<String>,
}

fn to_thread(projection: ThreadProjection) -> Thread {
    Thread {
        id: projection.id,
        title: projection.title,
        agent_id: projection.agent_id,
        message_count: u32::try_from(projection.message_count).unwrap_or(u32::MAX),
        created_at: projection.created_at,
        last_message_at: projection.updated_at,
        pinned: projection.pinned,
        tags: projection.tags,
    }
}

#[cfg(test)]
mod tests {
    use super::super::chat::to_chat_message;
    use claw_api::{FunctionCall, Message, Role, ToolCall};
    use serde_json::json;

    #[test]
    fn history_messages_serialize_the_rust_wire_shape_and_keep_tool_content() {
        let messages = [
            Message {
                role: Role::Assistant,
                content: "Searching now".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call-search-1".to_string(),
                    function: FunctionCall {
                        name: "search".to_string(),
                        arguments: "{\"query\":\"weather\"}".to_string(),
                    },
                }]),
            },
            Message {
                role: Role::Tool,
                content: "Found three results".to_string().into(),
                name: Some("search".to_string()),
                tool_call_id: Some("call-search-1".to_string()),
                tool_calls: None,
            },
        ];
        let serialized = messages.map(|message| {
            serde_json::to_value(to_chat_message(&message, "thread-history", None))
                .expect("history message should serialize")
        });

        let assistant = &serialized[0];
        let id = assistant["id"]
            .as_str()
            .expect("history message id should serialize as a string");
        assert!(uuid::Uuid::parse_str(id).is_ok());
        assert_eq!(assistant["timestamp"], json!(null));
        assert_eq!(assistant["thread_id"], json!("thread-history"));
        assert!(assistant.get("threadId").is_none());
        assert_eq!(
            assistant["tool_calls"],
            json!([{
                "id": "call-search-1",
                "function": {
                    "name": "search",
                    "arguments": "{\"query\":\"weather\"}"
                }
            }]),
        );

        assert_eq!(serialized[1]["role"], json!("tool"));
        assert_eq!(serialized[1]["content"], json!("Found three results"));
        assert_eq!(serialized[1]["tool_calls"], json!(null));
    }
}
