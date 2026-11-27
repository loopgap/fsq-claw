//! Claw GUI - Tauri Backend
//!
//! Modern GUI interface for Claw Kernel using Tauri 2.x
//! Full-featured: chat, multi-agent, context management, worktree, processes, threads.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod commands;
mod logging;
mod state;

use state::AppState;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::Manager;

#[cfg(debug_assertions)]
fn development_workspace_root(manifest_dir: &Path) -> Option<PathBuf> {
    manifest_dir.ancestors().nth(3).map(Path::to_path_buf)
}

fn runtime_config_root() -> std::io::Result<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(root) = development_workspace_root(Path::new(env!("CARGO_MANIFEST_DIR"))) {
        return Ok(root);
    }

    std::env::current_dir()
}

fn main() {
    // Keep the reviewable command manifest compiled in production builds;
    // the actual Tauri registration remains the handler list below.
    debug_assert!(commands::CANONICAL_COMMAND_NAMES.contains(&"start_run"));

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let handle = app.handle().clone();
            let config_root = runtime_config_root()?;
            // `tauri dev` launches the Rust child from `src-tauri`. Align all
            // relative runtime paths with the same root used for local config.
            std::env::set_current_dir(&config_root)?;
            let paths = claw_config::Config::standard_paths(&config_root);
            let config = claw_config::Config::try_load_with_fallback(&paths.local, &paths.global)?;
            // Credential/provider failures happen before external runtime or
            // hardware resources are opened, so startup has no rollback gap.
            let provider = AppState::build_provider(&config)?;
            let runtime = tauri::async_runtime::block_on(claw_runtime::RuntimeServices::start(
                &config,
                claw_runtime::RuntimeProfile::PcAgent,
            ))?;
            // The desktop app has no terminal surface. Route structured
            // diagnostics to the bounded runtime writer instead of stdout.
            logging::install(runtime.log_manager().clone());
            let state = AppState::new(
                handle.clone(),
                runtime,
                config,
                provider,
                paths.write_target().to_path_buf(),
            )?;
            tauri::async_runtime::block_on(state.facade.initialize())
                .map_err(|error| error.to_string())?;
            tauri::async_runtime::block_on(state.start_event_bridge());
            app.manage(state);
            if let Some(window) = app.get_webview_window("main") {
                window.show()?;
                window.set_focus()?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // Chat
            commands::chat::start_run,
            commands::chat::start_multimodal_run,
            commands::chat::cancel_run,
            commands::chat::resume_run,
            commands::chat::get_run_snapshot,
            commands::chat::get_latest_run_snapshot,
            commands::chat::get_failed_run_input,
            commands::chat::get_runtime_lifecycle,
            commands::chat::acknowledge_run,
            commands::chat::get_history,
            commands::chat::clear_history,
            // Config
            commands::config::get_config,
            commands::config::update_config,
            commands::config::get_models,
            commands::config::get_provider_projection,
            commands::config::get_workspace_projection,
            commands::config::add_workspace,
            commands::config::activate_workspace,
            commands::config::remove_workspace,
            // Tools
            commands::tools::list_tools,
            commands::tools::list_agent_tools,
            commands::tools::get_agent_tool_profile,
            commands::tools::set_agent_tool_profile,
            commands::tools::get_tool_policy,
            commands::tools::execute_tool,
            commands::tools::get_tool_schema,
            // Memory
            commands::memory::search_memory,
            commands::memory::get_sessions,
            commands::memory::get_stats,
            // Debug
            commands::debug::get_logs,
            commands::debug::get_metrics,
            commands::debug::get_state_snapshot,
            commands::debug::run_diagnostics,
            // ECC projections and human review
            commands::ecc::list_ecc_cycles,
            commands::ecc::get_ecc_cycle,
            commands::ecc::review_ecc_cycle,
            commands::ecc::adjudicate_ecc_cycle,
            // Human approval gate for autonomous high-risk changes
            commands::governance::list_governance_proposals,
            commands::governance::review_governance_change,
            commands::governance::propose_model_change,
            commands::governance::apply_model_change,
            commands::governance::propose_agent_tool_profile,
            commands::governance::apply_agent_tool_profile,
            // Agents (new)
            commands::agents::create_agent,
            commands::agents::list_agents,
            commands::agents::get_agent,
            commands::agents::update_agent_status,
            commands::agents::delete_agent,
            commands::agents::get_agent_tree,
            // Context (new)
            commands::context::get_context,
            commands::context::compress_context,
            // Worktree (new)
            commands::worktree::scan_worktree,
            commands::worktree::get_file_diff,
            commands::worktree::get_current_branch,
            commands::worktree::list_branches,
            commands::worktree::request_worktree_action,
            // Processes (new)
            commands::processes::list_tasks,
            commands::processes::get_system_health,
            // Threads (new)
            commands::threads::create_thread,
            commands::threads::list_threads,
            commands::threads::get_thread_messages,
            commands::threads::toggle_thread_pin,
            commands::threads::tag_thread,
            commands::threads::delete_thread,
        ])
        .build(tauri::generate_context!())
        .expect("error while running Claw GUI");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event
            && let Some(state) = app_handle.try_state::<AppState>()
        {
            if state.shutdown_complete.load(Ordering::Acquire) {
                return;
            }
            api.prevent_exit();
            if state.closing.swap(true, Ordering::AcqRel) {
                return;
            }
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                match state.shutdown().await {
                    Ok(()) => handle.exit(0),
                    Err(error) => {
                        tracing::error!(%error, "GUI runtime shutdown failed; exiting uncleanly");
                        handle.exit(1);
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_config_root_targets_the_repository() {
        let manifest_dir = Path::new("repo")
            .join("crates")
            .join("claw-gui")
            .join("src-tauri");

        assert_eq!(
            development_workspace_root(&manifest_dir),
            Some(PathBuf::from("repo"))
        );
    }
}
