//! Tool management commands

use crate::state::AppState;
#[cfg(test)]
use claw_api::execution::Action;
#[cfg(test)]
use claw_api::execution::ExecutionRequest;
use claw_api::execution::{ExecutionResult, PolicyDecision};
use claw_api::{CommandRequest, FunctionCall, RunLifecycleState, ToolCall};
use claw_runtime::{AgentToolProfile, GraphOutcome, RuntimeFacade};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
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
) -> Result<serde_json::Value, String> {
    state.ensure_open()?;
    let (result, run_id) = run_tool_request(&state.app, &state.facade, &name, arguments).await?;
    let mut projection = tool_result_projection(result)?;
    projection["runtime_run_id"] = run_id.into();
    Ok(projection)
}

// The existing display contract exposes failure text; durable control stays in the facade.
fn tool_result_projection(result: ExecutionResult) -> Result<serde_json::Value, String> {
    let error = result.error.as_ref().map(|error| error.message.clone());
    let output = result.output.text_projection();
    let mut projection = serde_json::to_value(result).map_err(|error| error.to_string())?;
    projection["output"] = output.into();
    if let Some(error) = error {
        projection["error"] = error.into();
    }
    Ok(projection)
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

async fn run_tool_request(
    app: &tauri::AppHandle,
    facade: &Arc<RuntimeFacade>,
    name: &str,
    arguments: serde_json::Value,
) -> Result<(ExecutionResult, String), String> {
    let action_id = Uuid::new_v4().to_string();
    let session = facade
        .create_session(&format!("Tool: {name}"))
        .await
        .map_err(|error| error.to_string())?;
    let mut events = facade.subscribe();
    let snapshot = facade.current_snapshot();
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_millis(snapshot.config.runtime.resources.run.max_duration_ms);
    let accepted = facade
        .start_tool(
            CommandRequest {
                thread_id: session.id,
                request_id: format!("gui-tool:{action_id}"),
                user_message: format!("Execute tool '{name}' from the GUI"),
                snapshot_fingerprint: snapshot.fingerprint.clone(),
                agent_id: Some("default-agent".into()),
                input_parts: Vec::new(),
                skill_invocations: None,
            },
            ToolCall {
                id: action_id,
                function: FunctionCall {
                    name: name.into(),
                    arguments: arguments.to_string(),
                },
            },
        )
        .await
        .map_err(|error| error.to_string())?;
    let run_id = accepted.run_id;
    let with_run = |error: String| format!("{error} (run: {run_id})");
    let mut confirmation_resolved = false;
    loop {
        let snapshot = facade
            .get_run_snapshot(&run_id)
            .await
            .map_err(|error| with_run(error.to_string()))?;
        if snapshot.state.is_terminal()
            || snapshot.recovery_required
            || snapshot.state == RunLifecycleState::CompletedPendingAck
        {
            break;
        }
        if snapshot.state == RunLifecycleState::WaitingConfirmation && !confirmation_resolved {
            let action = snapshot
                .pending_action
                .ok_or_else(|| with_run("Pending action is unavailable".into()))?;
            let approved = confirm_with_system_dialog(app, action.reason)
                .await
                .map_err(with_run)?;
            facade
                .resume(&run_id, approved)
                .await
                .map_err(|error| with_run(error.to_string()))?;
            confirmation_resolved = true;
        } else {
            match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    return Err(with_run("Runtime event stream closed".into()));
                }
                Err(_) => return Err(with_run("Tool result is still pending".into())),
            }
        }
    }
    let outcome = facade
        .tool_outcome(&run_id)
        .await
        .map_err(|error| with_run(error.to_string()))?;
    tool_outcome_projection(outcome, &accepted.trace_id, run_id, name)
}

fn tool_outcome_projection(
    outcome: GraphOutcome,
    trace_id: &str,
    run_id: String,
    name: &str,
) -> Result<(ExecutionResult, String), String> {
    let with_run = |error: String| format!("{error} (run: {run_id})");
    match outcome {
        GraphOutcome::Completed(result) => Ok((result, run_id)),
        GraphOutcome::Recovered(output) => {
            Err(with_run(recovered_notice(name, &output.text_projection())))
        }
        GraphOutcome::Cancelled => Err(with_run("Tool execution was cancelled".to_string())),
        GraphOutcome::Interrupted(interruption) => Err(with_run(
            interruption
                .into_error(trace_id.into(), run_id.clone())
                .to_string(),
        )),
        GraphOutcome::Failed(error) => Err(with_run(error)),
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
    use claw_runtime::Interrupt;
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

    #[test]
    fn tool_display_keeps_failure_text_and_core_result_state() {
        let result = ExecutionResult::denied("trace", "action", "file", "permission denied");
        let projection = tool_result_projection(result).unwrap();
        assert_eq!(projection["error"], "permission denied");
        assert_eq!(projection["state"], "Denied");
        assert_eq!(projection["trace_id"], "trace");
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
        assert!(result.output.content.is_empty());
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
        let error = tool_outcome_projection(
            GraphOutcome::Recovered(claw_api::ToolOutput::text("committed-output")),
            "original-trace",
            "original-run".into(),
            "file",
        )
        .unwrap_err();
        assert_eq!(
            error,
            format!(
                "{} (run: original-run)",
                recovered_notice("file", "committed-output")
            )
        );
    }

    #[test]
    fn tool_interruption_projection_preserves_core_error_and_original_identity() {
        use claw_api::{ClawError, ToolInterruption};

        let cases = [
            (
                Interrupt::Confirmation {
                    tool_name: "file".into(),
                    reason: "operator approval is still required".into(),
                },
                ClawError::ConfirmationRequired {
                    trace_id: "original-trace".into(),
                    run_id: "original-run".into(),
                    tool_name: "file".into(),
                    reason: "operator approval is still required".into(),
                },
            ),
            (
                Interrupt::UncertainSideEffect {
                    action_id: "original-action".into(),
                    tool_name: "file".into(),
                },
                ClawError::RecoveryRequired {
                    trace_id: "original-trace".into(),
                    run_id: "original-run".into(),
                    action_id: "original-action".into(),
                    tool_name: "file".into(),
                },
            ),
            (
                Interrupt::ExternalInput {
                    prompt: "old display text".into(),
                },
                ClawError::ContextRecoveryRequired {
                    trace_id: "original-trace".into(),
                    run_id: "original-run".into(),
                    reason:
                        "legacy input marker has no trusted continuation contract: old display text"
                            .into(),
                },
            ),
            (
                Interrupt::Busy {
                    scope: "graph_run:original-child".into(),
                    limit: 1,
                    active: 1,
                },
                ClawError::Busy {
                    scope: "graph_run:original-child".into(),
                    limit: 1,
                    active: 1,
                },
            ),
            (
                Interrupt::ContextRecovery {
                    reason: "original confirmation is missing".into(),
                },
                ClawError::ContextRecoveryRequired {
                    trace_id: "original-trace".into(),
                    run_id: "original-run".into(),
                    reason: "original confirmation is missing".into(),
                },
            ),
            (
                Interrupt::Child(ToolInterruption::ContextRecovery {
                    trace_id: "original-trace".into(),
                    run_id: "original-child".into(),
                    reason: "frozen child context is missing".into(),
                }),
                ClawError::ContextRecoveryRequired {
                    trace_id: "original-trace".into(),
                    run_id: "original-child".into(),
                    reason: "frozen child context is missing".into(),
                },
            ),
        ];
        for (interruption, expected) in cases {
            let actual = tool_outcome_projection(
                GraphOutcome::Interrupted(interruption),
                "original-trace",
                "original-run".into(),
                "file",
            )
            .unwrap_err();
            assert_eq!(actual, format!("{expected} (run: original-run)"));
        }
    }
}
