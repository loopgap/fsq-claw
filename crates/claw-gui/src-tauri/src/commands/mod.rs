//! Tauri command handlers
//!
//! Organized by domain: chat, config, tools, memory, debug,
//! agents, context, worktree, processes, threads.

pub mod agents;
pub mod chat;
pub mod config;
pub mod context;
pub mod debug;
pub mod ecc;
pub mod governance;
pub mod memory;
pub mod processes;
pub mod threads;
pub mod tools;
pub mod worktree;

/// Canonical command names that are part of the durable GUI contract.
///
/// The Tauri macro registration remains in `main.rs`; this small manifest is
/// intentionally testable without starting a desktop application and keeps
/// compatibility shims visible during command-surface reviews.
pub const CANONICAL_COMMAND_NAMES: &[&str] = &[
    "start_run",
    "start_multimodal_run",
    "resume_run",
    "cancel_run",
    "acknowledge_run",
    "get_run_snapshot",
    "get_runtime_lifecycle",
    "get_provider_projection",
    "list_ecc_cycles",
    "get_ecc_cycle",
    "review_ecc_cycle",
    "list_governance_proposals",
    "review_governance_change",
    "propose_model_change",
    "apply_model_change",
    "propose_agent_tool_profile",
    "apply_agent_tool_profile",
];

#[cfg(test)]
mod tests {
    use super::CANONICAL_COMMAND_NAMES;

    #[test]
    fn canonical_command_surface_contains_run_and_provider_projections() {
        for command in [
            "start_run",
            "resume_run",
            "cancel_run",
            "acknowledge_run",
            "get_run_snapshot",
            "get_provider_projection",
            "list_ecc_cycles",
            "get_ecc_cycle",
            "review_ecc_cycle",
        ] {
            assert!(CANONICAL_COMMAND_NAMES.contains(&command));
        }
        assert!(!CANONICAL_COMMAND_NAMES.contains(&"ecc_review"));
    }
}
