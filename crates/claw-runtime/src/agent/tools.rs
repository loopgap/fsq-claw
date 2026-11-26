//! Agent tool execution - 工具定义构建与执行

use crate::execution::ExecutionKernel;
use crate::{GraphCommand, GraphOutcome, GraphRunner, Interrupt};
use claw_api::budget::TaskBudget;
use claw_api::{Action, ClawError};
#[cfg(test)]
use claw_api::{ExecutionRequest, ExecutionState};
use serde_json::Value;
use std::sync::Arc;
#[cfg(test)]
use tracing::{debug, warn};

use super::Agent;

impl Agent {
    fn trace_id_for_run(run_id: &str) -> String {
        run_id
            .strip_prefix("agent:")
            .and_then(|value| value.rsplit_once(":tool:").map(|(trace_id, _)| trace_id))
            .unwrap_or_default()
            .to_string()
    }

    fn interrupt_error(run_id: String, interrupt: Interrupt) -> ClawError {
        let trace_id = Self::trace_id_for_run(&run_id);
        interrupt.into_error(trace_id, run_id)
    }

    /// Build tool definitions once and cache them
    pub(super) fn build_tool_definitions(
        tools: &[Arc<dyn claw_api::Tool>],
    ) -> Arc<Vec<claw_api::ToolDefinition>> {
        Arc::new(
            tools
                .iter()
                .map(|t| claw_api::ToolDefinition {
                    tool_type: "function".to_string(),
                    function: claw_api::FunctionDefinition {
                        name: t.name().to_string(),
                        description: t.description().to_string(),
                        parameters: t.parameters(),
                    },
                })
                .collect(),
        )
    }

    /// Resolve the `ActionKind` for a tool by looking it up in the kernel's
    /// registry and calling its `action_kind()` method. Falls back to
    /// `ActionKind::Custom(tool_name)` if the tool is not found.
    fn resolve_action_kind_from_kernel(
        kernel: &ExecutionKernel,
        tool_name: &str,
    ) -> claw_api::ActionKind {
        kernel.get_tool(tool_name).map_or_else(
            || claw_api::ActionKind::Custom(tool_name.to_string()),
            |tool| tool.action_kind(),
        )
    }

    #[cfg(test)]
    async fn dispatch_tool_action_with_kernel(
        kernel: &ExecutionKernel,
        tool_name: &str,
        arguments: Value,
        action_id: String,
    ) -> claw_api::ExecutionResult {
        let action = Action::new(
            action_id,
            Self::resolve_action_kind_from_kernel(kernel, tool_name),
            tool_name,
            arguments,
        );
        let request = ExecutionRequest::new("agent-tool", "agent tool dispatch", action);
        kernel.dispatch(request).await
    }

    /// Execute a tool call
    #[cfg(test)]
    #[tracing::instrument(skip(self, tool_call))]
    pub(super) async fn execute_tool(
        &self,
        tool_call: &claw_api::ToolCall,
    ) -> Result<String, ClawError> {
        Self::execute_tool_with_kernel(&self.kernel, tool_call).await
    }

    #[cfg(test)]
    pub(super) async fn execute_tool_with_kernel(
        kernel: &ExecutionKernel,
        tool_call: &claw_api::ToolCall,
    ) -> Result<String, ClawError> {
        let tool_name = &tool_call.function.name;
        let tool_span = tracing::debug_span!(
            "execute_tool_with_kernel",
            tool_name = %tool_name,
            call_id = %tool_call.id,
        );
        let _guard = tool_span.enter();
        debug!("Executing tool: {}", tool_name);
        drop(_guard); // Drop before await to keep future Send

        let args: Value = serde_json::from_str(&tool_call.function.arguments).map_err(|e| {
            ClawError::Tool(format!(
                "Invalid JSON arguments for tool '{tool_name}': {e}"
            ))
        })?;

        let result =
            Self::dispatch_tool_action_with_kernel(kernel, tool_name, args, tool_call.id.clone())
                .await;

        if result.state == ExecutionState::Succeeded {
            debug!("Tool {} executed successfully", tool_name);
            Ok(result.output.text_projection())
        } else if result
            .error
            .as_deref()
            .is_some_and(|error| error.contains("not found"))
        {
            warn!("Tool not found: {}", tool_name);
            Ok(format!("Tool not found: {tool_name}"))
        } else {
            let message = result
                .error
                .map(|error| error.to_string())
                .unwrap_or_else(|| result.output_summary.clone());
            warn!("Tool {} execution failed: {}", tool_name, message);
            Ok(format!("Error: {message}"))
        }
    }

    /// Execute the same graph path while sharing the trusted parent budget.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_tool_with_runtime_and_budget(
        kernel: &ExecutionKernel,
        graph_runner: &GraphRunner,
        visible_tool_names: &std::collections::BTreeSet<String>,
        trace_id: &str,
        tool_call: &claw_api::ToolCall,
        snapshot_fingerprint: Option<&str>,
        owner: Option<crate::GraphOwner>,
        budget: TaskBudget,
    ) -> Result<claw_api::ToolOutput, ClawError> {
        let tool_name = &tool_call.function.name;
        if kernel.get_tool(tool_name).is_some() && !visible_tool_names.contains(tool_name) {
            return Err(ClawError::PermissionDenied(format!(
                "tool '{tool_name}' is disabled by agent profile"
            )));
        }
        let arguments: Value =
            serde_json::from_str(&tool_call.function.arguments).map_err(|error| {
                ClawError::Tool(format!(
                    "Invalid JSON arguments for tool '{tool_name}': {error}"
                ))
            })?;
        let action = Action::new(
            tool_call.id.clone(),
            Self::resolve_action_kind_from_kernel(kernel, tool_name),
            tool_name,
            arguments,
        );
        let run_id = format!("agent:{trace_id}:tool:{}", tool_call.id);
        let command = match snapshot_fingerprint {
            Some(snapshot_fingerprint) => GraphCommand::StartWithSnapshot {
                run_id: run_id.clone(),
                thread_id: trace_id.to_string(),
                goal: "agent tool dispatch".to_string(),
                action,
                snapshot_fingerprint: snapshot_fingerprint.to_string(),
            },
            None => GraphCommand::Start {
                run_id: run_id.clone(),
                thread_id: trace_id.to_string(),
                goal: "agent tool dispatch".to_string(),
                action,
            },
        };
        match graph_runner
            .command_with_owner_and_budget(command, owner, budget)
            .await
        {
            GraphOutcome::Completed(result) => Ok(result.output),
            GraphOutcome::Recovered(output) => Ok(output),
            GraphOutcome::Interrupted(interrupt) => Err(Self::interrupt_error(run_id, interrupt)),
            GraphOutcome::Cancelled => Ok(claw_api::ToolOutput::error("Tool execution cancelled")),
            GraphOutcome::Failed(error) => Ok(claw_api::ToolOutput::error(error)),
        }
    }

    /// Resolve a durable policy confirmation without repeating the provider
    /// request. Approval resumes the same graph run and persists its result;
    /// rejection persists a cancellation. Call `process_with_trace` afterwards
    /// to replay the stored result into the conversation checkpoint.
    pub async fn resolve_tool_confirmation(
        &self,
        run_id: &str,
        approved: bool,
    ) -> Result<(), ClawError> {
        if !run_id.starts_with("agent:") {
            return Err(ClawError::Execution(
                "refusing to resolve a non-agent graph run".to_string(),
            ));
        }
        if !self.durable_runtime_bound {
            return Err(ClawError::Execution(
                "confirmation recovery requires a durable agent runtime".to_string(),
            ));
        }
        let budget = self.task_budget.clone().ok_or_else(|| {
            ClawError::ResourceLimit("confirmation has no trusted parent task budget".to_string())
        })?;
        let graph_runner = self.graph_runner.as_ref();
        let trace_id = Self::trace_id_for_run(run_id);
        let invalid_context = || ClawError::ContextRecoveryRequired {
            trace_id: trace_id.clone(),
            run_id: run_id.into(),
            reason: "confirmation has no matching original pending request".into(),
        };
        let owner = self.graph_owner.as_ref().ok_or_else(invalid_context)?;
        let manager = self
            .checkpoint_manager
            .as_ref()
            .ok_or_else(invalid_context)?;
        let checkpoint = manager.load(&trace_id).await?.ok_or_else(invalid_context)?;
        if owner.trace_id != trace_id
            || checkpoint.trace_id != trace_id
            || checkpoint.phase != crate::AgentCheckpointPhase::ToolsPending
            || checkpoint.tool_call != self.tool_call
            || checkpoint.skill_invocations != self.skill_invocations
            || checkpoint.tool_call.as_ref().is_some_and(|call| {
                checkpoint.pending_tool_calls.as_slice() != std::slice::from_ref(call)
            })
        {
            return Err(invalid_context());
        }
        let mut matched = false;
        for call in &checkpoint.pending_tool_calls {
            if graph_runner
                .validate_tool_confirmation(
                    run_id,
                    call,
                    owner,
                    self.snapshot_fingerprint.as_deref(),
                    &budget,
                )
                .await?
            {
                matched = true;
                break;
            }
        }
        if !matched {
            return Err(invalid_context());
        }
        let command = if approved {
            GraphCommand::Resume {
                run_id: run_id.to_string(),
                approved: true,
            }
        } else {
            GraphCommand::Cancel {
                run_id: run_id.to_string(),
                reason: "user rejected confirmation".to_string(),
            }
        };
        let outcome = graph_runner
            .command_with_owner_and_budget(command, self.graph_owner.clone(), budget)
            .await;
        match outcome {
            GraphOutcome::Completed(_) | GraphOutcome::Recovered(_) | GraphOutcome::Cancelled => {
                Ok(())
            }
            GraphOutcome::Interrupted(interrupt) => {
                Err(Self::interrupt_error(run_id.to_string(), interrupt))
            }
            GraphOutcome::Failed(error) => Err(ClawError::Execution(error)),
        }
    }
}

#[cfg(test)]
mod interruption_tests {
    use super::*;

    #[test]
    fn legacy_graph_input_requires_original_context_recovery() {
        let run_id = "agent:original-trace:tool:original-action";
        for prompt in [
            "confirmation is required",
            "this run is already in progress",
            "work may still be running",
            "arbitrary legacy display text",
        ] {
            let error = Agent::interrupt_error(
                run_id.into(),
                crate::Interrupt::ExternalInput {
                    prompt: prompt.into(),
                },
            );
            match error {
                ClawError::ContextRecoveryRequired {
                    trace_id,
                    run_id: recovered_run,
                    reason,
                } => {
                    assert_eq!(trace_id, "original-trace");
                    assert_eq!(recovered_run, run_id);
                    assert!(!reason.is_empty());
                }
                other => panic!("legacy display text is not an input contract: {other:?}"),
            }
        }
    }
}
