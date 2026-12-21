//! Shared CLI RuntimeFacade bootstrap and admitted single-tool runner.
//!
//! The CLI is a non-interactive consumer: it reuses the same facade admission,
//! durable checkpoint and confirmation surface as the TUI rather than reaching
//! directly into the kernel or memory backend. No new facade methods are added.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, ExecutionState, FunctionCall, Provider, Response,
    StreamChunk, ToolCall,
};
use claw_runtime::{
    RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices, graph::GraphOutcome,
};

/// Model-free provider used for explicit CLI requests; the model turn is never
/// reached for admitted single-tool or skill requests.
struct NoModelProvider;

#[async_trait::async_trait]
impl Provider for NoModelProvider {
    fn name(&self) -> &'static str {
        "no-model"
    }
    fn supports_bounded_io(&self) -> bool {
        true
    }
    fn supports_request_cancellation(&self) -> bool {
        true
    }
    async fn is_available(&self) -> bool {
        false
    }
    async fn chat(&self, _: &ChatRequest) -> claw_api::Result<Response> {
        Err(ClawError::Provider(
            "this runtime accepts explicit requests only".into(),
        ))
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider(
            "this runtime accepts explicit requests only".into(),
        ))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

/// Bootstrap handle for a CLI facade session.
pub(crate) struct CliFacade {
    pub(crate) facade: Arc<RuntimeFacade>,
    pub(crate) services: Arc<RuntimeServices>,
}

/// Assemble the controller and facade for a CLI command.
///
/// The caller must call [`CliFacade::shutdown`] after the operation to release
/// the leased runtime.
pub(crate) async fn bootstrap(
    config: &claw_config::Config,
    profile: RuntimeProfile,
) -> anyhow::Result<CliFacade> {
    let services = Arc::new(RuntimeServices::start(config, profile).await?);
    let provider: Arc<dyn Provider> = Arc::new(NoModelProvider);
    let factory = provider.clone();
    let controller = Arc::new(RuntimeController::new(
        claw_config::Config::standard_paths(&std::env::current_dir()?).local,
        config.clone(),
        provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(factory.clone())),
    )?);
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await?;
    Ok(CliFacade { facade, services })
}

impl CliFacade {
    /// Release the leased runtime and its services.
    pub(crate) async fn shutdown(self) -> anyhow::Result<()> {
        self.facade.shutdown().await?;
        Ok(())
    }
}

/// Run an admitted single tool through the facade.
///
/// Read-only tools progress directly after admission. State-changing tools
/// enter the durable confirmation state; the CLI must explicitly resume the
/// run, and a non-confirmation leaves the run cancelled without side effects.
/// Rejected tools surface a denied/failed outcome rather than executing.
pub(crate) async fn run_admitted_tool_test(
    facade: &Arc<RuntimeFacade>,
    tool_name: &str,
    arguments: serde_json::Value,
) -> anyhow::Result<()> {
    let session = facade
        .create_session("CLI tool test")
        .await
        .context("could not create the CLI tool-test session")?;
    let request = CommandRequest {
        thread_id: session.id,
        request_id: uuid::Uuid::new_v4().to_string(),
        user_message: format!("Test tool '{tool_name}' from CLI"),
        snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
        skill_invocations: None,
    };
    let tool_call = ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        function: FunctionCall {
            name: tool_name.to_string(),
            arguments: serde_json::to_string(&arguments)
                .context("could not serialize tool arguments")?,
        },
    };
    let accepted = facade
        .start_tool(request, tool_call)
        .await
        .with_context(|| format!("facade admission rejected tool '{tool_name}'"))?;

    let outcome = await_consumed_tool(facade, &accepted.run_id, tool_name).await?;
    match outcome {
        GraphOutcome::Completed(result) => match result.state {
            ExecutionState::Succeeded => {
                println!("Result:\n{}", result.output.text_projection());
            }
            ExecutionState::Denied => {
                anyhow::bail!("Tool '{tool_name}' denied: {}", result.output_summary);
            }
            ExecutionState::Failed => {
                anyhow::bail!(
                    "Tool '{tool_name}' failed: {}",
                    result
                        .error
                        .map(|error| error.message)
                        .unwrap_or(result.output_summary)
                );
            }
            other => {
                anyhow::bail!("Tool '{tool_name}' ended in state {other:?}")
            }
        },
        GraphOutcome::Recovered(output) => {
            println!("Result:\n{}", output.text_projection());
        }
        GraphOutcome::Failed(message) => {
            anyhow::bail!("Tool '{tool_name}' failed: {message}");
        }
        GraphOutcome::Interrupted(_) | GraphOutcome::Cancelled => {
            println!("Aborted.");
        }
    }
    Ok(())
}

/// Poll the run snapshot until it reaches a terminal state, resolving the
/// waiting confirmation through the CLI prompt.
async fn await_consumed_tool(
    facade: &Arc<RuntimeFacade>,
    run_id: &str,
    tool_name: &str,
) -> anyhow::Result<GraphOutcome> {
    loop {
        let snapshot = facade
            .get_run_snapshot(run_id)
            .await
            .with_context(|| format!("could not inspect tool run '{run_id}'"))?;
        match snapshot.state {
            claw_api::RunLifecycleState::WaitingConfirmation => {
                eprint!("⚠ Tool '{tool_name}' requires confirmation. Execute? [y/N]: ");
                std::io::stderr().flush().ok();
                let mut confirm_input = String::new();
                std::io::stdin().read_line(&mut confirm_input).ok();
                let approved = confirm_input.trim().eq_ignore_ascii_case("y");
                facade
                    .resume(run_id, approved)
                    .await
                    .context("could not resume the confirmed tool run")?;
            }
            claw_api::RunLifecycleState::RecoveryRequired => {
                anyhow::bail!(
                    "tool run '{run_id}' requires recovery; resolve its durable record before retrying"
                );
            }
            claw_api::RunLifecycleState::Accepted
            | claw_api::RunLifecycleState::Running
            | claw_api::RunLifecycleState::Cancelling => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            terminal @ (claw_api::RunLifecycleState::Cancelled
            | claw_api::RunLifecycleState::CompletedPendingAck
            | claw_api::RunLifecycleState::Completed
            | claw_api::RunLifecycleState::Failed) => {
                debug_assert!(terminal.is_terminal());
                return facade
                    .tool_outcome(run_id)
                    .await
                    .context("could not read the terminal tool outcome");
            }
        }
    }
}
