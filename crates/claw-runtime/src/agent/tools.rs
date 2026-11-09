//! Agent tool execution - 工具定义构建与执行

use crate::execution::ExecutionKernel;
use crate::{GraphCommand, GraphOutcome, GraphRunner, Interrupt};
use claw_api::budget::{ResourceLimits, TaskBudget};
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
        match interrupt {
            Interrupt::Confirmation { tool_name, reason } => ClawError::ConfirmationRequired {
                trace_id,
                run_id,
                tool_name,
                reason,
            },
            Interrupt::UncertainSideEffect {
                action_id,
                tool_name,
            } => ClawError::RecoveryRequired {
                trace_id,
                run_id,
                action_id,
                tool_name,
            },
            Interrupt::ExternalInput { prompt } => {
                ClawError::Execution(format!("durable tool run '{run_id}' needs input: {prompt}"))
            }
        }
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

    pub(super) async fn execute_scheduled_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<String, ClawError> {
        let operation_id = uuid::Uuid::new_v4().to_string();
        let tool_call = claw_api::ToolCall {
            id: format!("scheduled-{operation_id}"),
            function: claw_api::FunctionCall {
                name: tool_name.to_string(),
                arguments: serde_json::to_string(&arguments)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?,
            },
        };
        if self.kernel.get_tool(tool_name).is_some() && !self.visible_tool_names.contains(tool_name)
        {
            return Err(ClawError::PermissionDenied(format!(
                "tool '{tool_name}' is disabled by agent profile '{}'",
                self.tool_profile.id
            )));
        }
        let budget = match &self.task_budget {
            Some(budget) => budget.clone(),
            None => TaskBudget::new(ResourceLimits::default(), std::time::Instant::now())
                .map_err(|error| ClawError::ResourceLimit(error.to_string()))?,
        };
        let result = Self::execute_tool_with_runtime_and_budget(
            &self.kernel,
            self.graph_runner.as_ref(),
            self.visible_tool_names.as_ref(),
            &format!("scheduled-{operation_id}"),
            &tool_call,
            self.snapshot_fingerprint.as_deref(),
            None,
            budget,
        )
        .await?;
        if result.starts_with("Tool not found:")
            || (result.starts_with("Error:") && result.contains("not found"))
        {
            Err(ClawError::Agent(format!("Tool not found: {tool_name}")))
        } else if let Some(error) = result.strip_prefix("Error: ") {
            Err(ClawError::Agent(error.to_string()))
        } else {
            Ok(result)
        }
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
            Ok(result.output)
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
    ) -> Result<String, ClawError> {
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
            GraphOutcome::Cancelled => Ok("Tool execution cancelled".to_string()),
            GraphOutcome::Failed(error) => Ok(format!("Error: {error}")),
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
