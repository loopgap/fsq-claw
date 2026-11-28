//! Skill dispatch must share the facade's immutable identity and actual budget.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, FunctionCall, Provider, ProviderCapabilities,
    ProviderRequestContext, Response, Role, RuntimeEventKind, StreamChunk, TaskBudget, Tool,
    ToolCall, ToolCompletionEvidence, ToolExecutionContext, ToolLocalWorkLifetime, ToolOutput,
    ToolRecoveryCapabilities, ToolSemantics,
};
use claw_config::Config;
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices};
use serde_json::{Value, json};

struct Echo(
    Arc<AtomicUsize>,
    std::path::PathBuf,
    bool,
    bool,
    &'static str,
);

#[async_trait]
impl Tool for Echo {
    fn name(&self) -> &str {
        "scope_echo"
    }
    fn description(&self) -> &str {
        "Record the trusted execution identity"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    fn requires_confirmation(&self) -> bool {
        self.2
    }
    fn semantics(&self) -> ToolSemantics {
        ToolSemantics {
            read_only: !self.3,
            idempotent: !self.3,
            destructive: false,
            external_side_effect: self.3,
            safety_action: false,
        }
    }
    fn recovery_capabilities_for(&self, _: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: ToolCompletionEvidence::ExecutionFinished,
            ..ToolRecoveryCapabilities::default()
        }
    }
    async fn execute(&self, _: Value) -> claw_api::Result<String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(ClawError::PermissionDenied(
            "trusted context required".into(),
        ))
    }
    async fn execute_output_with_context(
        &self,
        _: Value,
        context: &ToolExecutionContext,
    ) -> claw_api::Result<ToolOutput> {
        self.0.fetch_add(1, Ordering::SeqCst);
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&self.1)
            .read_only(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let parent = format!("agent:{}:tool:{}", context.trace_id, self.4);
        let (data,): (Vec<u8>,) = sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
            .bind(parent)
            .fetch_one(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let checkpoint: Value = serde_json::from_slice(&data).unwrap();
        assert!(
            checkpoint["state"]["skill_plan"].is_object(),
            "leaf executed before its plan was durable"
        );
        Ok(ToolOutput::text(
            json!({"trace":context.trace_id,
            "snapshot":context.snapshot_fingerprint,"run":context.run_id})
            .to_string(),
        ))
    }
}

struct Selector {
    calls: AtomicUsize,
    invocations: Value,
    disabled_leaf: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirmation {
    NotRequired,
    Approve,
    ApproveEffect,
    Reject,
    RejectEffect,
    Cancel,
}

#[async_trait]
impl Provider for Selector {
    fn name(&self) -> &'static str {
        "skill-scope-test"
    }
    fn capabilities(&self) -> ProviderCapabilities {
        let mut capabilities = ProviderCapabilities::text_only();
        capabilities.tools = true;
        capabilities.limitation_reasons.tools = None;
        capabilities
    }
    fn supports_bounded_io(&self) -> bool {
        true
    }
    fn supports_request_cancellation(&self) -> bool {
        true
    }
    async fn is_available(&self) -> bool {
        panic!("passive diagnostics must not contact the provider")
    }
    async fn chat_with_context(
        &self,
        request: &ChatRequest,
        context: &ProviderRequestContext,
    ) -> claw_api::Result<Response> {
        assert!(Instant::now() < context.deadline);
        assert!(serde_json::to_vec(request).unwrap().len() <= context.max_request_bytes);
        let response = self.chat(request).await?;
        assert!(serde_json::to_vec(&response).unwrap().len() <= context.max_response_bytes);
        Ok(response)
    }
    async fn chat(&self, request: &ChatRequest) -> claw_api::Result<Response> {
        let (content, tool_calls) = if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            if self.disabled_leaf {
                let tools = request.tools.as_ref().unwrap();
                assert!(tools.iter().any(|tool| tool.function.name == "skill_run"));
                assert!(!tools.iter().any(|tool| tool.function.name == "scope_echo"));
            }
            (
                None,
                Some(vec![ToolCall {
                    id: "select-scope".into(),
                    function: FunctionCall {
                        name: "skill_run".into(),
                        arguments: json!({"invocations": self.invocations}).to_string(),
                    },
                }]),
            )
        } else {
            let output = request
                .messages
                .iter()
                .find(|message| message.role == Role::Tool)
                .ok_or_else(|| ClawError::Provider("skill output missing".into()))?;
            if self.disabled_leaf {
                assert_eq!(output.tool_call_id.as_deref(), Some("select-scope"));
                let claw_api::MessageContent::Tool(result) = &output.content else {
                    panic!("profile rejection lost its structured tool result: {output:?}");
                };
                assert!(result.is_error);
                assert!(result.text_projection().contains(
                    "Permission denied: skill step 'scope_echo' is disabled by the original skill or agent profile"
                ));
            }
            (Some(output.content.text_projection().into_owned()), None)
        };
        Ok(Response {
            content,
            tool_calls,
            finish_reason: Some("stop".into()),
            usage: None,
        })
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider("streaming is not used".into()))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(vec![self.name().into()])
    }
}

async fn exercise_request(
    steps: usize,
    invocations: Value,
    confirmation: Confirmation,
    single_lane: bool,
) -> (String, usize, usize) {
    exercise_request_mode(steps, invocations, confirmation, single_lane, false).await
}

async fn exercise_request_mode(
    steps: usize,
    invocations: Value,
    confirmation: Confirmation,
    single_lane: bool,
    explicit: bool,
) -> (String, usize, usize) {
    exercise_with_guidance(
        steps,
        invocations,
        confirmation,
        single_lane,
        explicit,
        claw_api::skill::SkillGuidance::Structured,
    )
    .await
}

async fn exercise_with_guidance(
    steps: usize,
    invocations: Value,
    confirmation: Confirmation,
    single_lane: bool,
    explicit: bool,
    guidance: claw_api::skill::SkillGuidance,
) -> (String, usize, usize) {
    exercise_with_profile(
        steps,
        invocations,
        confirmation,
        single_lane,
        explicit,
        guidance,
        false,
    )
    .await
}

async fn exercise_with_profile(
    steps: usize,
    invocations: Value,
    confirmation: Confirmation,
    single_lane: bool,
    explicit: bool,
    guidance: claw_api::skill::SkillGuidance,
    disabled_leaf: bool,
) -> (String, usize, usize) {
    let call_id = if explicit {
        "explicit-skill"
    } else {
        "select-scope"
    };
    let confirm_leaf = confirmation != Confirmation::NotRequired;
    let root = tempfile::tempdir().unwrap();
    let skill = root.path().join("skills/scope");
    std::fs::create_dir_all(&skill).unwrap();
    let definitions = "    - action: scope_echo\n      args: {}\n".repeat(steps);
    std::fs::write(skill.join("SKILL.md"), format!(
        "---\nname: scope\ndescription: echo trusted identity\nallowed_tools: [scope_echo]\ninput_schema:\n  type: object\n  properties:\n    speed:\n      type: number\n      minimum: -0.25\n      maximum: 0.25\n  additionalProperties: false\nexecution:\n  steps:\n{definitions}---\nRun the fixed steps.")).unwrap();
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.db");
    config.agent.stream = false;
    config.agent.max_tokens = 512;
    config.agent.skill_guidance = guidance;
    if single_lane {
        config.tools.max_concurrency = 1;
    }
    // Two ordinary tool claims plus the existing two recovery claims.
    config.runtime.resources.run.max_tool_calls = if confirm_leaf { 6 } else { 4 };
    config
        .extensions
        .skills
        .push(claw_config::SkillSourceConfig {
            path: skill,
            required: true,
            timeout_ms: None,
        });
    let calls = Arc::new(AtomicUsize::new(0));
    let services = Arc::new(
        RuntimeServices::start_with_tools(
            &config,
            RuntimeProfile::EmbeddedAgent,
            vec![Arc::new(Echo(
                calls.clone(),
                root.path().join("runtime/graph-checkpoints.db"),
                confirm_leaf,
                matches!(
                    confirmation,
                    Confirmation::ApproveEffect | Confirmation::RejectEffect
                ),
                call_id,
            ))],
        )
        .await
        .unwrap(),
    );
    let provider = Arc::new(Selector {
        calls: AtomicUsize::new(0),
        invocations: invocations.clone(),
        disabled_leaf,
    });
    let factory = provider.clone();
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config.clone(),
            provider.clone(),
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory.clone())),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await.unwrap();
    if disabled_leaf {
        let mut profile = claw_runtime::AgentToolProfile::all();
        profile.disabled_tools.insert("scope_echo".into());
        let proposal = facade
            .propose_agent_tool_profile("default-agent", profile.clone(), "test-operator")
            .await
            .unwrap();
        facade
            .review_governance_change(
                &proposal.proposal_id,
                claw_api::GovernanceDecision::Approve,
                "test-reviewer",
            )
            .await
            .unwrap();
        facade
            .apply_approved_agent_tool_profile(
                &proposal.proposal_id,
                "default-agent",
                profile.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            facade.agent_tool_profile("default-agent").await.unwrap(),
            profile
        );
        let persisted = services
            .session_manager()
            .get_agent("default-agent")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(persisted.tool_profile, profile);
    }
    let diagnostics = facade.projections().diagnostics().await;
    assert_eq!(diagnostics.provider_available, None);
    assert_eq!(diagnostics.storage.as_ref().unwrap().media_file_bytes, 0);
    assert_eq!(
        diagnostics.maintenance.as_ref().unwrap().attempts,
        facade.maintenance_status().attempts
    );
    if explicit {
        let original_invocations: Vec<claw_api::SkillInvocation> =
            serde_json::from_value(invocations.clone()).unwrap();
        let preview = facade
            .preview_skills("default-agent", &original_invocations)
            .await
            .unwrap();
        assert_eq!(
            preview.snapshot_fingerprint,
            facade.current_snapshot().fingerprint
        );
        assert_eq!(preview.invocations[0].steps.len(), steps);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            services
                .session_manager()
                .count_outstanding_requests("runtime")
                .await
                .unwrap(),
            0
        );
        assert!(
            facade
                .preview_skills("missing-agent", &original_invocations)
                .await
                .is_err()
        );
    }
    services
        .session_manager()
        .ensure_session("scope-thread", "Scope")
        .await
        .unwrap();
    let budget = TaskBudget::new(config.runtime.resources.clone(), Instant::now()).unwrap();
    let fingerprint = facade.current_snapshot().fingerprint.clone();
    let mut events = facade.subscribe();
    let request = CommandRequest {
        skill_invocations: if explicit {
            Some(serde_json::from_value(invocations).unwrap())
        } else {
            None
        },
        thread_id: "scope-thread".into(),
        request_id: "scope-request".into(),
        user_message: "execute scope skill".into(),
        snapshot_fingerprint: fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    };
    let accepted = facade
        .start_with_budget(request.clone(), budget.clone())
        .await
        .unwrap();
    let mut confirmation_seen = false;
    let outcome = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let event = events.recv().await.unwrap();
            match event.kind {
                RuntimeEventKind::Completed { message } => break Ok(message.content),
                RuntimeEventKind::Failed { error } => {
                    break Err(format!("skill failed: {error:?}"));
                }
                RuntimeEventKind::RecoveryRequired { .. } => {
                    break Err("skill unexpectedly became uncertain".into());
                }
                RuntimeEventKind::ConfirmationRequired { .. } => {
                    assert!(confirm_leaf, "unexpected confirmation");
                    assert!(calls.load(Ordering::SeqCst) < steps);
                    confirmation_seen = true;
                    match confirmation {
                        Confirmation::Approve | Confirmation::ApproveEffect => {
                            facade.resume(&accepted.run_id, true).await.unwrap();
                        }
                        Confirmation::Reject | Confirmation::RejectEffect => {
                            facade.resume(&accepted.run_id, false).await.unwrap();
                        }
                        Confirmation::Cancel => {
                            facade
                                .cancel(&accepted.run_id, "cancel waiting skill")
                                .await
                                .unwrap();
                        }
                        Confirmation::NotRequired => unreachable!(),
                    }
                }
                RuntimeEventKind::Cancelled { .. }
                    if event.state == claw_api::RunLifecycleState::Cancelled =>
                {
                    break Ok("cancelled".into());
                }
                _ => {}
            }
        }
    })
    .await;
    let output = match outcome {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            facade.shutdown().await.unwrap();
            panic!("{error}");
        }
        Err(error) => {
            facade
                .cancel(&accepted.run_id, "test observation deadline")
                .await
                .unwrap();
            facade.shutdown().await.unwrap();
            panic!("skill observation timed out after draining runtime: {error}");
        }
    };
    let before_diagnostics = budget.snapshot();
    let diagnostics = facade
        .run_diagnostics(&accepted.run_id, None)
        .await
        .unwrap();
    assert_eq!(diagnostics.snapshot_fingerprint, fingerprint);
    assert!(
        diagnostics
            .actions
            .iter()
            .all(|action| action.parent_run_id == accepted.run_id)
    );
    if let Some(live) = &diagnostics.budget {
        assert_eq!(live.usage.tool_calls, before_diagnostics.usage.tool_calls);
    } else {
        assert_eq!(
            output.text_projection(),
            "cancelled",
            "live consumption is unavailable only after the run control retired"
        );
        assert!(diagnostics.cancelled);
    }
    assert_eq!(
        budget.snapshot().usage.provider_calls,
        before_diagnostics.usage.provider_calls
    );
    assert_eq!(
        budget.snapshot().usage.tool_calls,
        before_diagnostics.usage.tool_calls
    );
    assert_eq!(
        diagnostics.persisted_budget.as_ref().unwrap().deadline_utc,
        budget.checkpoint().unwrap().deadline_utc
    );
    assert!(
        facade
            .run_diagnostics(&accepted.run_id, Some(&"x".repeat(257)))
            .await
            .is_err()
    );
    assert_eq!(
        confirmation_seen, confirm_leaf,
        "skill returned without the required confirmation: {output}"
    );
    if calls.load(Ordering::SeqCst) > 0 || disabled_leaf {
        let parent_run = format!("agent:{}:tool:{call_id}", accepted.trace_id);
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(root.path().join("runtime/graph-checkpoints.db"))
            .read_only(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let (data,): (Vec<u8>,) = sqlx::query_as("SELECT data FROM graph_runs WHERE run_id = ?")
            .bind(&parent_run)
            .fetch_one(&mut connection)
            .await
            .unwrap();
        if disabled_leaf {
            let (children,): (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM graph_runs WHERE run_id <> ?")
                    .bind(&parent_run)
                    .fetch_one(&mut connection)
                    .await
                    .unwrap();
            assert_eq!(children, 0, "disabled leaf created a child graph");
            assert_eq!(calls.load(Ordering::SeqCst), 0, "disabled leaf entered I/O");
        }
        connection.close().await.unwrap();
        let checkpoint: Value = serde_json::from_slice(&data).unwrap();
        let state = &checkpoint["state"];
        assert!(
            state["skill_plan"].is_object(),
            "executed skill has no durable frozen plan: {state}"
        );
        if disabled_leaf {
            assert_eq!(state["snapshot_fingerprint"], fingerprint);
            assert_eq!(state["action"]["name"], "skill_run");
            assert_eq!(
                state["skill_plan"]["invocations"][0]["invocation"]["skill"],
                "scope"
            );
            assert_eq!(checkpoint["owner"]["namespace"], "runtime");
            assert_eq!(checkpoint["owner"]["thread_id"], "scope-thread");
            assert_eq!(checkpoint["owner"]["request_id"], "scope-request");
            assert_eq!(checkpoint["owner"]["trace_id"], accepted.trace_id);
        } else {
            let report: Value = serde_json::from_str(&output.text_projection()).unwrap();
            let first: Value =
                serde_json::from_str(report["skills"][0]["steps"][0]["message"].as_str().unwrap())
                    .unwrap();
            assert_eq!(first["snapshot"], fingerprint);
            assert_eq!(first["trace"], accepted.trace_id);
            assert!(first["run"].as_str().unwrap().starts_with("agent:"));
        }
    }
    let tool_calls = budget.checkpoint().unwrap().usage.tool_calls;
    if explicit && output != "cancelled".into() {
        assert_eq!(budget.checkpoint().unwrap().usage.provider_calls, 0);
        let record = services
            .session_manager()
            .get_request("runtime", "scope-thread", "scope-request")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.skill_invocations, request.skill_invocations);
        let replay = facade.start(request.clone()).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, accepted.run_id);
        facade.acknowledge(&accepted.run_id).await.unwrap();
        let replay = facade.start(request.clone()).await.unwrap();
        assert!(replay.replay);
        let mut changed = request;
        changed.skill_invocations.as_mut().unwrap()[0].arguments = json!({"speed":0.1});
        assert!(matches!(
            facade.start(changed).await,
            Err(claw_runtime::RuntimeFacadeError::Claw(
                ClawError::IdempotencyConflict { .. }
            ))
        ));
    }
    facade.shutdown().await.unwrap();
    assert_eq!(budget.active_work(), 0, "skill work did not drain");
    if matches!(
        confirmation,
        Confirmation::Reject | Confirmation::RejectEffect | Confirmation::Cancel
    ) {
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(root.path().join("runtime/graph-checkpoints.db"))
            .read_only(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let checkpoints: Vec<(Vec<u8>,)> = sqlx::query_as("SELECT data FROM graph_runs")
            .fetch_all(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        assert_eq!(checkpoints.len(), 2, "parent or original child missing");
        for (data,) in checkpoints {
            let checkpoint: Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(
                checkpoint["status"], "cancelled",
                "cancel left a graph unfinished: {checkpoint}"
            );
        }
    }
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        if explicit {
            0
        } else if matches!(
            confirmation,
            Confirmation::Reject | Confirmation::RejectEffect | Confirmation::Cancel
        ) {
            1
        } else {
            2
        }
    );
    (
        output.text_projection().into_owned(),
        calls.load(Ordering::SeqCst),
        tool_calls,
    )
}

#[tokio::test]
async fn model_selected_skill_cannot_execute_a_leaf_disabled_in_the_original_profile() {
    let (output, calls, _) = exercise_with_profile(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::NotRequired,
        false,
        false,
        claw_api::skill::SkillGuidance::Structured,
        true,
    )
    .await;
    assert_eq!(calls, 0, "disabled leaf entered I/O: {output}");
}

#[tokio::test]
async fn explicit_skill_uses_zero_provider_calls_and_preserves_request_identity() {
    let (output, calls, tools) = exercise_request_mode(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::NotRequired,
        true,
        true,
    )
    .await;
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["outcome"], "succeeded");
    assert_eq!(calls, 1);
    assert_eq!(tools, 2);
}

#[tokio::test]
async fn guidance_modes_execute_identical_explicit_skills_without_provider_calls() {
    let mut results = Vec::new();
    for mode in [
        claw_api::skill::SkillGuidance::Structured,
        claw_api::skill::SkillGuidance::Concise,
    ] {
        let (output, calls, tools) = exercise_with_guidance(
            1,
            json!([{"skill":"scope","arguments":{}}]),
            Confirmation::NotRequired,
            true,
            true,
            mode,
        )
        .await;
        let report: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(calls, 1);
        assert_eq!(report["outcome"], "succeeded");
        results.push((report["outcome"].clone(), calls, tools));
    }
    assert_eq!(results[0], results[1]);
}

#[tokio::test]
async fn explicit_effectful_skill_confirmation_never_calls_the_provider() {
    let (output, calls, _) = exercise_request_mode(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::ApproveEffect,
        false,
        true,
    )
    .await;
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["outcome"], "succeeded");
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn explicit_skill_rejection_never_calls_the_provider_or_leaf() {
    let (output, calls, _) = exercise_request_mode(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::RejectEffect,
        false,
        true,
    )
    .await;
    assert_eq!(output, "cancelled");
    assert_eq!(calls, 0);
}

async fn exercise(steps: usize) -> (Value, usize, usize) {
    let (output, calls, tool_calls) = exercise_request(
        steps,
        json!([{"skill":"scope", "arguments":{}}]),
        Confirmation::NotRequired,
        false,
    )
    .await;
    let report: Value = serde_json::from_str(&output).unwrap_or_else(|error| {
        panic!("invalid skill report: {error}; output={output}; calls={calls}")
    });
    (report, calls, tool_calls)
}

#[tokio::test]
async fn skill_inherits_original_snapshot_and_budget() {
    let (report, calls, tool_calls) = exercise(1).await;
    assert_eq!(report["outcome"], "succeeded");
    assert_eq!(calls, 1);
    assert_eq!(tool_calls, 2);
}

#[tokio::test]
async fn skill_cannot_refill_the_parent_tool_budget() {
    let (report, calls, tool_calls) = exercise(2).await;
    assert_eq!(report["outcome"], "failed");
    assert_eq!(calls, 1);
    assert_eq!(tool_calls, 2);
}

#[tokio::test]
async fn invalid_last_invocation_prevents_every_leaf_dispatch() {
    let (output, calls, tool_calls) = exercise_request(
        1,
        json!([
            {"skill":"scope", "arguments":{"speed":0.25}},
            {"skill":"scope", "arguments":{"speed":0.250001}}
        ]),
        Confirmation::NotRequired,
        false,
    )
    .await;
    assert_eq!(
        calls, 0,
        "invalid complete request performed leaf I/O: {output}"
    );
    assert_eq!(
        tool_calls, 0,
        "preflight rejection must occur before any tool budget claim"
    );
    assert!(
        output.contains("maximum"),
        "range rejection missing: {output}"
    );
}

#[tokio::test]
async fn skill_confirmation_resumes_the_original_child_once() {
    let (output, calls, _) = exercise_request(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::Approve,
        false,
    )
    .await;
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["outcome"], "succeeded");
    assert_eq!(calls, 1, "confirmed child repeated I/O");
}

#[tokio::test]
async fn effectful_skill_confirmation_resumes_the_original_child_once() {
    let (output, calls, _) = exercise_request(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::ApproveEffect,
        false,
    )
    .await;
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["outcome"], "succeeded");
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn skill_executes_with_one_global_tool_slot() {
    let (output, calls, tool_calls) = exercise_request(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::NotRequired,
        true,
    )
    .await;
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(report["outcome"], "succeeded");
    assert_eq!(calls, 1);
    assert_eq!(tool_calls, 2);
}

#[tokio::test]
async fn rejected_skill_confirmation_performs_no_leaf_io() {
    let (output, calls, _) = exercise_request(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::Reject,
        false,
    )
    .await;
    assert_eq!(output, "cancelled");
    assert_eq!(calls, 0);
}

#[tokio::test]
async fn rejected_effectful_skill_confirmation_performs_no_leaf_io() {
    let (output, calls, _) = exercise_request(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::RejectEffect,
        false,
    )
    .await;
    assert_eq!(output, "cancelled");
    assert_eq!(calls, 0);
}

#[tokio::test]
async fn cancelling_a_waiting_skill_performs_no_leaf_io() {
    let (output, calls, _) = exercise_request(
        1,
        json!([{"skill":"scope","arguments":{}}]),
        Confirmation::Cancel,
        false,
    )
    .await;
    assert_eq!(output, "cancelled");
    assert_eq!(calls, 0);
}
