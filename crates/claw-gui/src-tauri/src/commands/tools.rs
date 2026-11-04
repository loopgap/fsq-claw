//! Tool management commands

use crate::state::AppState;
#[cfg(test)]
use claw_api::execution::ExecutionRequest;
use claw_api::execution::{Action, ExecutionResult, PolicyDecision};
use claw_runtime::{AgentToolProfile, GraphOutcome, Interrupt, RuntimeFacade};
use serde::{Deserialize, Serialize};
use tauri::State;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub category: String,
    pub parameters: serde_json::Value,
    #[serde(rename = "requiresConfirmation")]
    pub requires_confirmation: bool,
}

fn tool_infos(catalog: Vec<claw_tools::ToolDescriptor>) -> Vec<ToolInfo> {
    catalog
        .into_iter()
        .map(|tool| ToolInfo {
            name: tool.name,
            description: tool.description,
            category: tool.category,
            parameters: tool.parameters,
            requires_confirmation: tool.requires_confirmation,
        })
        .collect()
}

#[tauri::command]
pub async fn list_tools(state: State<'_, AppState>) -> Result<Vec<ToolInfo>, String> {
    Ok(tool_infos(state.facade.tool_catalog()))
}

#[tauri::command]
pub async fn list_agent_tools(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<Vec<ToolInfo>, String> {
    state
        .facade
        .tool_catalog_for_agent(&agent_id)
        .await
        .map(tool_infos)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_agent_tool_profile(
    state: State<'_, AppState>,
    agent_id: String,
) -> Result<AgentToolProfile, String> {
    state
        .facade
        .agent_tool_profile(&agent_id)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn set_agent_tool_profile(
    state: State<'_, AppState>,
    agent_id: String,
    profile: AgentToolProfile,
) -> Result<AgentToolProfile, String> {
    state.ensure_open()?;
    state
        .facade
        .set_agent_tool_profile(&agent_id, profile)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_tool_policy(
    state: State<'_, AppState>,
    name: String,
    arguments: serde_json::Value,
) -> Result<PolicyDecision, String> {
    Ok(state.facade.tool_policy(&name, &arguments))
}

#[tauri::command]
pub async fn execute_tool(
    state: State<'_, AppState>,
    name: String,
    arguments: serde_json::Value,
) -> Result<ExecutionResult, String> {
    state.ensure_open()?;
    dispatch_tool(&state.app, state.facade.as_ref(), &name, arguments).await
}

#[tauri::command]
pub async fn get_tool_schema(
    state: State<'_, AppState>,
    name: String,
) -> Result<serde_json::Value, String> {
    state
        .facade
        .tool_schema(&name)
        .ok_or_else(|| format!("tool '{name}' not found"))
}

async fn dispatch_tool(
    app: &tauri::AppHandle,
    facade: &RuntimeFacade,
    name: &str,
    arguments: serde_json::Value,
) -> Result<ExecutionResult, String> {
    let action_id = Uuid::new_v4().to_string();
    let run_id = format!("gui-tool:{action_id}");
    let action = Action::new(
        action_id.clone(),
        claw_api::ActionKind::Custom(name.to_string()),
        name,
        arguments,
    );
    let outcome = facade
        .dispatch_tool_for_agent(
            "default-agent",
            run_id.clone(),
            format!("gui-tool-thread:{action_id}"),
            format!("Execute tool '{name}' from the GUI"),
            action,
        )
        .await;
    let outcome = match outcome {
        GraphOutcome::Interrupted(Interrupt::Confirmation { reason, .. }) => {
            let approved = confirm_with_system_dialog(app, reason).await?;
            if approved {
                facade.resume_tool(run_id, true).await
            } else {
                facade
                    .cancel_tool(
                        run_id,
                        "cancelled in system confirmation dialog".to_string(),
                    )
                    .await
            }
        }
        other => other,
    };
    match outcome {
        GraphOutcome::Completed(result) => Ok(result),
        GraphOutcome::Recovered(output) => Err(recovered_notice(name, &output)),
        GraphOutcome::Cancelled => Err("Tool execution was cancelled".to_string()),
        GraphOutcome::Interrupted(Interrupt::UncertainSideEffect {
            action_id,
            tool_name,
        }) => Err(format!(
            "Tool '{tool_name}' action '{action_id}' requires manual recovery"
        )),
        GraphOutcome::Interrupted(Interrupt::ExternalInput { prompt }) => Err(prompt),
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. }) => {
            Err("Tool confirmation remained unresolved".to_string())
        }
        GraphOutcome::Failed(error) => Err(error),
    }
}

/// `Recovered` means the durable checkpoint already committed this action and
/// the recorded output was replayed — nothing was executed on this call.
/// Reporting it as a successful `ExecutionResult` would require inventing a
/// trace id, a policy decision and a duration, because `ExecutionState` and
/// `PolicyDecision` have no "recovered"/"not evaluated" variant. Surfacing an
/// error keeps the outcome honest; the TUI takes the same shape by returning
/// the output with a non-success flag instead of building an `ExecutionResult`.
fn recovered_notice(tool_name: &str, output: &str) -> String {
    format!(
        "Tool '{tool_name}' was already committed under a durable checkpoint. \
         Nothing was re-executed; the recorded output was recovered instead: {output}"
    )
}

async fn confirm_with_system_dialog(
    app: &tauri::AppHandle,
    message: String,
) -> Result<bool, String> {
    let (sender, receiver) = oneshot::channel();
    app.dialog()
        .message(message)
        .title("Confirm tool execution")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Execute".into(),
            "Cancel".into(),
        ))
        .kind(MessageDialogKind::Warning)
        .show(move |approved| {
            let _ = sender.send(approved);
        });
    receiver
        .await
        .map_err(|_| "system confirmation dialog closed unexpectedly".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use claw_api::execution::{ExecutionState, PolicyDecision};
    use claw_runtime::execution::{ExecutionKernel, RuntimeProfile};
    use claw_tools::PolicyGate;

    fn test_kernel() -> ExecutionKernel {
        let config = claw_config::Config::default();
        ExecutionKernel::for_profile(RuntimeProfile::PcAgent, PolicyGate::from_config(&config))
    }

    #[test]
    fn tool_infos_are_derived_from_the_runtime_catalog() {
        let kernel = test_kernel();
        let infos = tool_infos(kernel.tool_catalog());
        let catalog = kernel.tool_catalog();

        assert_eq!(infos.len(), catalog.len());
        assert_eq!(
            infos.first().map(|tool| &tool.name),
            catalog.first().map(|tool| &tool.name)
        );
    }

    #[tokio::test]
    async fn unconfirmed_write_action_is_not_executed() {
        let target = std::env::current_dir()
            .unwrap()
            .join(format!("gui-unconfirmed-test-{}.txt", Uuid::new_v4()));
        let mut config = claw_config::Config::default();
        config.security.allowed_paths = vec![std::env::current_dir().unwrap().join("allowed")];
        let kernel =
            ExecutionKernel::for_profile(RuntimeProfile::PcAgent, PolicyGate::from_config(&config));
        let tool = kernel.get_tool("file").expect("file is registered");
        let request = ExecutionRequest::new(
            "gui-test",
            "gui unconfirmed tool dispatch",
            Action::new(
                "unconfirmed-write",
                tool.action_kind(),
                "file",
                serde_json::json!({
                    "action": "write",
                    "path": target,
                    "content": "should-not-write"
                }),
            ),
        );
        let result = kernel.dispatch(request).await;

        assert_eq!(result.state, ExecutionState::Denied);
        assert!(matches!(result.decision, PolicyDecision::Confirm { .. }));
        assert!(result.output.is_empty());
        assert!(!target.exists());
    }

    #[test]
    fn recovered_notice_reports_the_committed_output_without_claiming_a_rerun() {
        let notice = recovered_notice("file", "committed-output");

        assert!(notice.contains("file"), "notice names the tool: {notice}");
        assert!(
            notice.contains("committed-output"),
            "notice carries the recovered output: {notice}"
        );
        assert!(
            notice.to_lowercase().contains("nothing was re-executed"),
            "notice must not imply the tool ran again: {notice}"
        );
    }

    #[test]
    fn recovered_branch_does_not_fabricate_a_successful_execution() {
        // Shape pin: re-introducing an `ExecutionResult` for `Recovered` would
        // need a fabricated `Succeeded` state plus a fabricated trace id. The
        // needles are assembled at runtime so this test cannot match itself.
        let source = include_str!("tools.rs");
        let fabricated_state = ["ExecutionState", "::Succeeded"].concat();
        let fabricated_trace = ["gui", "-recovered:"].concat();

        assert!(
            !source.contains(&fabricated_state),
            "Recovered must not be reported as Succeeded"
        );
        assert!(
            !source.contains(&fabricated_trace),
            "Recovered must not invent trace/action ids"
        );
    }
}
