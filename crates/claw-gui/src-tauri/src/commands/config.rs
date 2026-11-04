//! Configuration commands

use crate::state::AppState;
use serde::{Deserialize, Serialize};
use tauri::State;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCapabilityState {
    Supported,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapabilityLimitation {
    pub capability: String,
    pub state: ProviderCapabilityState,
    pub reason: String,
}

/// Runtime-owned provider projection for settings, diagnostics and model UI.
/// It contains capability data only; provider/client handles never cross the
/// Tauri boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderProjection {
    pub provider_name: String,
    pub model: String,
    pub generation: u64,
    pub snapshot_fingerprint: String,
    pub available: bool,
    pub capabilities: claw_api::ProviderCapabilities,
    pub limitations: Vec<ProviderCapabilityLimitation>,
}

fn build_provider_projection(
    provider_name: String,
    model: String,
    generation: u64,
    snapshot_fingerprint: String,
    available: bool,
    capabilities: claw_api::ProviderCapabilities,
) -> ProviderProjection {
    let mut limitations = Vec::new();
    if !available {
        limitations.push(ProviderCapabilityLimitation {
            capability: "provider".to_string(),
            state: ProviderCapabilityState::Unavailable,
            reason: "The configured provider is not currently available".to_string(),
        });
    }
    let capability_reasons = [
        (
            "tools",
            capabilities.tools,
            "Tool calls are not advertised by this provider",
        ),
        (
            "streaming_tool_calls",
            capabilities.streaming_tool_calls,
            "Streaming tool calls are unavailable; durable non-streaming execution is required",
        ),
        (
            "model_discovery",
            capabilities.model_discovery,
            "The provider does not expose live model discovery",
        ),
        (
            "structured_output",
            capabilities.structured_output,
            "Structured output is not supported by this provider",
        ),
        (
            "multimodal_input",
            capabilities.multimodal_input,
            "Multimodal input is not supported by this provider",
        ),
    ];
    limitations.extend(
        capability_reasons
            .into_iter()
            .filter(|(_, supported, _)| !supported)
            .map(|(capability, _, reason)| ProviderCapabilityLimitation {
                capability: capability.to_string(),
                state: ProviderCapabilityState::Unavailable,
                reason: reason.to_string(),
            }),
    );
    ProviderProjection {
        provider_name,
        model,
        generation,
        snapshot_fingerprint,
        available,
        capabilities,
        limitations,
    }
}

#[derive(Serialize, Deserialize)]
pub struct GuiConfig {
    pub theme: String,
    pub font_size: u32,
    pub sidebar_width: u32,
    pub show_timestamps: bool,
    pub compact_mode: bool,
    pub streaming: bool,
    pub model: String,
    pub workspace_root: String,
    pub managed_workspaces: Vec<String>,
}

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> Result<GuiConfig, String> {
    let snapshot = state.facade.current_snapshot();
    let config = snapshot.config.as_ref();
    Ok(GuiConfig {
        theme: config.tui.theme.clone(),
        font_size: u32::from(config.gui.font_size),
        sidebar_width: u32::from(config.gui.sidebar_width),
        show_timestamps: config.tui.show_timestamps,
        compact_mode: config.tui.compact_mode,
        streaming: config.agent.stream,
        model: config.agent.model.clone(),
        workspace_root: config.workspace.root.to_string_lossy().to_string(),
        managed_workspaces: config
            .workspace
            .managed_roots
            .iter()
            .map(|root| root.to_string_lossy().to_string())
            .collect(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceProjection {
    pub active_root: String,
    pub managed_roots: Vec<String>,
}

fn canonical_workspace_root(root: &str) -> Result<String, String> {
    let path = std::path::Path::new(root)
        .canonicalize()
        .map_err(|error| format!("Workspace is not accessible: {error}"))?;
    if !path.is_dir() {
        return Err("Workspace path must be a directory".to_string());
    }
    Ok(path.to_string_lossy().to_string())
}

fn workspace_roots(config: &claw_config::Config) -> Vec<String> {
    let mut roots = config
        .workspace
        .managed_roots
        .iter()
        .filter_map(|root| canonical_workspace_root(&root.to_string_lossy()).ok())
        .collect::<Vec<_>>();
    if let Ok(active) = canonical_workspace_root(&config.workspace.root.to_string_lossy())
        && !roots.iter().any(|root| root == &active)
    {
        roots.insert(0, active);
    }
    roots
}

fn remove_workspace_root(
    roots: &[String],
    candidate: &str,
    active: &str,
) -> Result<Vec<String>, String> {
    if candidate == active {
        return Err(
            "The active workspace cannot be removed; activate another workspace first".to_string(),
        );
    }
    if !roots.iter().any(|root| root == candidate) {
        return Err("Workspace root must be one of the managed workspaces".to_string());
    }
    Ok(roots
        .iter()
        .filter(|root| root.as_str() != candidate)
        .cloned()
        .collect())
}

#[tauri::command]
pub async fn get_workspace_projection(
    state: State<'_, AppState>,
) -> Result<WorkspaceProjection, String> {
    state.ensure_open()?;
    let config = state.facade.current_snapshot().config.clone();
    let active_root = canonical_workspace_root(&config.workspace.root.to_string_lossy())?;
    let managed_roots = workspace_roots(&config);
    Ok(WorkspaceProjection {
        active_root,
        managed_roots,
    })
}

#[tauri::command]
pub async fn add_workspace(
    state: State<'_, AppState>,
    root: String,
) -> Result<WorkspaceProjection, String> {
    state.ensure_open()?;
    let candidate = canonical_workspace_root(&root)?;
    let config = state.facade.current_snapshot().config.clone();
    let mut roots = workspace_roots(&config);
    if !roots.iter().any(|current| current == &candidate) {
        roots.push(candidate);
    }
    state
        .facade
        .update_config(claw_config::ConfigPatch {
            workspace: Some(claw_config::WorkspaceConfigPatch {
                managed_roots: Some(roots.iter().map(std::path::PathBuf::from).collect()),
                root: None,
            }),
            ..Default::default()
        })
        .await
        .map_err(|error| format!("Could not save workspace list: {error}"))?;
    get_workspace_projection(state).await
}

#[tauri::command]
pub async fn activate_workspace(
    state: State<'_, AppState>,
    root: String,
) -> Result<WorkspaceProjection, String> {
    state.ensure_open()?;
    let candidate = canonical_workspace_root(&root)?;
    let config = state.facade.current_snapshot().config.clone();
    let mut roots = workspace_roots(&config);
    if !roots.iter().any(|current| current == &candidate) {
        roots.push(candidate.clone());
    }
    state
        .facade
        .update_config(claw_config::ConfigPatch {
            workspace: Some(claw_config::WorkspaceConfigPatch {
                root: Some(std::path::PathBuf::from(&candidate)),
                managed_roots: Some(roots.iter().map(std::path::PathBuf::from).collect()),
            }),
            ..Default::default()
        })
        .await
        .map_err(|error| format!("Could not activate workspace: {error}"))?;
    get_workspace_projection(state).await
}

#[tauri::command]
pub async fn remove_workspace(
    state: State<'_, AppState>,
    root: String,
) -> Result<WorkspaceProjection, String> {
    state.ensure_open()?;
    let candidate = canonical_workspace_root(&root)?;
    let config = state.facade.current_snapshot().config.clone();
    let active = canonical_workspace_root(&config.workspace.root.to_string_lossy())?;
    let roots = remove_workspace_root(&workspace_roots(&config), &candidate, &active)?;
    state
        .facade
        .update_config(claw_config::ConfigPatch {
            workspace: Some(claw_config::WorkspaceConfigPatch {
                managed_roots: Some(roots.iter().map(std::path::PathBuf::from).collect()),
                root: None,
            }),
            ..Default::default()
        })
        .await
        .map_err(|error| format!("Could not remove workspace from the list: {error}"))?;
    get_workspace_projection(state).await
}

#[tauri::command]
pub async fn update_config(
    state: State<'_, AppState>,
    patch: claw_config::ConfigPatch,
) -> Result<claw_api::ConfigUpdateResult, String> {
    state.ensure_open()?;
    let result = state
        .facade
        .update_config(patch)
        .await
        .map_err(|error| format!("Could not activate configuration: {error}"))?;
    Ok(result)
}

#[tauri::command]
pub async fn get_models(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    state.ensure_open()?;
    state
        .facade
        .available_models()
        .await
        .map_err(|e| format!("Error: {e}"))
}

/// Return provider capabilities from the active immutable runtime snapshot.
/// This is intentionally separate from `get_models`: model discovery may be
/// unavailable even when the configured provider can execute requests.
#[tauri::command]
pub async fn get_provider_projection(
    state: State<'_, AppState>,
) -> Result<ProviderProjection, String> {
    state.ensure_open()?;
    let snapshot = state.facade.current_snapshot();
    let capabilities = state.facade.current_provider_capabilities();
    let available = state.facade.provider_available().await;
    Ok(build_provider_projection(
        state.facade.current_provider_name(),
        state.facade.current_model(),
        snapshot.generation,
        snapshot.fingerprint.clone(),
        available,
        capabilities,
    ))
}

// Model changes are proposed through the governance chain
// (`propose_model_change` -> `review_governance_change`). The desktop selector
// only proposes, so it cannot change the active model on its own.
//
// The chain currently STOPS at `Approved`. `apply_model_change` is registered as
// a Tauri command but no host invokes it, and the durable proposal stores only
// fingerprints, never the candidate model, so `apply_approved_model_change`
// cannot be reached even if the command were wired up: it needs the candidate
// that the proposer held. Wiring the command is therefore not sufficient to
// close this; the candidate has to be persisted or re-supplied first.
// Note the chain enforces ordering, not reviewer independence:
// `review_governance_change` does not require the reviewer to differ from the
// requester, so a ledger entry records that a decision was recorded, not that
// two distinct parties made it.
// This direct patch command had no frontend caller and is intentionally absent.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_projection_reports_explicit_unavailable_capabilities() {
        let projection = build_provider_projection(
            "anthropic".to_string(),
            "claude-test".to_string(),
            3,
            "sha256:test".to_string(),
            true,
            claw_api::ProviderCapabilities::anthropic_messages(),
        );

        assert_eq!(projection.provider_name, "anthropic");
        assert_eq!(projection.generation, 3);
        assert!(projection.available);
        assert!(
            projection
                .limitations
                .iter()
                .any(|item| item.capability == "streaming_tool_calls")
        );
        assert!(
            projection
                .limitations
                .iter()
                .any(|item| item.capability == "structured_output")
        );
    }

    #[test]
    fn unavailable_provider_is_not_represented_as_empty_capabilities() {
        let projection = build_provider_projection(
            "custom".to_string(),
            "model".to_string(),
            1,
            "sha256:test".to_string(),
            false,
            claw_api::ProviderCapabilities::text_only(),
        );

        assert!(!projection.available);
        assert!(
            projection
                .limitations
                .iter()
                .any(|item| item.capability == "provider")
        );
        assert!(!projection.limitations.is_empty());
    }

    #[test]
    fn workspace_root_removal_rejects_unknown_root() {
        let roots = vec!["active-root".to_string(), "managed-root".to_string()];

        let error = remove_workspace_root(&roots, "unknown-root", "active-root")
            .expect_err("an unknown workspace root must be rejected");

        assert_eq!(
            error,
            "Workspace root must be one of the managed workspaces"
        );
        assert_eq!(roots, ["active-root", "managed-root"]);
    }

    #[test]
    fn workspace_root_removal_rejects_active_root() {
        let roots = vec!["active-root".to_string(), "managed-root".to_string()];

        let error = remove_workspace_root(&roots, "active-root", "active-root")
            .expect_err("the active workspace must be protected");

        assert_eq!(
            error,
            "The active workspace cannot be removed; activate another workspace first"
        );
        assert_eq!(roots, ["active-root", "managed-root"]);
    }

    #[test]
    fn workspace_root_removal_removes_managed_non_active_root() {
        let roots = vec!["active-root".to_string(), "managed-root".to_string()];

        let remaining = remove_workspace_root(&roots, "managed-root", "active-root")
            .expect("a managed non-active workspace should be removable");

        assert_eq!(remaining, ["active-root"]);
    }
}
