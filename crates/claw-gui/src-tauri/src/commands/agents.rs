//! GUI Agent projection backed by the shared runtime registry.

use crate::state::{AgentState, AgentStatus, AppState};
use claw_runtime::{AgentInfo, RuntimeAgentStatus};
use serde::Deserialize;
use std::collections::HashMap;
use tauri::State;

#[derive(Debug, Deserialize)]
pub struct AgentCreateRequest {
    pub id: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
}

#[tauri::command]
pub async fn list_agents(state: State<'_, AppState>) -> Result<Vec<AgentState>, String> {
    let agents = state
        .facade
        .try_list_agents()
        .await
        .map_err(|error| error.to_string())?;
    Ok(agents.into_iter().map(agent_projection).collect())
}

#[tauri::command]
pub async fn get_agent(state: State<'_, AppState>, agent_id: String) -> Result<AgentState, String> {
    state
        .facade
        .try_list_agents()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|agent| agent.id == agent_id)
        .map(agent_projection)
        .ok_or_else(|| format!("Agent '{agent_id}' was not found"))
}

#[tauri::command]
pub async fn get_agent_tree(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<Vec<AgentState>, String> {
    Ok(vec![get_agent(state, agent_id).await?])
}

#[tauri::command]
pub async fn create_agent(
    state: State<'_, AppState>,
    request: AgentCreateRequest,
) -> Result<AgentState, String> {
    let agent = state
        .facade
        .create_agent(request.id, request.name, request.model)
        .await
        .map_err(|error| error.to_string())?;
    Ok(agent_projection(agent))
}

#[tauri::command]
pub async fn update_agent_status(
    state: State<'_, AppState>,
    agent_id: String,
    status: String,
) -> Result<AgentState, String> {
    match status.trim().to_ascii_lowercase().as_str() {
        "running" | "resume" | "resumed" => state
            .facade
            .resume_agent(&agent_id)
            .await
            .map_err(|error| error.to_string())?,
        "paused" | "pause" => state
            .facade
            .pause_agent(&agent_id)
            .await
            .map_err(|error| error.to_string())?,
        "archived" | "archive" => state
            .facade
            .archive_agent(&agent_id)
            .await
            .map_err(|error| error.to_string())?,
        other => return Err(format!("unsupported agent lifecycle status '{other}'")),
    }
    get_agent(state, agent_id).await
}

#[tauri::command]
pub async fn delete_agent(state: State<'_, AppState>, agent_id: String) -> Result<(), String> {
    state
        .facade
        .archive_agent(&agent_id)
        .await
        .map_err(|error| error.to_string())
}

fn agent_projection(agent: AgentInfo) -> AgentState {
    let status = match agent.status {
        RuntimeAgentStatus::Running => AgentStatus::Running,
        RuntimeAgentStatus::Paused => AgentStatus::Paused,
        RuntimeAgentStatus::Archived => AgentStatus::Archived,
    };
    AgentState {
        id: agent.id,
        name: agent.name,
        status,
        model: agent.model,
        current_task: if agent.active_runs == 0 {
            String::new()
        } else {
            format!("{} active run(s)", agent.active_runs)
        },
        steps_completed: 0,
        context_tokens: 0,
        max_context_tokens: 0,
        tools_used: HashMap::new(),
        metrics_available: false,
        created_at: agent.created_at,
        last_active: agent.last_active,
        parent_id: None,
        child_ids: Vec::new(),
    }
}
