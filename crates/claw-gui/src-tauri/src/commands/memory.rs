//! Durable long-term memory and session inspection commands.

use crate::state::AppState;
use claw_runtime::TokenEstimator;
use serde::Serialize;
use tauri::State;

#[derive(Serialize)]
pub struct SearchResult {
    pub id: String,
    pub content: String,
    pub score: f32,
    pub timestamp: String,
    pub metadata: serde_json::Value,
}

#[derive(Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub message_count: u32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize)]
pub struct MemoryStats {
    pub memory_entries: u32,
    pub total_sessions: u32,
    pub total_messages: u32,
    pub total_tokens: u64,
    pub db_size_mb: f64,
    pub compression_ratio: Option<f64>,
}

#[tauri::command]
pub async fn search_memory(
    state: State<'_, AppState>,
    query: String,
    limit: Option<u32>,
) -> Result<Vec<SearchResult>, String> {
    let query = query.trim();
    if query.is_empty() || query.len() > 4096 {
        return Err("Memory query must contain 1-4096 bytes".to_string());
    }
    let limit = limit.unwrap_or(20).clamp(1, 100) as usize;
    let results = state
        .facade
        .search_memory(query.to_string(), limit)
        .await
        .map_err(|error| format!("Memory search failed: {error}"))?;
    Ok(results
        .into_iter()
        .map(|result| SearchResult {
            id: result.entry.id,
            content: result.entry.content,
            score: result.score,
            timestamp: result.entry.metadata.timestamp.to_rfc3339(),
            metadata: serde_json::json!({
                "source": result.entry.metadata.source,
                "tags": result.entry.metadata.tags,
                "importance": result.entry.metadata.importance,
            }),
        })
        .collect())
}

#[tauri::command]
pub async fn get_sessions(state: State<'_, AppState>) -> Result<Vec<SessionInfo>, String> {
    let sessions = state
        .facade
        .list_sessions()
        .await
        .map_err(|error| format!("Could not list sessions: {error}"))?;
    Ok(sessions
        .into_iter()
        .map(|session| SessionInfo {
            id: session.id,
            title: session.name,
            message_count: u32::try_from(session.message_count).unwrap_or(u32::MAX),
            created_at: session.created_at,
            updated_at: session.updated_at,
        })
        .collect())
}

#[tauri::command]
pub async fn get_stats(state: State<'_, AppState>) -> Result<MemoryStats, String> {
    let sessions = state
        .facade
        .list_sessions()
        .await
        .map_err(|error| format!("Could not inspect sessions: {error}"))?;
    let mut total_messages = 0usize;
    let mut total_tokens = 0usize;
    for summary in &sessions {
        let session = state
            .facade
            .get_session(&summary.id)
            .await
            .map_err(|error| format!("Could not inspect session: {error}"))?
            .ok_or_else(|| format!("Session '{}' disappeared during inspection", summary.id))?;
        total_messages = total_messages.saturating_add(session.messages.len());
        total_tokens =
            total_tokens.saturating_add(TokenEstimator::estimate_messages(&session.messages));
    }
    let memory_count = state
        .facade
        .memory_count()
        .await
        .map_err(|error| format!("Could not count long-term memory: {error}"))?;
    let db_size_mb = std::fs::metadata(state.facade.memory_database_path())
        .map(|metadata| metadata.len() as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);
    Ok(MemoryStats {
        total_sessions: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
        total_messages: u32::try_from(total_messages).unwrap_or(u32::MAX),
        total_tokens: u64::try_from(total_tokens).unwrap_or(u64::MAX),
        db_size_mb,
        // Compression is not a memory-store property. Omit it until a real
        // compression ledger is available instead of reporting a fake ratio.
        memory_entries: u32::try_from(memory_count).unwrap_or(u32::MAX),
        compression_ratio: None,
    })
}
