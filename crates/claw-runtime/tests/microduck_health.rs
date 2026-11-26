#![cfg(all(feature = "robot", unix))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    ChatRequest, ClawError, CommandRequest, FunctionCall, Provider, ProviderRequestContext,
    Response, Role, RuntimeEventKind, StreamChunk, ToolCall,
};
use claw_config::Config;
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

struct InspectProvider {
    calls: AtomicUsize,
    observed: Mutex<Option<String>>,
}

#[async_trait]
impl Provider for InspectProvider {
    fn supports_bounded_io(&self) -> bool {
        true
    }

    fn supports_request_cancellation(&self) -> bool {
        true
    }

    async fn chat_with_context(
        &self,
        request: &ChatRequest,
        context: &ProviderRequestContext,
    ) -> Result<Response, ClawError> {
        if std::time::Instant::now() >= context.deadline
            || serde_json::to_vec(request).unwrap().len() > context.max_request_bytes
        {
            return Err(ClawError::ResourceLimit(
                "health fixture request limit".into(),
            ));
        }
        let response = self.chat(request).await?;
        if serde_json::to_vec(&response).unwrap().len() > context.max_response_bytes {
            return Err(ClawError::ResourceLimit(
                "health fixture response limit".into(),
            ));
        }
        Ok(response)
    }

    fn name(&self) -> &'static str {
        "microduck-test"
    }
    async fn is_available(&self) -> bool {
        true
    }
    async fn chat(&self, request: &ChatRequest) -> Result<Response, ClawError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            assert!(
                request
                    .tools
                    .as_ref()
                    .unwrap()
                    .iter()
                    .any(|tool| tool.function.name == "microduck_health")
            );
            return Ok(Response {
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "health-1".into(),
                    function: FunctionCall {
                        name: "microduck_health".into(),
                        arguments: "{}".into(),
                    },
                }]),
                finish_reason: Some("tool_calls".into()),
                usage: None,
            });
        }
        let observation = request
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .ok_or_else(|| ClawError::Provider("health tool result missing".into()))?
            .content
            .text_projection()
            .into_owned();
        *self.observed.lock().unwrap() = Some(observation.clone());
        Ok(Response {
            content: Some(observation),
            tool_calls: None,
            finish_reason: Some("stop".into()),
            usage: None,
        })
    }
    async fn stream_chat(
        &self,
        _request: &ChatRequest,
    ) -> Result<
        Box<dyn futures::Stream<Item = Result<StreamChunk, ClawError>> + Send + Unpin>,
        ClawError,
    > {
        Err(ClawError::Provider("streaming is not used".into()))
    }
    async fn warmup(&self) -> Result<(), ClawError> {
        Ok(())
    }
    async fn models(&self) -> Result<Vec<String>, ClawError> {
        Ok(vec!["microduck-test".into()])
    }
}

#[tokio::test]
async fn microduck_health_runs_through_facade_and_reports_daemon_verdict() {
    exercise_health_request(false, false).await;
}

#[tokio::test]
async fn explicit_health_ignores_model_context_budget_and_uses_zero_provider_calls() {
    exercise_health_request(true, true).await;
}

#[tokio::test]
async fn explicit_unhealthy_health_preserves_facts_and_fails_goal_without_provider_calls() {
    exercise_health_request(true, false).await;
}

async fn exercise_health_request(explicit: bool, healthy: bool) {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("robotd.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"jsonrpc":"2.0","id":1,"method":"robot.health"})
        );
        let mut response = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {"healthy": healthy, "degraded": !healthy,
                "reason": if healthy { "ready" } else { "power off" }}
        }))
        .unwrap();
        response.push(b'\n');
        stream.get_mut().write_all(&response).await.unwrap();
    });
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    if explicit {
        // The board's infeasible model budget must not block an explicit diagnostic.
        config.agent.context_window = 4096;
        config.agent.max_tokens = 2048;
    }
    let missing = RuntimeServices::start_with_microduck(
        &config,
        RuntimeProfile::EmbeddedAgent,
        root.path().join("missing.sock"),
    )
    .await;
    assert!(
        matches!(missing, Err(claw_runtime::RuntimeServiceError::State(message)) if message.contains("cannot resolve Microduck socket"))
    );
    let mut robot_config = config.clone();
    robot_config.robot = Some(claw_config::RobotConfig {
        transport: claw_config::RobotTransportConfig::Tcp {
            addr: "127.0.0.1:9".parse().unwrap(),
        },
        owner: "test".into(),
        robot_id: None,
        max_linear_mm_s: 1_000,
        max_angular_mdeg_s: 180_000,
        max_motion_duration_ms: 10_000,
        lease_duration_ms: 5_000,
        telemetry_timeout_ms: 10_000,
        command_timeout_ms: 1_000,
        assurance_mode: claw_api::RobotAssuranceMode::Legacy,
        protocol_mode: claw_api::RobotProtocolMode::Auto,
        max_acceleration_mm_s2: None,
        max_deceleration_mm_s2: None,
        max_jerk_mm_s3: None,
        min_clearance_mm: None,
        safety_margin_mm: None,
        max_telemetry_age_ms: None,
        max_device_timestamp_age_ms: None,
    });
    let conflict = RuntimeServices::start_with_microduck(
        &robot_config,
        RuntimeProfile::EmbeddedAgent,
        socket.clone(),
    )
    .await;
    assert!(
        matches!(conflict, Err(claw_runtime::RuntimeServiceError::State(message)) if message.contains("cannot be combined"))
    );
    config.agent.stream = false;
    if !explicit {
        // A short model report does not need the default 2048-token answer reserve.
        config.agent.max_tokens = 512;
    }
    config
        .extensions
        .skills
        .push(claw_config::SkillSourceConfig {
            path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../skills/microduck-health"),
            required: true,
            // 保持既有行为：技能模型调用仅由任务预算自身期限约束。
            timeout_ms: None,
        });
    let services = Arc::new(
        RuntimeServices::start_with_microduck(&config, RuntimeProfile::EmbeddedAgent, socket)
            .await
            .unwrap(),
    );
    assert_eq!(services.skills().len(), 1);
    assert_eq!(services.skills()[0].id, "microduck-health");
    let provider = Arc::new(InspectProvider {
        calls: AtomicUsize::new(0),
        observed: Mutex::new(None),
    });
    let dyn_provider: Arc<dyn Provider> = provider.clone();
    let factory_provider = dyn_provider.clone();
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config,
            dyn_provider,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory_provider.clone())),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await.unwrap();
    services
        .session_manager()
        .ensure_session("thread", "Health")
        .await
        .unwrap();
    let mut events = facade.subscribe();
    let request = CommandRequest {
        skill_invocations: explicit.then(|| {
            vec![claw_api::SkillInvocation {
                skill: "microduck-health".into(),
                arguments: json!({}),
            }]
        }),
        thread_id: "thread".into(),
        request_id: "request".into(),
        user_message: "read health".into(),
        snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
        agent_id: None,
        input_parts: Vec::new(),
    };
    if explicit {
        assert_eq!(facade.current_snapshot().config.agent.context_window, 4096);
        assert_eq!(facade.current_snapshot().config.agent.max_tokens, 2048);
        let budget = claw_api::TaskBudget::new(
            facade.current_snapshot().config.runtime.resources.clone(),
            std::time::Instant::now(),
        )
        .unwrap();
        facade
            .start_read_only_with_budget(request, budget)
            .await
            .unwrap();
    } else {
        facade.start(request).await.unwrap();
    }
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        let mut output = None;
        loop {
            let event = events.recv().await.unwrap();
            match event.kind {
                RuntimeEventKind::ToolCompleted {
                    tool_name,
                    output: value,
                    is_error,
                    ..
                } if tool_name == "microduck_health" => {
                    assert!(!is_error);
                    output = Some(value);
                }
                RuntimeEventKind::Completed { message } => {
                    break (output, event.state, Ok(message));
                }
                RuntimeEventKind::Failed { error } => break (output, event.state, Err(error)),
                _ => {}
            }
        }
    })
    .await;
    if result.is_err() {
        server.abort();
    }
    let server_result = server.await;
    let (output, terminal, terminal_result) = result.unwrap();
    server_result.unwrap();
    assert_eq!(
        terminal,
        if explicit && !healthy {
            claw_api::RunLifecycleState::Failed
        } else {
            claw_api::RunLifecycleState::CompletedPendingAck
        }
    );
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        if explicit { 0 } else { 2 }
    );
    let observed = provider.observed.lock().unwrap().clone();
    let health: Value = if explicit {
        assert!(observed.is_none());
        let report: Value = match terminal_result {
            Ok(message) => serde_json::from_str(&message.content.text_projection()).unwrap(),
            Err(error) => {
                assert_eq!(error.code, "tool");
                assert!(!error.retryable && !error.recovery_required);
                serde_json::from_str(error.message.strip_prefix("Tool error: ").unwrap()).unwrap()
            }
        };
        let outcome = if healthy { "succeeded" } else { "failed" };
        assert_eq!(report["outcome"], outcome);
        assert_eq!(report["skills"].as_array().unwrap().len(), 1);
        let skill = &report["skills"][0];
        assert_eq!(skill["skill"], "microduck-health");
        assert_eq!(skill["outcome"], outcome);
        assert_eq!(skill["physical_target_status"], "unknown");
        assert_eq!(skill["steps"].as_array().unwrap().len(), 1);
        assert_eq!(skill["steps"][0]["action"], "microduck_health");
        assert_eq!(skill["steps"][0]["outcome"], "done");
        assert_eq!(skill["steps"][0]["replayed"], false);
        serde_json::from_str(skill["steps"][0]["message"].as_str().unwrap()).unwrap()
    } else {
        assert!(terminal_result.is_ok());
        let output = output.unwrap();
        assert_eq!(observed.as_deref(), Some(output.as_str()));
        serde_json::from_str(&output).unwrap()
    };
    assert_eq!(health["healthy"], healthy);
    assert_eq!(health["degraded"], !healthy);
    assert_eq!(
        health["reason"],
        if healthy { "ready" } else { "power off" }
    );
    assert!(health["cpu_temp_c"].is_null());
    facade.shutdown().await.unwrap();
    let audit = std::fs::read_to_string(root.path().join("logs/audit.jsonl")).unwrap();
    assert!(audit.contains("microduck_health"));
}

#[tokio::test]
async fn microduck_health_socket_changes_snapshot_and_default_is_disabled() {
    let root = tempfile::tempdir().unwrap();
    let sockets = [root.path().join("one.sock"), root.path().join("two.sock")];
    let _first_listener = UnixListener::bind(&sockets[0]).unwrap();
    let _second_listener = UnixListener::bind(&sockets[1]).unwrap();
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let provider: Arc<dyn Provider> = Arc::new(InspectProvider {
        calls: AtomicUsize::new(0),
        observed: Mutex::new(None),
    });
    let mut fingerprints = Vec::new();
    for socket in [None, Some(sockets[0].clone()), Some(sockets[1].clone())] {
        let enabled = socket.is_some();
        let services = match socket {
            Some(socket) => RuntimeServices::start_with_microduck(
                &config,
                RuntimeProfile::EmbeddedAgent,
                socket,
            )
            .await
            .unwrap(),
            None => RuntimeServices::start(&config, RuntimeProfile::EmbeddedAgent)
                .await
                .unwrap(),
        };
        assert_eq!(
            services
                .kernel()
                .tool_names()
                .iter()
                .any(|name| name == "microduck_health"),
            enabled
        );
        assert!(
            !services
                .kernel()
                .tool_names()
                .iter()
                .any(|name| name == "robot_control")
        );
        let factory_provider = provider.clone();
        let controller = RuntimeController::new(
            root.path().join("config.toml"),
            config.clone(),
            provider.clone(),
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory_provider.clone())),
        )
        .unwrap();
        fingerprints.push(controller.current().fingerprint.clone());
        drop(controller);
        services.shutdown().await.unwrap();
    }
    assert_ne!(fingerprints[0], fingerprints[1]);
    assert_ne!(fingerprints[1], fingerprints[2]);
}

async fn exercise_explicit_motion(include_stop: bool) {
    async fn answer(
        stream: &mut BufReader<tokio::net::UnixStream>,
        method: &str,
        result: Value,
    ) -> Value {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], method);
        let response = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
        stream
            .get_mut()
            .write_all(format!("{response}\n").as_bytes())
            .await
            .unwrap();
        request["params"].clone()
    }
    let root = tempfile::tempdir().unwrap();
    let health_socket = root.path().join("health.sock");
    let health_listener = UnixListener::bind(&health_socket).unwrap();
    let socket = root.path().join("agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        answer(
            &mut stream,
            "agent.observe",
            json!({"session":"fake","observation":7,"captured_ms":1_000}),
        )
        .await;
        answer(
            &mut stream,
            "agent.acquire",
            json!({"session":"fake","lease":"private-lease","expires_ms":1_500}),
        )
        .await;
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "agent.move");
        let action = request["params"]["action_id"].as_str().unwrap().to_string();
        let response = json!({"jsonrpc":"2.0","id":request["id"],"result":{"action_id":action,"accepted":true}});
        stream
            .get_mut()
            .write_all(format!("{response}\n").as_bytes())
            .await
            .unwrap();
        answer(&mut stream, "agent.applied", json!({"applied":{"session":"fake","lease":"private-lease","action_id":action,"sequence":1,"observation":7,"applied_ms":1_005}})).await;
        answer(
            &mut stream,
            "agent.observe",
            json!({"session":"fake","observation":8,"captured_ms":1_010,
                "state":{"move":{"requested":[0.01,0,0],"applied":[0.01,0,0]},"velocities":[0.1]}
            }),
        )
        .await;
        line.clear();
        assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
        if include_stop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            answer(
                &mut stream,
                "agent.observe",
                json!({"session":"fake","observation":9,"captured_ms":1_100}),
            )
            .await;
            answer(
                &mut stream,
                "agent.acquire",
                json!({"session":"fake","lease":"private-lease","expires_ms":1_600}),
            )
            .await;
            line.clear();
            stream.read_line(&mut line).await.unwrap();
            let stop: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(stop["method"], "agent.stop");
            assert_ne!(stop["params"]["action_id"], action);
            assert_eq!(stop["params"]["session"], "fake");
            assert_eq!(stop["params"]["lease"], "private-lease");
            assert_eq!(stop["params"]["sequence"], 1);
            assert_eq!(stop["params"]["deadline_ms"], 1_350);
            let reply = json!({"jsonrpc":"2.0","id":stop["id"],"result":{
                "action_id":stop["params"]["action_id"],"accepted":true}});
            stream
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            answer(
                &mut stream,
                "agent.observe",
                json!({"session":"fake","observation":10,
                "captured_ms":1_110,"state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}}),
            )
            .await;
            line.clear();
            assert_eq!(stream.read_line(&mut line).await.unwrap(), 0);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(25), listener.accept())
                .await
                .is_err()
        );
    });
    let mut config = Config::default();
    config.workspace.root = root.path().into();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.db");
    config.agent.stream = false;
    config
        .extensions
        .skills
        .push(claw_config::SkillSourceConfig {
            path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../skills/microduck-motion-intent"),
            required: true,
            timeout_ms: None,
        });
    if include_stop {
        config
            .extensions
            .skills
            .push(claw_config::SkillSourceConfig {
                path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../skills/microduck-stop"),
                required: true,
                timeout_ms: None,
            });
    }
    let services = Arc::new(
        RuntimeServices::start_with_microduck_motion(
            &config,
            RuntimeProfile::PcAgent,
            health_socket,
            socket,
        )
        .await
        .unwrap(),
    );
    let provider = Arc::new(InspectProvider {
        calls: AtomicUsize::new(0),
        observed: Mutex::new(None),
    });
    let selected: Arc<dyn Provider> = provider.clone();
    let factory = selected.clone();
    let controller = Arc::new(
        RuntimeController::new(
            root.path().join("config.toml"),
            config,
            selected,
            services.runtime_bindings(),
            Arc::new(move |_| Ok(factory.clone())),
        )
        .unwrap(),
    );
    let facade = RuntimeFacade::new(controller, services.clone());
    facade.initialize().await.unwrap();
    services
        .session_manager()
        .ensure_session("motion-thread", "Motion")
        .await
        .unwrap();
    let mut events = facade.subscribe();
    let mut invocations = vec![claw_api::SkillInvocation {
        skill: "microduck-motion-intent".into(),
        arguments: json!({"vx":0.01,"vy":0,"vyaw":0}),
    }];
    if include_stop {
        invocations.push(claw_api::SkillInvocation {
            skill: "microduck-stop".into(),
            arguments: json!({}),
        });
    }
    let accepted = facade
        .start(CommandRequest {
            thread_id: "motion-thread".into(),
            request_id: "motion-request".into(),
            user_message: "bounded intent".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: Some(invocations),
        })
        .await
        .unwrap();
    assert!(
        facade
            .current_snapshot()
            .microduck_manifest()
            .unwrap()
            .motion_available
    );
    let mut confirmations = 0;
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let event = events.recv().await.unwrap();
            match event.kind {
                RuntimeEventKind::ConfirmationRequired { .. } => {
                    confirmations += 1;
                    let resumed = facade.resume(&accepted.run_id, true).await;
                    match resumed {
                        Ok(_) => {}
                        Err(claw_runtime::RuntimeFacadeError::Claw(
                            ClawError::ConfirmationRequired {
                                run_id, tool_name, ..
                            },
                        )) => {
                            assert!(
                                run_id.starts_with(&format!("agent:{}:tool:", accepted.trace_id))
                            );
                            assert_eq!(tool_name, "microduck_motion");
                        }
                        Err(error) => break Err(error.to_string()),
                    }
                }
                RuntimeEventKind::Completed { message } => {
                    break Ok(message.content.text_projection().into_owned());
                }
                RuntimeEventKind::Failed { error } => break Err(format!("{error:?}")),
                RuntimeEventKind::RecoveryRequired { .. } => {
                    break Err("unexpected recovery".into());
                }
                _ => {}
            }
        }
    })
    .await;
    let report = match result {
        Ok(Ok(report)) => report,
        failure => {
            eprintln!(
                "motion stalled snapshot={:?}",
                facade.get_run_snapshot(&accepted.run_id).await
            );
            eprintln!(
                "motion stalled logs={:?}",
                services.read_logs(None, 8).await
            );
            let _ = facade.cancel(&accepted.run_id, "test failed").await;
            server.abort();
            let _ = server.await;
            facade.shutdown().await.unwrap();
            panic!("motion did not complete: {failure:?}");
        }
    };
    let value: Value = serde_json::from_str(&report).unwrap();
    assert_eq!(
        confirmations, 2,
        "the plan and the original leaf gate must both remain enforced"
    );
    assert_eq!(value["outcome"], "succeeded");
    assert_eq!(value["skills"][0]["physical_target_status"], "unknown");
    if include_stop {
        assert_eq!(value["skills"].as_array().unwrap().len(), 2);
        assert_eq!(value["skills"][1]["physical_target_status"], "unknown");
        let stop: Value =
            serde_json::from_str(value["skills"][1]["steps"][0]["message"].as_str().unwrap())
                .unwrap();
        assert_eq!(stop["application_status"], "velocity_intent_cleared");
        assert_eq!(
            stop["feedback_status"],
            "intent_clear_and_fresh_state_observed"
        );
        assert_eq!(stop["post_observation"]["observation"], 10);
        assert_eq!(stop["safe_state"], "unconfirmed");
        let diagnostics = facade
            .run_diagnostics(&accepted.run_id, None)
            .await
            .unwrap();
        let budget = diagnostics.budget.as_ref().unwrap();
        assert_eq!(budget.usage.provider_calls, 0);
        // Two dispatcher attempts span confirmation; each physical leaf executes once.
        assert_eq!(budget.usage.tool_calls, 4);
        let leaves: Vec<_> = diagnostics
            .actions
            .iter()
            .filter(|action| action.tool_name == "microduck_motion")
            .collect();
        assert_eq!(leaves.len(), 2);
        assert_ne!(leaves[0].action_id, leaves[1].action_id);
        assert_eq!(leaves[0].physical_resource, leaves[1].physical_resource);
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(!report.contains("private-lease"));
    facade.acknowledge(&accepted.run_id).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(10), &mut server).await {
        Ok(joined) => joined.unwrap(),
        Err(_) => {
            server.abort();
            let _ = server.await;
            panic!("fake server did not close");
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(25), health_listener.accept())
            .await
            .is_err()
    );
    facade.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_motion_skill_uses_no_model_and_keeps_physical_target_unknown() {
    exercise_explicit_motion(false).await;
}

#[tokio::test]
async fn explicit_motion_then_stop_preserves_feedback_and_uses_zero_provider_calls() {
    exercise_explicit_motion(true).await;
}
