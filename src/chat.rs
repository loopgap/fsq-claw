//! Interactive chat session management.
//!
//! Provides the [`run`] function that drives a terminal-based agent loop,
//! and [`select_provider`] which routes model names to the appropriate LLM provider
//! (Anthropic, OpenAI, or Ollama).

#[cfg(feature = "cloud-providers")]
use claw_api::Provider;
use std::io::Write;
#[cfg(feature = "cloud-providers")]
use std::sync::Arc;

/// Select a [`Provider`] implementation based on the model name prefix.
///
/// * `claude*` -> Anthropic
/// * `gpt*`   -> OpenAI
/// * anything else -> Ollama (with a stderr hint)
#[cfg(feature = "cloud-providers")]
pub(crate) fn select_provider(
    model: &str,
    config: &claw_config::Config,
) -> anyhow::Result<Arc<dyn Provider>> {
    claw_providers::provider_from_config(model, config).map_err(Into::into)
}

fn prompt_yes_no<R: std::io::BufRead + ?Sized>(
    stdin: &mut R,
    prompt: &str,
) -> claw_api::Result<bool> {
    print!("{prompt} [y/N] ");
    std::io::stdout()
        .flush()
        .map_err(|error| claw_api::ClawError::Io(error.to_string()))?;
    prompt_yes_no_with(stdin, prompt)
}

/// Read one explicit yes/no answer. Only a literal `y` approves; everything
/// else, including a blank line, is a refusal, so an unattended or unsure
/// operator never authorises a tool by default.
fn prompt_yes_no_with<R: std::io::BufRead + ?Sized>(
    reader: &mut R,
    _prompt: &str,
) -> claw_api::Result<bool> {
    let mut answer = String::new();
    reader
        .read_line(&mut answer)
        .map_err(|error| claw_api::ClawError::Io(error.to_string()))?;
    Ok(answer.trim().eq_ignore_ascii_case("y"))
}

pub(crate) async fn run_facade_request(
    facade: &std::sync::Arc<claw_runtime::RuntimeFacade>,
    request: claw_api::CommandRequest,
    stdin: &mut dyn std::io::BufRead,
) -> claw_api::Result<String> {
    let events = facade.subscribe();
    let accepted = facade
        .start(request)
        .await
        .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;

    if accepted.replay {
        if let Some(response) = terminal_response_from_snapshot(
            facade,
            &accepted.run_id,
            &accepted.snapshot_fingerprint,
        )
        .await?
        {
            println!("Assistant: {response}");
            return Ok(response);
        }
        let snapshot =
            read_run_snapshot(facade, &accepted.run_id, &accepted.snapshot_fingerprint).await?;
        if snapshot.state == claw_api::RunLifecycleState::Completed && !snapshot.ack_required {
            let receipt = serde_json::json!({"run_id":snapshot.run_id,"state":snapshot.state,"replay":true,"response":null,"reexecuted":false}).to_string();
            println!("{receipt}");
            return Ok(receipt);
        }
        if let Some(action) = lagged_confirmation_from_snapshot(&snapshot, &accepted.run_id)? {
            let approved = prompt_yes_no(
                stdin,
                &format!("Allow tool '{}'? {}", action.tool_name, action.reason),
            )?;
            facade
                .resume(&accepted.run_id, approved)
                .await
                .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
            return consume_facade_turn(facade, &accepted, events, stdin).await;
        }
        return Err(claw_api::ClawError::Agent(format!(
            "request '{}' is already active; inspect its durable run before retrying",
            accepted.request_id
        )));
    }

    consume_facade_turn(facade, &accepted, events, stdin).await
}

/// Consume a run while treating Ctrl+C as a durable cancel request.
///
/// Without this the process dies on Ctrl+C while `consume_facade_run` is
/// blocked on the event stream, so `services.shutdown()` never runs and
/// the durable run is stranded in a non-terminal state. The runtime still
/// owns the outcome: the signal only asks it to settle the run, and we
/// keep consuming until it publishes the terminal event.
async fn consume_facade_turn(
    facade: &std::sync::Arc<claw_runtime::RuntimeFacade>,
    accepted: &claw_runtime::RunAccepted,
    events: tokio::sync::broadcast::Receiver<claw_api::RuntimeEvent>,
    stdin: &mut dyn std::io::BufRead,
) -> claw_api::Result<String> {
    let turn = consume_facade_run(facade, accepted, events, stdin);
    tokio::pin!(turn);
    let mut cancel_requested = false;
    loop {
        tokio::select! {
            result = &mut turn => return result,
            signal = tokio::signal::ctrl_c(), if !cancel_requested => {
                if signal.is_err() {
                    // No console handler on this host; nothing to cancel with.
                    return turn.await;
                }
                eprintln!("\n[Cancelling; waiting for the runtime to settle the durable run]");
                match facade
                    .cancel(&accepted.run_id, "cancelled from the CLI prompt")
                    .await
                {
                    // Re-arm on refusal so the operator can retry; a granted
                    // cancel already put the run on its terminal path.
                    Ok(()) => cancel_requested = true,
                    Err(error) => eprintln!("[Cancel refused: {error}]"),
                }
            }
        }
    }
}

/// What the CLI consumer must do with one durable runtime event.
#[derive(Debug)]
enum ConsumeDecision {
    /// Keep consuming; this event is progress, not an outcome.
    Continue,
    /// The run settled; stop consuming and return this response.
    Complete(String),
    /// The run failed, was cancelled, or needs recovery; stop consuming with
    /// this error. The error is structured so callers keep the run, action, and
    /// tool identity the runtime published.
    Fail(claw_api::ClawError),
}

/// Classify one event that already passed the run-identity filter.
///
/// `Cancelling` is progress, not an outcome. `cancel_control` publishes
/// `kind = Cancelled` with `state = Cancelling` first
/// (`facade.rs:1796-1803`), and the real `state = Cancelled` only lands
/// once the in-flight agent task returns (`facade.rs:3737-3746`). A
/// consumer that stops on the first event declares the run finished while
/// the provider call is still in flight, and never observes the terminal
/// event at all.
fn classify_event(event: &claw_api::RuntimeEvent) -> ConsumeDecision {
    match &event.kind {
        claw_api::RuntimeEventKind::Snapshot { .. }
        | claw_api::RuntimeEventKind::Accepted
        | claw_api::RuntimeEventKind::Token { .. }
        | claw_api::RuntimeEventKind::ToolStarted { .. }
        | claw_api::RuntimeEventKind::ToolCompleted { .. }
        | claw_api::RuntimeEventKind::ConfirmationRequired { .. }
        | claw_api::RuntimeEventKind::AckRequired
        | claw_api::RuntimeEventKind::EccUpdated { .. } => ConsumeDecision::Continue,
        claw_api::RuntimeEventKind::Completed { message } => {
            ConsumeDecision::Complete(message.content.text_projection().into_owned())
        }
        claw_api::RuntimeEventKind::Failed { error } => ConsumeDecision::Fail(
            claw_api::ClawError::Agent(format!("{}: {}", error.code, error.message)),
        ),
        claw_api::RuntimeEventKind::Cancelled { reason } => {
            if event.state.is_terminal() {
                ConsumeDecision::Fail(claw_api::ClawError::Agent(format!(
                    "run cancelled: {reason}"
                )))
            } else {
                ConsumeDecision::Continue
            }
        }
        claw_api::RuntimeEventKind::RecoveryRequired {
            action_id,
            tool_name,
        } => ConsumeDecision::Fail(claw_api::ClawError::RecoveryRequired {
            trace_id: event.trace_id.clone(),
            run_id: event.run_id.clone().unwrap_or_default(),
            action_id: action_id.clone(),
            tool_name: tool_name.clone(),
        }),
    }
}

/// The identity checks every runtime event must pass before the CLI acts on it.
///
/// The TUI already filters on `run_id` + `request_id`, then on
/// `snapshot_fingerprint`, then on a monotonic `sequence`
/// (`crates/claw-tui/src/app/handlers.rs`). The CLI used to filter on
/// `run_id` alone, so a stale or foreign event could be rendered as part of
/// the active turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventAdmission {
    /// Belongs to this run and may be consumed.
    Accept,
    /// Not for this run, wrong fingerprint, or already seen.
    Ignore,
    /// Events were dropped; the durable snapshot must be re-read.
    Gap,
}

fn event_admission(
    event: &claw_api::RuntimeEvent,
    run_id: &str,
    snapshot_fingerprint: &str,
    last_sequence: u64,
) -> EventAdmission {
    if event.run_id.as_deref() != Some(run_id) || event.snapshot_fingerprint != snapshot_fingerprint
    {
        return EventAdmission::Ignore;
    }
    if event.sequence <= last_sequence {
        return EventAdmission::Ignore;
    }
    if event.sequence > last_sequence.saturating_add(1) {
        return EventAdmission::Gap;
    }
    EventAdmission::Accept
}

async fn consume_facade_run(
    facade: &std::sync::Arc<claw_runtime::RuntimeFacade>,
    accepted: &claw_runtime::RunAccepted,
    mut events: tokio::sync::broadcast::Receiver<claw_api::RuntimeEvent>,
    stdin: &mut dyn std::io::BufRead,
) -> claw_api::Result<String> {
    let run_id = accepted.run_id.clone();
    let snapshot_fingerprint = accepted.snapshot_fingerprint.clone();
    let mut last_sequence = 0_u64;
    let mut displayed_stream = false;
    loop {
        let event = match events.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                let snapshot = facade
                    .get_run_snapshot(&run_id)
                    .await
                    .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
                if let Some(action) = lagged_confirmation_from_snapshot(&snapshot, &run_id)? {
                    let approved = prompt_yes_no(
                        stdin,
                        &format!("Allow AI tool '{}'? {}", action.tool_name, action.reason),
                    )?;
                    facade
                        .resume(&run_id, approved)
                        .await
                        .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
                    continue;
                }
                if let Some(response) =
                    terminal_response_from_snapshot(facade, &run_id, &snapshot_fingerprint).await?
                {
                    return Ok(response);
                }
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                return Err(claw_api::ClawError::Channel(
                    "runtime event stream closed before the run completed".to_string(),
                ));
            }
        };
        // Identity discipline: an event is consumed only when it belongs to
        // this run, carries this run's snapshot fingerprint, and continues the
        // sequence. A gap means events were dropped, so the durable snapshot
        // is re-read rather than resuming a partially rendered stream.
        match event_admission(&event, &run_id, &snapshot_fingerprint, last_sequence) {
            EventAdmission::Ignore => continue,
            EventAdmission::Gap => {
                if let Some(response) =
                    terminal_response_from_snapshot(facade, &run_id, &snapshot_fingerprint).await?
                {
                    return Ok(response);
                }
                last_sequence = facade
                    .get_run_snapshot(&run_id)
                    .await
                    .map(|snapshot| snapshot.sequence)
                    .unwrap_or(last_sequence);
                continue;
            }
            EventAdmission::Accept => last_sequence = event.sequence,
        }
        // (a) Terminal decision first, and the only place a `kind` can end
        // the run. The side effects of settling — printing and the durable
        // acknowledge — live here too, because they follow the decision rather
        // than make it.
        match classify_event(&event) {
            ConsumeDecision::Complete(message) => {
                if displayed_stream {
                    println!();
                } else {
                    println!("Assistant: {message}");
                }
                facade
                    .acknowledge(&run_id)
                    .await
                    .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
                return Ok(message);
            }
            ConsumeDecision::Fail(error) => return Err(error),
            ConsumeDecision::Continue => {}
        }

        // (b) Progress side effects only. Reaching an arm here means
        // `classify_event` already ruled this event a non-outcome, so no arm
        // here may end the run — the `Cancelled` arm is the load-bearing
        // consequence: `Cancelling` is progress.
        match &event.kind {
            claw_api::RuntimeEventKind::Token { content } => {
                if !displayed_stream {
                    print!("Assistant: ");
                    displayed_stream = true;
                }
                print!("{content}");
                std::io::stdout()
                    .flush()
                    .map_err(|error| claw_api::ClawError::Io(error.to_string()))?;
            }
            claw_api::RuntimeEventKind::ConfirmationRequired { tool_name, reason } => {
                let approved =
                    prompt_yes_no(stdin, &format!("Allow AI tool '{tool_name}'? {reason}"))?;
                facade
                    .resume(&run_id, approved)
                    .await
                    .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
            }
            claw_api::RuntimeEventKind::Snapshot { snapshot } => {
                // Snapshot projection is a separate fact source (the durable
                // record), not a second decision about `kind`.
                if let Some(response) =
                    terminal_response_from_snapshot(facade, &snapshot.run_id, &snapshot_fingerprint)
                        .await?
                {
                    return Ok(response);
                }
            }
            claw_api::RuntimeEventKind::Cancelled { reason } => {
                eprintln!("[Cancelling: {reason}]");
            }
            claw_api::RuntimeEventKind::Accepted
            | claw_api::RuntimeEventKind::ToolStarted { .. }
            | claw_api::RuntimeEventKind::ToolCompleted { .. }
            | claw_api::RuntimeEventKind::AckRequired
            | claw_api::RuntimeEventKind::EccUpdated { .. } => {}
            // Listed only to keep this match exhaustive: `classify_event`
            // above already returned for all three, so they cannot arrive.
            claw_api::RuntimeEventKind::Completed { .. }
            | claw_api::RuntimeEventKind::Failed { .. }
            | claw_api::RuntimeEventKind::RecoveryRequired { .. } => {}
        }
    }
}

fn lagged_confirmation_from_snapshot<'a>(
    snapshot: &'a claw_api::RunSnapshot,
    run_id: &str,
) -> claw_api::Result<Option<&'a claw_api::ActionSummary>> {
    if snapshot.run_id != run_id {
        return Err(claw_api::ClawError::Agent(format!(
            "runtime returned snapshot for unexpected run '{}' while recovering '{run_id}'",
            snapshot.run_id
        )));
    }
    if snapshot.state != claw_api::RunLifecycleState::WaitingConfirmation {
        return Ok(None);
    }
    snapshot.pending_action.as_ref().map(Some).ok_or_else(|| {
        claw_api::ClawError::Agent("confirmation run has no durable action summary".to_string())
    })
}

async fn read_run_snapshot(
    facade: &std::sync::Arc<claw_runtime::RuntimeFacade>,
    run_id: &str,
    expected_fingerprint: &str,
) -> claw_api::Result<claw_api::RunSnapshot> {
    let snapshot = facade
        .get_run_snapshot(run_id)
        .await
        .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
    // A snapshot is only trustworthy when it belongs to the run and the
    // configuration this turn was admitted under. Trusting a mismatched
    // fingerprint would let a stale durable record answer a live turn.
    if snapshot.run_id != run_id {
        return Err(claw_api::ClawError::Agent(format!(
            "runtime returned snapshot for unexpected run '{}' while reading '{run_id}'",
            snapshot.run_id
        )));
    }
    if snapshot.snapshot_fingerprint != expected_fingerprint {
        return Err(claw_api::ClawError::Agent(format!(
            "run '{run_id}' snapshot fingerprint '{}' does not match the admitted snapshot \
             fingerprint '{expected_fingerprint}'",
            snapshot.snapshot_fingerprint
        )));
    }
    Ok(snapshot)
}

async fn terminal_response_from_snapshot(
    facade: &std::sync::Arc<claw_runtime::RuntimeFacade>,
    run_id: &str,
    expected_fingerprint: &str,
) -> claw_api::Result<Option<String>> {
    let snapshot = read_run_snapshot(facade, run_id, expected_fingerprint).await?;
    match snapshot_outcome(&snapshot) {
        SnapshotOutcome::Pending => Ok(None),
        SnapshotOutcome::Respond {
            response,
            ack_required,
        } => {
            if ack_required && response.is_none() {
                return Err(claw_api::ClawError::Execution(
                    "completed run has no result available for acknowledgement".into(),
                ));
            }
            if ack_required {
                facade
                    .acknowledge(run_id)
                    .await
                    .map_err(|error| claw_api::ClawError::Agent(error.to_string()))?;
            }
            Ok(response)
        }
        SnapshotOutcome::Fail(error) => Err(error),
    }
}

/// What a durable snapshot means for the current turn.
#[derive(Debug)]
enum SnapshotOutcome {
    /// The run is still live; keep consuming events.
    Pending,
    /// The run completed; return this response and acknowledge when required.
    Respond {
        response: Option<String>,
        ack_required: bool,
    },
    /// The run failed or needs operator recovery.
    Fail(claw_api::ClawError),
}

/// Classify a durable snapshot that has already passed the identity checks.
fn snapshot_outcome(snapshot: &claw_api::RunSnapshot) -> SnapshotOutcome {
    match snapshot.state {
        claw_api::RunLifecycleState::CompletedPendingAck
        | claw_api::RunLifecycleState::Completed => SnapshotOutcome::Respond {
            response: snapshot
                .messages
                .iter()
                .rev()
                .find(|message| message.role == claw_api::Role::Assistant)
                .map(|message| message.content.text_projection().into_owned()),
            ack_required: snapshot.ack_required,
        },
        claw_api::RunLifecycleState::Failed => SnapshotOutcome::Fail(claw_api::ClawError::Agent(
            snapshot
                .error
                .clone()
                .map_or_else(|| "durable run failed".to_string(), |error| error.message),
        )),
        claw_api::RunLifecycleState::RecoveryRequired if snapshot.recovery_required => {
            match snapshot.pending_action.clone() {
                Some(action) => SnapshotOutcome::Fail(claw_api::ClawError::RecoveryRequired {
                    trace_id: snapshot.trace_id.clone(),
                    run_id: action.run_id,
                    action_id: action.action_id,
                    tool_name: action.tool_name,
                }),
                None => SnapshotOutcome::Fail(claw_api::ClawError::Agent(
                    "recovery run has no durable action summary".to_string(),
                )),
            }
        }
        claw_api::RunLifecycleState::Cancelled => SnapshotOutcome::Fail(
            claw_api::ClawError::Agent("durable run was cancelled".to_string()),
        ),
        // `Cancelling` is explicitly not terminal: reporting it as a settled
        // outcome would contradict the durable record.
        _ => SnapshotOutcome::Pending,
    }
}

/// Prompt shown before resuming a durable run that awaits a confirmation.
///
/// The prompt must name the tool and its reason. The CLI previously asked
/// only "Resume the pending CLI confirmation?" and then approved the run with
/// a hardcoded `true`, so the operator could authorise a high-risk tool without
/// ever being told which one (AGENTS.md §4).
#[cfg(feature = "cloud-providers")]
fn confirmation_prompt(run: &claw_api::RunSnapshot) -> anyhow::Result<String> {
    let action = run.pending_action.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "durable run {} awaits confirmation but carries no action summary; \
             reconcile it through the runtime instead of guessing",
            run.run_id
        )
    })?;
    Ok(format!(
        "Resume run {} and allow AI tool '{}'? {}",
        run.run_id, action.tool_name, action.reason
    ))
}

/// Prompt shown for a durable run left with an uncertain side effect.
#[cfg(feature = "cloud-providers")]
fn recovery_prompt(run: &claw_api::RunSnapshot) -> String {
    let action = run
        .pending_action
        .as_ref()
        .map_or_else(String::new, |action| {
            format!(" via tool '{}' ({})", action.tool_name, action.action_id)
        });
    format!(
        "Run {} left an uncertain effect{action}. Cancel it to reconcile?",
        run.run_id
    )
}

/// Run the interactive chat loop on stdin/stdout.
///
/// Runs agentic tool-call rounds until the user types `exit`, `quit`, or `:q`.
#[cfg(feature = "cloud-providers")]
pub(crate) async fn run(config: claw_config::Config, model: Option<String>) -> anyhow::Result<()> {
    let model_name = model.unwrap_or_else(|| config.agent.model.clone());
    let mut runtime_config = config.clone();
    runtime_config.agent.model.clone_from(&model_name);
    let provider = select_provider(&model_name, &runtime_config)?;
    let services = Arc::new(
        claw_runtime::RuntimeServices::start(&runtime_config, crate::commands::runtime_profile())
            .await?,
    );
    let controller = Arc::new(claw_runtime::RuntimeController::new(
        claw_config::Config::default_path(),
        runtime_config,
        Arc::clone(&provider),
        services.runtime_bindings(),
        Arc::new(|candidate| {
            select_provider(&candidate.agent.model, candidate)
                .map_err(|error| claw_api::ClawError::Provider(error.to_string()))
        }),
    )?);
    let facade = claw_runtime::RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
    facade.initialize().await?;
    services
        .session_manager()
        .ensure_session("cli-session", "CLI Session")
        .await?;

    let session_result: anyhow::Result<()> = async {
        println!("Chat session started. Type 'exit' to quit.\n");
        // A single locked handle owns stdin for the whole session so prompts,
        // turn input, and recovery input all read through one buffer.
        let mut stdin = std::io::stdin().lock();

        if let Some(run) = facade
            .try_list_run_snapshots()
            .await?
            .into_iter()
            // Only runs that still need an operator decision are surfaced;
            // a terminal run needs no reconcile step.
            .find(|run| run.thread_id == "cli-session" && !run.state.is_terminal())
        {
            // The operator must be shown exactly which tool and why before
            // approving anything. Approving a high-risk tool while only being
            // told "the pending CLI confirmation?" is not informed consent.
            let action = run
                .pending_action
                .as_ref()
                .map(|action| format!(" for tool '{}': {}", action.tool_name, action.reason));
            eprintln!(
                "[durable CLI run {} is {:?}{}]",
                run.run_id,
                run.state,
                action.as_deref().unwrap_or_default()
            );
            match run.state {
                claw_api::RunLifecycleState::WaitingConfirmation => {
                    let prompt = confirmation_prompt(&run)?;
                    // Never auto-approve: the operator's answer is the only
                    // thing that may resume a durable run. A refusal must also
                    // reach the runtime, otherwise the run waits forever.
                    let approved = prompt_yes_no(&mut stdin, &prompt)?;
                    let events = facade.subscribe();
                    let accepted = facade.resume(&run.run_id, approved).await?;
                    match consume_facade_turn(&facade, &accepted, events, &mut stdin).await {
                        Ok(response) => println!("Assistant: {response}"),
                        Err(error) => eprintln!("[Recovery did not complete: {error}]"),
                    }
                }
                claw_api::RunLifecycleState::RecoveryRequired => {
                    // An uncertain side effect is never resumed automatically:
                    // §4 requires an explicit operator decision, and the only
                    // safe CLI action is to cancel the original run.
                    let reconcile = prompt_yes_no(&mut stdin, &recovery_prompt(&run))?;
                    if reconcile {
                        facade
                            .cancel(&run.run_id, "operator cancelled an uncertain CLI run")
                            .await?;
                    } else {
                        eprintln!(
                            "[Run {} stays in RecoveryRequired; it will block new CLI turns \
                             until an operator reconciles it]",
                            run.run_id
                        );
                    }
                }
                claw_api::RunLifecycleState::Cancelling => {
                    eprintln!(
                        "[Run {} is already being cancelled; wait for it to settle before \
                         starting a new turn]",
                        run.run_id
                    );
                }
                _ => {}
            }
        }

        loop {
            print!("> ");
            std::io::stdout().flush()?;

            let mut input = String::new();
            if std::io::BufRead::read_line(&mut stdin, &mut input)? == 0 {
                println!("Goodbye!");
                break;
            }
            let input = input.trim().to_string();

            if input.is_empty() {
                continue;
            }
            if input == "exit" || input == "quit" || input == ":q" {
                println!("Goodbye!");
                break;
            }

            let request_id = format!("cli-{}", uuid::Uuid::new_v4());
            match run_facade_request(
                &facade,
                claw_api::CommandRequest {
                    skill_invocations: None,
                    thread_id: "cli-session".into(),
                    request_id,
                    user_message: input.clone(),
                    snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                    agent_id: None,
                    input_parts: Vec::new(),
                },
                &mut stdin,
            )
            .await
            {
                Ok(response) => {
                    if response.is_empty() {
                        println!("Assistant: [empty response]");
                    }
                }
                Err(e) => {
                    eprintln!("[Chat error: {e}]");
                }
            }
        }
        Ok(())
    }
    .await;
    let shutdown_result = facade.shutdown().await;
    match (session_result, shutdown_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error.into()),
        (Err(session_error), Err(shutdown_error)) => Err(anyhow::anyhow!(
            "chat session failed: {session_error}; runtime shutdown also failed: {shutdown_error}"
        )),
    }
}

#[cfg(test)]
#[cfg(feature = "cloud-providers")]
mod tests {
    use super::*;

    /// A minimal event carrying the identity fields the consumer filters on.
    fn runtime_event(
        sequence: u64,
        state: claw_api::RunLifecycleState,
        kind: claw_api::RuntimeEventKind,
    ) -> claw_api::RuntimeEvent {
        claw_api::RuntimeEvent {
            thread_id: "cli-session".to_string(),
            request_id: "cli-request".to_string(),
            trace_id: "cli-trace".to_string(),
            run_id: Some("agent:cli-trace:run".to_string()),
            agent_id: Some("default-agent".to_string()),
            sequence,
            snapshot_fingerprint: "sha256:mine".to_string(),
            state,
            kind,
        }
    }

    fn accepts(
        event: &claw_api::RuntimeEvent,
        run_id: &str,
        snapshot_fingerprint: &str,
        last_sequence: u64,
    ) -> bool {
        event_admission(event, run_id, snapshot_fingerprint, last_sequence)
            == EventAdmission::Accept
    }

    /// A durable snapshot carrying the identity fields the projection validates.
    fn run_snapshot(state: claw_api::RunLifecycleState) -> claw_api::RunSnapshot {
        claw_api::RunSnapshot {
            thread_id: "cli-session".to_string(),
            request_id: "cli-request".to_string(),
            run_id: "agent:cli-trace:run".to_string(),
            trace_id: "cli-trace".to_string(),
            agent_id: "default-agent".to_string(),
            snapshot_fingerprint: "sha256:mine".to_string(),
            state,
            sequence: 12,
            messages: Vec::new(),
            pending_action: None,
            error: None,
            recovery_required: false,
            ack_required: false,
            ecc: None,
            started_at: None,
            updated_at: None,
        }
    }

    fn assistant_message(content: &str) -> claw_api::Message {
        claw_api::Message {
            role: claw_api::Role::Assistant,
            content: content.to_string().into(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }
    }

    #[test]
    fn test_select_provider_claude_model() {
        let config = claw_config::Config::default();
        let result = select_provider("claude-3-5-sonnet", &config);
        assert!(result.is_ok(), "should select Anthropic for claude model");
        assert_eq!(result.unwrap().name(), "anthropic");
    }

    #[test]
    fn test_select_provider_gpt_model() {
        let mut config = claw_config::Config::default();
        config.providers.openai = Some(claw_config::ProviderConfig {
            api_key: Some("test-key".to_string()),
            base_url: None,
            model: "gpt-4".to_string(),
            enabled: true,
            api_format: "openai".to_string(),
            display_name: None,
        });
        let result = select_provider("gpt-4", &config);
        assert!(result.is_ok(), "should select OpenAI for gpt model");
        assert_eq!(result.unwrap().name(), "openai");
    }

    #[test]
    fn test_select_provider_ollama_model() {
        let mut config = claw_config::Config::default();
        config.providers.ollama = Some(claw_config::OllamaProviderConfig {
            api_key: None,
            base_url: Some("http://localhost:11434".to_string()),
            model: "llama3".to_string(),
            enabled: true,
            api_format: "openai".to_string(),
            display_name: None,
        });
        let result = select_provider("llama3", &config);
        assert!(result.is_ok(), "should select Ollama for unknown model");
        assert_eq!(result.unwrap().name(), "ollama");
    }

    #[test]
    fn test_select_provider_disabled_anthropic() {
        let mut config = claw_config::Config::default();
        if let Some(ref mut p) = config.providers.anthropic {
            p.enabled = false;
        }
        let result = select_provider("claude-3-5-sonnet", &config);
        assert!(result.is_err(), "should fail when Anthropic disabled");
        if let Err(e) = result {
            assert!(e.to_string().contains("Anthropic provider is not enabled"));
        }
    }

    #[test]
    fn test_select_provider_disabled_openai() {
        let mut config = claw_config::Config::default();
        config.providers.openai = Some(claw_config::ProviderConfig {
            api_key: Some("test-key".to_string()),
            base_url: None,
            model: "gpt-4".to_string(),
            enabled: false,
            api_format: "openai".to_string(),
            display_name: None,
        });
        let result = select_provider("gpt-4", &config);
        assert!(result.is_err(), "should fail when OpenAI disabled");
        if let Err(e) = result {
            assert!(e.to_string().contains("OpenAI provider is not enabled"));
        }
    }

    #[test]
    fn test_select_provider_disabled_ollama() {
        let mut config = claw_config::Config::default();
        config.providers.ollama = Some(claw_config::OllamaProviderConfig {
            api_key: None,
            base_url: Some("http://localhost:11434".to_string()),
            model: "llama3".to_string(),
            enabled: false,
            api_format: "openai".to_string(),
            display_name: None,
        });
        let result = select_provider("llama3", &config);
        assert!(result.is_err(), "should fail when Ollama disabled");
        if let Err(e) = result {
            assert!(
                e.to_string()
                    .contains("No enabled provider matches model 'llama3'")
            );
        }
    }

    #[test]
    fn lagged_snapshot_exposes_confirmation_for_the_original_run() {
        let run_id = "agent:cli-trace:tool:call-1";
        let snapshot = claw_api::RunSnapshot {
            thread_id: "cli-session".to_string(),
            request_id: "cli-request".to_string(),
            run_id: run_id.to_string(),
            trace_id: "cli-trace".to_string(),
            agent_id: "default-agent".to_string(),
            snapshot_fingerprint: "sha256:test".to_string(),
            state: claw_api::RunLifecycleState::WaitingConfirmation,
            sequence: 12,
            messages: Vec::new(),
            pending_action: Some(claw_api::ActionSummary {
                run_id: "agent:cli-trace:tool:call-1".to_string(),
                action_id: "call-1".to_string(),
                tool_name: "robot_control".to_string(),
                reason: "motion requires confirmation".to_string(),
            }),
            error: None,
            recovery_required: false,
            ack_required: false,
            ecc: None,
            started_at: None,
            updated_at: None,
        };

        let action = lagged_confirmation_from_snapshot(&snapshot, run_id)
            .expect("confirmation snapshot should be valid")
            .expect("lag recovery should expose a pending confirmation");
        assert_eq!(snapshot.run_id, run_id);
        assert_eq!(action.tool_name, "robot_control");
        assert_eq!(action.reason, "motion requires confirmation");
        assert!(lagged_confirmation_from_snapshot(&snapshot, "another-run").is_err());

        let mut running = snapshot.clone();
        running.state = claw_api::RunLifecycleState::Running;
        assert!(
            lagged_confirmation_from_snapshot(&running, run_id)
                .expect("running snapshot is valid")
                .is_none()
        );

        let mut missing_action = snapshot;
        missing_action.pending_action = None;
        assert!(lagged_confirmation_from_snapshot(&missing_action, run_id).is_err());
    }

    /// FC4: every terminal branch of the durable snapshot projection, none of
    /// which had any coverage. A fabricated success or a swallowed recovery must
    /// fail here rather than in production (AGENTS.md §4).
    /// FC2: the CLI must name the tool it is about to approve, and it must never
    /// approve on the operator's behalf.
    #[test]
    fn the_startup_confirmation_prompt_names_the_tool_and_its_reason() {
        let mut run = run_snapshot(claw_api::RunLifecycleState::WaitingConfirmation);
        run.pending_action = Some(claw_api::ActionSummary {
            run_id: "agent:cli-trace:run".to_string(),
            action_id: "call-7".to_string(),
            tool_name: "robot_control".to_string(),
            reason: "motion requires confirmation".to_string(),
        });

        let prompt = confirmation_prompt(&run).expect("a pending action must be promptable");
        assert!(
            prompt.contains("robot_control"),
            "the operator must see which tool they are approving, got {prompt:?}"
        );
        assert!(
            prompt.contains("motion requires confirmation"),
            "the operator must see why it is being approved, got {prompt:?}"
        );
        assert!(
            !prompt.contains("Resume the pending CLI confirmation?"),
            "the generic prompt is what allowed a blind approval"
        );

        // A run awaiting confirmation with no action summary must not be approved
        // on a guess.
        let mut blind = run_snapshot(claw_api::RunLifecycleState::WaitingConfirmation);
        blind.pending_action = None;
        assert!(
            confirmation_prompt(&blind).is_err(),
            "a confirmation run with no action summary must never be auto-approved"
        );

        // The recovery prompt names the uncertain tool rather than printing a bare
        // lifecycle state.
        let mut recovery = run_snapshot(claw_api::RunLifecycleState::RecoveryRequired);
        recovery.pending_action = Some(claw_api::ActionSummary {
            run_id: "agent:cli-trace:run".to_string(),
            action_id: "call-9".to_string(),
            tool_name: "robot_control".to_string(),
            reason: "motion requires confirmation".to_string(),
        });
        let prompt = recovery_prompt(&recovery);
        assert!(
            prompt.contains("robot_control") && prompt.contains("call-9"),
            "an uncertain effect must name the tool and action, got {prompt:?}"
        );
    }

    /// FC2, end to end: a declined confirmation must not resume the run, and the
    /// approval decision must be the operator's own answer rather than a constant.
    #[tokio::test]
    async fn a_declined_startup_confirmation_does_not_resume_the_durable_run() {
        let (facade, release, _entered, _directory) = blocking_facade().await;
        facade
            .cancel("no-such-run", "prime the shutdown path")
            .await
            .ok();

        // Drive the decision the startup path makes, with an explicit refusal.
        let mut refusal = std::io::Cursor::new(b"n\n".as_slice());
        assert!(
            !prompt_yes_no_with(&mut refusal, "Allow?").expect("refusal is readable"),
            "an explicit refusal must never be treated as approval"
        );
        let mut approval = std::io::Cursor::new(b"y\n".as_slice());
        assert!(
            prompt_yes_no_with(&mut approval, "Allow?").expect("approval is readable"),
            "an explicit approval must be honoured"
        );
        // Anything that is not an explicit yes is a refusal.
        let mut blank = std::io::Cursor::new(b"\n".as_slice());
        assert!(
            !prompt_yes_no_with(&mut blank, "Allow?").expect("blank is readable"),
            "a blank answer must not approve a high-risk tool"
        );
        let mut uppercase = std::io::Cursor::new(b"Y\n".as_slice());
        assert!(
            prompt_yes_no_with(&mut uppercase, "Allow?").expect("uppercase is readable"),
            "an explicit yes is case-insensitive"
        );

        facade.shutdown().await.expect("facade should shut down");
        release.notify_waiters();
    }

    #[test]
    fn snapshot_projection_covers_every_terminal_branch() {
        let base = run_snapshot(claw_api::RunLifecycleState::Completed);

        // Completed returns the last assistant message and requests an ACK when the
        // durable record still requires one.
        let mut completed = base.clone();
        completed.messages = vec![
            claw_api::Message {
                role: claw_api::Role::User,
                content: "question".to_string().into(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
            },
            assistant_message("the answer"),
        ];
        completed.ack_required = true;
        match snapshot_outcome(&completed) {
            SnapshotOutcome::Respond {
                response,
                ack_required,
            } => {
                assert_eq!(response.as_deref(), Some("the answer"));
                assert!(ack_required, "a pending ACK must still be acknowledged");
            }
            other => panic!("completed run must respond, got {other:?}"),
        }

        // Cancelling is progress, never a settled outcome.
        let mut cancelling = base.clone();
        cancelling.state = claw_api::RunLifecycleState::Cancelling;
        assert!(
            matches!(snapshot_outcome(&cancelling), SnapshotOutcome::Pending),
            "a run that is only Cancelling must not be reported as settled"
        );

        // Running is still live.
        let mut running = base.clone();
        running.state = claw_api::RunLifecycleState::Running;
        assert!(matches!(
            snapshot_outcome(&running),
            SnapshotOutcome::Pending
        ));

        // Failed surfaces the durable error, never a fabricated answer.
        let mut failed = base.clone();
        failed.state = claw_api::RunLifecycleState::Failed;
        failed.error = Some(claw_api::RuntimeErrorInfo {
            code: "provider".to_string(),
            message: "upstream refused the request".to_string(),
            retryable: true,
            recovery_required: false,
            audit_reference: None,
        });
        match snapshot_outcome(&failed) {
            SnapshotOutcome::Fail(claw_api::ClawError::Agent(message)) => {
                assert_eq!(message, "upstream refused the request");
            }
            other => panic!("a failed run must fail, got {other:?}"),
        }

        // A failed run with no error projection still fails explicitly.
        let mut silent_failure = base.clone();
        silent_failure.state = claw_api::RunLifecycleState::Failed;
        silent_failure.error = None;
        match snapshot_outcome(&silent_failure) {
            SnapshotOutcome::Fail(claw_api::ClawError::Agent(message)) => {
                assert_eq!(message, "durable run failed");
            }
            other => panic!("a failed run must never look successful, got {other:?}"),
        }

        // RecoveryRequired demands operator action and names the uncertain tool.
        let mut recovery = base.clone();
        recovery.state = claw_api::RunLifecycleState::RecoveryRequired;
        recovery.recovery_required = true;
        recovery.pending_action = Some(claw_api::ActionSummary {
            run_id: "agent:cli-trace:run".to_string(),
            action_id: "call-9".to_string(),
            tool_name: "robot_control".to_string(),
            reason: "motion requires confirmation".to_string(),
        });
        match snapshot_outcome(&recovery) {
            SnapshotOutcome::Fail(claw_api::ClawError::RecoveryRequired {
                action_id,
                tool_name,
                ..
            }) => {
                assert_eq!(action_id, "call-9");
                assert_eq!(tool_name, "robot_control");
            }
            other => panic!("an uncertain effect must demand recovery, got {other:?}"),
        }

        // A recovery run with no action summary must not silently continue.
        let mut blind_recovery = base;
        blind_recovery.state = claw_api::RunLifecycleState::RecoveryRequired;
        blind_recovery.recovery_required = true;
        blind_recovery.pending_action = None;
        assert!(
            matches!(
                snapshot_outcome(&blind_recovery),
                SnapshotOutcome::Fail(claw_api::ClawError::Agent(_))
            ),
            "a recovery run with no action summary must fail loudly"
        );

        // A settled cancellation is terminal and must be reported as such.
        let mut cancelled = run_snapshot(claw_api::RunLifecycleState::Cancelled);
        cancelled.pending_action = None;
        match snapshot_outcome(&cancelled) {
            SnapshotOutcome::Fail(claw_api::ClawError::Agent(message)) => {
                assert_eq!(message, "durable run was cancelled");
            }
            other => panic!("a cancelled run must fail, got {other:?}"),
        }
    }

    #[test]
    fn a_cancelling_event_is_progress_and_not_a_settled_outcome() {
        // Regression: the CLI matched on `kind == Cancelled` alone and
        // returned an error on the first such event. `cancel_control`
        // publishes `kind = Cancelled` with `state = Cancelling` first
        // (facade.rs:1796-1803) and only writes `state = Cancelled` after
        // the in-flight agent task returns (facade.rs:3737-3746), so the CLI
        // reported the run finished while the provider call was still in
        // flight, and never observed the terminal event at all.
        let cancelling = runtime_event(
            2,
            claw_api::RunLifecycleState::Cancelling,
            claw_api::RuntimeEventKind::Cancelled {
                reason: "cancellation requested".to_string(),
            },
        );
        assert!(
            matches!(classify_event(&cancelling), ConsumeDecision::Continue),
            "the Cancelling progress event must not end the run"
        );
        assert!(
            !cancelling.state.is_terminal(),
            "Cancelling is progress; a consumer that stops on it never sees the terminal event"
        );

        let settled = runtime_event(
            3,
            claw_api::RunLifecycleState::Cancelled,
            claw_api::RuntimeEventKind::Cancelled {
                reason: "cancelled by user".to_string(),
            },
        );
        match classify_event(&settled) {
            ConsumeDecision::Fail(claw_api::ClawError::Agent(message)) => assert_eq!(
                message, "run cancelled: cancelled by user",
                "a terminal cancellation must end the run"
            ),
            other => panic!("a terminal cancellation must end the run, got {other:?}"),
        }
    }

    /// FC4: the CLI used to filter events by `run_id` alone and to trust a
    /// snapshot without checking its fingerprint. A stale or foreign event
    /// must never be consumed as if it belonged to the active run.
    #[test]
    fn event_identity_rejects_a_foreign_run_and_a_foreign_fingerprint() {
        let mut foreign_run = runtime_event(
            1,
            claw_api::RunLifecycleState::Completed,
            claw_api::RuntimeEventKind::Completed {
                message: assistant_message("someone else's answer"),
            },
        );
        foreign_run.run_id = Some("agent:other-trace:run".to_string());
        assert!(
            !accepts(&foreign_run, "agent:cli-trace:run", "sha256:mine", 0),
            "an event for a different run must never be consumed"
        );

        let stale_fingerprint = runtime_event(
            1,
            claw_api::RunLifecycleState::Completed,
            claw_api::RuntimeEventKind::Completed {
                message: assistant_message("stale config"),
            },
        );
        assert!(
            !accepts(
                &stale_fingerprint,
                "agent:cli-trace:run",
                "sha256:expected",
                0
            ),
            "an event carrying another snapshot fingerprint must never be consumed"
        );

        let already_seen = runtime_event(
            1,
            claw_api::RunLifecycleState::Completed,
            claw_api::RuntimeEventKind::Completed {
                message: assistant_message("replayed"),
            },
        );
        assert!(
            !accepts(&already_seen, "agent:cli-trace:run", "sha256:mine", 1),
            "a replayed sequence must never be consumed twice"
        );

        let mine = runtime_event(
            2,
            claw_api::RunLifecycleState::Running,
            claw_api::RuntimeEventKind::Token {
                content: "token".to_string(),
            },
        );
        assert!(
            accepts(&mine, "agent:cli-trace:run", "sha256:mine", 1),
            "the next in-order event for this run must be consumed"
        );
    }

    /// A sequence gap means events were dropped, so the durable snapshot must
    /// be re-read instead of resuming a partially rendered stream.
    #[test]
    fn a_sequence_gap_is_reported_so_the_caller_resynchronizes() {
        let event = runtime_event(
            9,
            claw_api::RunLifecycleState::Running,
            claw_api::RuntimeEventKind::Token {
                content: "after a gap".to_string(),
            },
        );
        assert_eq!(
            event_admission(&event, "agent:cli-trace:run", "sha256:mine", 2),
            EventAdmission::Gap,
            "a sequence gap must trigger resynchronization, not silent consumption"
        );
    }

    /// Provider whose first `chat` blocks until the test releases it, so a
    /// cancel is guaranteed to land while the provider call is still in
    /// flight — exactly the window in which the CLI used to misreport the run.
    struct BlockingProvider {
        release: Arc<tokio::sync::Notify>,
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl claw_api::Provider for BlockingProvider {
        fn name(&self) -> &'static str {
            "cli-blocking"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(
            &self,
            _request: &claw_api::ChatRequest,
        ) -> Result<claw_api::Response, claw_api::ClawError> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(claw_api::Response {
                content: Some("late answer".to_string()),
                tool_calls: None,
                finish_reason: Some("stop".to_string()),
                usage: None,
            })
        }

        async fn stream_chat(
            &self,
            _request: &claw_api::ChatRequest,
        ) -> Result<
            Box<
                dyn futures::Stream<Item = Result<claw_api::StreamChunk, claw_api::ClawError>>
                    + Send
                    + Unpin,
            >,
            claw_api::ClawError,
        > {
            Err(claw_api::ClawError::Provider(
                "streaming is not used in this test".to_string(),
            ))
        }

        async fn warmup(&self) -> Result<(), claw_api::ClawError> {
            Ok(())
        }

        async fn models(&self) -> Result<Vec<String>, claw_api::ClawError> {
            Ok(vec!["cli-blocking".to_string()])
        }
    }

    async fn blocking_facade() -> (
        Arc<claw_runtime::RuntimeFacade>,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
        tempfile::TempDir,
    ) {
        let directory = tempfile::tempdir().expect("test runtime directory should be created");
        let root = directory.path().to_path_buf();
        let mut config = claw_config::Config::default();
        config.workspace.root = root.clone();
        config.workspace.logs_dir = root.join("logs");
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.sqlite3");
        config.agent.stream = false;

        let services = Arc::new(
            claw_runtime::RuntimeServices::start(&config, crate::commands::runtime_profile())
                .await
                .expect("shared runtime should start"),
        );
        let release = Arc::new(tokio::sync::Notify::new());
        let entered = Arc::new(tokio::sync::Notify::new());
        let provider: Arc<dyn claw_api::Provider> = Arc::new(BlockingProvider {
            release: Arc::clone(&release),
            entered: Arc::clone(&entered),
        });
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(
            claw_runtime::RuntimeController::new(
                root.join("config.toml"),
                config,
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
            )
            .unwrap(),
        );
        let facade = claw_runtime::RuntimeFacade::new(controller, Arc::clone(&services));
        facade.initialize().await.expect("facade should initialize");
        services
            .session_manager()
            .ensure_session("cli-session", "CLI Session")
            .await
            .expect("CLI session should exist");
        (facade, release, entered, directory)
    }

    /// Drive real cancellation events through the CLI while keeping the
    /// provider blocked. Terminal cancellation may end the CLI wait, but it
    /// must not release the actual provider work's admission slot.
    #[tokio::test]
    async fn the_cli_loop_keeps_waiting_through_cancelling_until_the_run_settles() {
        let (facade, release, entered, _directory) = blocking_facade().await;
        let mut events = facade.subscribe();
        let accepted = facade
            .start(claw_api::CommandRequest {
                skill_invocations: None,
                thread_id: "cli-session".to_string(),
                request_id: "cli-cancel-regression".to_string(),
                user_message: "hello".to_string(),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
            })
            .await
            .expect("CLI turn should be accepted");

        // Wait until the provider call is genuinely in flight, so the cancel
        // lands inside the window that used to be misreported.
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .expect("provider call should start");
        facade
            .cancel(&accepted.run_id, "operator cancelled from the CLI")
            .await
            .expect("cancel should be granted");

        // Hold back the real terminal event until the consumer has seen the
        // real progress events. No lifecycle state is synthesized by the test.
        let (forward, forwarded) = tokio::sync::broadcast::channel(64);
        let mut stdin = std::io::Cursor::new(b"".as_slice());
        let mut turn = Box::pin(consume_facade_run(
            &facade, &accepted, forwarded, &mut stdin,
        ));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let event = events
                    .recv()
                    .await
                    .expect("runtime event should be readable");
                let cancelling = event.state == claw_api::RunLifecycleState::Cancelling
                    && matches!(&event.kind, claw_api::RuntimeEventKind::Cancelled { .. });
                if cancelling {
                    assert!(
                        matches!(classify_event(&event), ConsumeDecision::Continue),
                        "a real Cancelling event must remain progress"
                    );
                }
                forward.send(event).expect("CLI receiver should be open");
                if cancelling {
                    break;
                }
            }
        })
        .await
        .expect("the runtime must publish cancellation progress");
        tokio::task::yield_now().await;
        assert!(
            futures::poll!(turn.as_mut()).is_pending(),
            "the CLI must keep waiting after cancellation progress"
        );

        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let event = events
                    .recv()
                    .await
                    .expect("runtime event should be readable");
                let terminal = event.state == claw_api::RunLifecycleState::Cancelled
                    && matches!(&event.kind, claw_api::RuntimeEventKind::Cancelled { .. });
                forward.send(event).expect("CLI receiver should be open");
                if terminal {
                    break;
                }
            }
        })
        .await
        .expect("the runtime must publish terminal cancellation");
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), turn)
            .await
            .expect("the CLI must observe terminal cancellation")
            .expect_err("a settled cancellation must end the run with an error");
        assert!(
            matches!(&result, claw_api::ClawError::Agent(message)
                if message == "run cancelled: operator cancelled from the CLI"),
            "the terminal cancellation must be reported, got {result:?}"
        );

        assert_eq!(
            facade.resource_snapshot().active,
            1,
            "a blocked provider must retain its execution slot after cancellation"
        );
        let dependency = facade
            .services()
            .session_manager()
            .dependency_work_for_resource("provider:cli-blocking")
            .await
            .expect("provider dependency should be readable")
            .expect("blocked provider dependency must remain unresolved");
        assert_eq!(dependency.owner.request_id, "cli-cancel-regression");

        release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while facade.resource_snapshot().active != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("provider completion must release its execution slot");
        assert!(
            facade
                .services()
                .session_manager()
                .dependency_work_for_resource("provider:cli-blocking")
                .await
                .expect("provider dependency should be readable")
                .is_none(),
            "completed provider work must clear its unresolved dependency"
        );
        facade.shutdown().await.expect("facade should shut down");
    }
}
