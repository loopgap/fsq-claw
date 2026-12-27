#![cfg(all(unix, feature = "robot"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::extension::ExtensionSockets;
use claw_api::{
    Action, ActionKind, ClawError, Tool, ToolCompletionEvidence, ToolLocalWorkLifetime,
    ToolPolicyHint, ToolRecoveryCapabilities, ToolRisk,
};
use claw_config::Config;
use claw_device_bridge::microduck_agent::{AgentClient, AgentError, MoveAction};
use claw_runtime::{
    CheckpointStore, ExecutionKernel, GraphCommand, GraphOutcome, GraphRunner, Interrupt,
    RuntimeController, RuntimeFacade, RuntimeProfile, RuntimeServices, SqliteCheckpointStore,
    ToolActionPhase,
};
use claw_tools::{PolicyGate, ToolRegistry};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

/// Assemble the real Microduck extension through the generic runtime entry.
async fn start_motion_services(
    config: &Config,
    health_socket: PathBuf,
    agent_socket: PathBuf,
) -> Arc<RuntimeServices> {
    let extension = claw_microduck::MicroduckExtensionImpl::health_and_motion().unwrap();
    Arc::new(
        RuntimeServices::start_with_extension(
            config,
            RuntimeProfile::PcAgent,
            Some(Arc::new(extension)),
            ExtensionSockets {
                health: Some(health_socket),
                agent: Some(agent_socket),
            },
            vec!["device-read".into(), "device-write".into()],
            Vec::new(),
        )
        .await
        .unwrap(),
    )
}

const RUN_ID: &str = "fake-microduck-run";
const ACTION_ID: &str = "fake-microduck-move";
const TOOL_NAME: &str = "fake_microduck_move";

struct FakeMoveTool {
    socket: PathBuf,
    store: Arc<SqliteCheckpointStore>,
    calls: Arc<AtomicUsize>,
    prepared_before_send: Arc<AtomicBool>,
    verify_observation: bool,
}

#[async_trait]
impl Tool for FakeMoveTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }
    fn description(&self) -> &str {
        "Send one move to a test-only fake Unix socket"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn classify(&self, _: &Value) -> ToolRisk {
        ToolRisk::High
    }
    fn policy_hint(&self) -> ToolPolicyHint {
        ToolPolicyHint::Device
    }
    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["device-write"]
    }

    fn physical_resource(&self) -> Option<&str> {
        Some("test-only-microduck")
    }

    fn recovery_capabilities_for(&self, _: &Value) -> ToolRecoveryCapabilities {
        ToolRecoveryCapabilities {
            local_work: ToolLocalWorkLifetime::FutureOwnsWork,
            completion: if self.verify_observation {
                ToolCompletionEvidence::ExecutionFinished
            } else {
                ToolCompletionEvidence::Unknown
            },
            ..ToolRecoveryCapabilities::default()
        }
    }

    async fn execute(&self, _: Value) -> claw_api::Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut client = AgentClient::connect(&self.socket, Duration::from_secs(30))
            .await
            .map_err(|e| ClawError::Tool(e.to_string()))?;
        let observation = client
            .observe()
            .await
            .map_err(|e| ClawError::Tool(e.to_string()))?;
        let lease = client
            .acquire()
            .await
            .map_err(|e| ClawError::Tool(e.to_string()))?;
        let lease_session = lease.session.clone();
        let lease_id = lease.lease.clone();
        let phase = self
            .store
            .load_action(RUN_ID, ACTION_ID)
            .await?
            .expect("durable action record before sending")
            .phase;
        assert_eq!(phase, ToolActionPhase::Prepared);
        self.prepared_before_send.store(true, Ordering::SeqCst);
        let result = client
            .move_action(MoveAction {
                action_id: ACTION_ID.into(),
                sequence: 1,
                deadline_ms: 200,
                observation: observation.observation,
                vx: 0.01,
                vy: 0.0,
                vyaw: 0.0,
            })
            .await;
        match result {
            Err(AgentError::Uncertain { action_id, .. }) if action_id == ACTION_ID => {
                Err(ClawError::Tool("fake move acknowledgment lost".into()))
            }
            Ok(_) if self.verify_observation => {
                for _ in 0..10 {
                    let applied = client
                        .applied()
                        .await
                        .map_err(|e| ClawError::Tool(e.to_string()))?;
                    if let Some(applied) = applied
                        && applied.session == observation.session
                        && applied.session == lease_session
                        && applied.lease == lease_id
                        && applied.action_id == ACTION_ID
                        && applied.sequence == 1
                        && applied.observation == observation.observation
                        && applied.applied_ms >= observation.captured_ms
                        && applied.applied_ms <= 200
                    {
                        for _ in 0..10 {
                            let observed = client
                                .observe()
                                .await
                                .map_err(|e| ClawError::Tool(e.to_string()))?;
                            if observed.session == applied.session
                                && observed.observation > applied.observation
                                && observed.captured_ms > applied.applied_ms
                                && observed.state.is_some_and(|state| {
                                    state.velocities.is_some_and(|velocities| {
                                        velocities.iter().any(|v| v.is_finite() && v.abs() >= 0.1)
                                    })
                                })
                            {
                                return Ok("fake write and joint velocity observed".into());
                            }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(ClawError::Tool("fake move outcome unverified".into()))
            }
            other => panic!("expected uncertain fake move, got {other:?}"),
        }
    }
}

fn runner(
    socket: PathBuf,
    store: Arc<SqliteCheckpointStore>,
    calls: Arc<AtomicUsize>,
    prepared: Arc<AtomicBool>,
    verify_observation: bool,
) -> GraphRunner {
    let mut registry = ToolRegistry::new();
    registry
        .register(FakeMoveTool {
            socket,
            store: store.clone(),
            calls,
            prepared_before_send: prepared,
            verify_observation,
        })
        .unwrap();
    let policy = PolicyGate::default().with_capabilities(["device-write"]);
    GraphRunner::new(Arc::new(ExecutionKernel::new(registry, policy)), store)
}

fn command() -> GraphCommand {
    GraphCommand::Start {
        run_id: RUN_ID.into(),
        thread_id: "fake-thread".into(),
        goal: "test lost acknowledgment".into(),
        action: Action::new(
            ACTION_ID,
            ActionKind::Custom(TOOL_NAME.into()),
            TOOL_NAME,
            json!({"device": "fake"}),
        ),
    }
}

#[tokio::test]
async fn lost_ack_is_durable_and_reopening_never_replays_move() {
    let tmp = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let tmp = std::fs::canonicalize(tmp).unwrap();
    let temp = tempfile::Builder::new()
        .prefix("microduck-recovery-")
        .tempdir_in(&tmp)
        .unwrap();
    let socket = temp.path().join("fake.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let db = std::fs::canonicalize(temp.path()).unwrap().join("graph.db");
    let database_url = format!("sqlite://{}?mode=rwc", db.display());
    let store = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let moves = Arc::new(AtomicUsize::new(0));
    let prepared = Arc::new(AtomicBool::new(false));

    let fake_store = store.clone();
    let fake_moves = moves.clone();
    let fake = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        for (method, result) in [
            (
                "agent.observe",
                json!({"session":"fake", "observation":1, "captured_ms":1}),
            ),
            (
                "agent.acquire",
                json!({"session":"fake", "lease":"fake-lease", "expires_ms":1000}),
            ),
        ] {
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
            stream
                .get_mut()
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "agent.move");
        assert_eq!(request["params"]["action_id"], ACTION_ID);
        assert_eq!(
            fake_store
                .load_action(RUN_ID, ACTION_ID)
                .await
                .unwrap()
                .unwrap()
                .phase,
            ToolActionPhase::Prepared
        );
        fake_moves.fetch_add(1, Ordering::SeqCst);
        // Drop the connection without replying after observing exactly one move.
    });

    let graph = runner(
        socket.clone(),
        store.clone(),
        calls.clone(),
        prepared.clone(),
        false,
    );
    assert!(matches!(
        graph.command(command()).await,
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
    ));
    let outcome = graph
        .command(GraphCommand::Resume {
            run_id: RUN_ID.into(),
            approved: true,
        })
        .await;
    assert!(
        matches!(
            outcome,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ),
        "{outcome:?}"
    );
    fake.await.unwrap();
    assert!(prepared.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(moves.load(Ordering::SeqCst), 1);
    assert_eq!(
        store
            .load_action(RUN_ID, ACTION_ID)
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::Uncertain
    );

    drop(graph);
    store.close().await;
    drop(store);
    let reopened = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
    assert_eq!(
        reopened
            .load_action(RUN_ID, ACTION_ID)
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::Uncertain
    );
    let graph = runner(socket, reopened.clone(), calls.clone(), prepared, false);
    for outcome in [
        graph.command(command()).await,
        graph
            .command(GraphCommand::Resume {
                run_id: RUN_ID.into(),
                approved: true,
            })
            .await,
    ] {
        assert!(
            matches!(
                outcome,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ),
            "{outcome:?}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(moves.load(Ordering::SeqCst), 1);
    drop(graph);
    reopened.close().await;
}

#[tokio::test]
async fn accepted_move_requires_matching_write_and_fresh_observed_condition() {
    let tmp = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let tmp = std::fs::canonicalize(tmp).unwrap();
    for case in [
        "accepted",
        "wrong_action",
        "wrong_session",
        "wrong_lease",
        "wrong_sequence",
        "wrong_observation",
        "late_write",
        "stale",
        "same_observation",
        "no_velocity",
        "observed",
    ] {
        let temp = tempfile::Builder::new()
            .prefix("microduck-result-")
            .tempdir_in(&tmp)
            .unwrap();
        let socket = temp.path().join("fake.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let database_url = format!(
            "sqlite://{}?mode=rwc",
            temp.path().join("graph.db").display()
        );
        let store = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let moves = Arc::new(AtomicUsize::new(0));
        let fake_moves = moves.clone();
        let fake = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut observations = 0;
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "agent.observe" => {
                        observations += 1;
                        if observations == 1 {
                            json!({"session":"fake", "observation":1, "captured_ms":1})
                        } else {
                            let captured_ms = if case == "stale" { 9 } else { 20 };
                            let velocities = if case == "no_velocity" {
                                json!(null)
                            } else {
                                json!([0.2])
                            };
                            let sequence = if case == "same_observation" { 1 } else { 2 };
                            json!({"session":"fake", "observation":sequence, "captured_ms":captured_ms, "state":{"velocities":velocities}})
                        }
                    }
                    "agent.acquire" => {
                        json!({"session":"fake", "lease":"fake-lease", "expires_ms":1000})
                    }
                    "agent.move" => {
                        fake_moves.fetch_add(1, Ordering::SeqCst);
                        json!({"action_id":ACTION_ID, "accepted":true})
                    }
                    "agent.applied" => {
                        let action_id = if case == "wrong_action" {
                            "other"
                        } else {
                            ACTION_ID
                        };
                        let mut applied = if case == "accepted" {
                            json!(null)
                        } else {
                            json!({"session":"fake", "lease":"fake-lease", "action_id":action_id, "sequence":1, "observation":1, "applied_ms":10})
                        };
                        match case {
                            "wrong_session" => applied["session"] = json!("other"),
                            "wrong_lease" => applied["lease"] = json!("other"),
                            "wrong_sequence" => applied["sequence"] = json!(2),
                            "wrong_observation" => applied["observation"] = json!(2),
                            "late_write" => applied["applied_ms"] = json!(201),
                            _ => {}
                        }
                        json!({"applied":applied})
                    }
                    method => panic!("unexpected fake method {method}"),
                };
                let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
                stream
                    .get_mut()
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let graph = runner(
            socket,
            store.clone(),
            calls.clone(),
            Arc::new(AtomicBool::new(false)),
            true,
        );
        assert!(matches!(
            graph.command(command()).await,
            GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
        ));
        let outcome = graph
            .command(GraphCommand::Resume {
                run_id: RUN_ID.into(),
                approved: true,
            })
            .await;
        if case == "observed" {
            assert!(
                matches!(outcome, GraphOutcome::Completed(_)),
                "{case}: {outcome:?}"
            );
        } else {
            assert!(
                matches!(
                    outcome,
                    GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
                ),
                "{case}: {outcome:?}"
            );
        }
        fake.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{case}");
        assert_eq!(moves.load(Ordering::SeqCst), 1, "{case}");
        let expected = if case == "observed" {
            ToolActionPhase::Committed
        } else {
            ToolActionPhase::Uncertain
        };
        assert_eq!(
            store
                .load_action(RUN_ID, ACTION_ID)
                .await
                .unwrap()
                .unwrap()
                .phase,
            expected,
            "{case}"
        );
        drop(graph);
        store.close().await;
    }
}

#[tokio::test]
#[ignore = "subprocess fixture launched by killed_after_prepared_reopens_uncertain_without_resending"]
async fn prepared_action_child() {
    let root = std::env::var_os("FSQ_MICRODUCK_CRASH_TEST_ROOT")
        .expect("the parent crash test must supply its isolated data root");
    let root = PathBuf::from(root);
    let database_url = format!("sqlite://{}?mode=rwc", root.join("graph.db").display());
    let store = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
    let graph = runner(
        root.join("fake.sock"),
        store,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        false,
    );
    assert!(matches!(
        graph.command(command()).await,
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
    ));
    graph
        .command(GraphCommand::Resume {
            run_id: RUN_ID.into(),
            approved: true,
        })
        .await;
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn killed_after_prepared_reopens_uncertain_without_resending() {
    let tmp = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let temp = tempfile::Builder::new()
        .prefix("microduck-crash-")
        .tempdir_in(std::fs::canonicalize(tmp).unwrap())
        .unwrap();
    let socket = temp.path().join("fake.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let database_url = format!(
        "sqlite://{}?mode=rwc",
        temp.path().join("graph.db").display()
    );
    let child_output_path = temp.path().join("prepared-child.log");
    let child_output = std::fs::File::create(&child_output_path).unwrap();
    let mut child = ChildGuard(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "prepared_action_child",
                "--ignored",
                "--nocapture",
            ])
            .env("FSQ_MICRODUCK_CRASH_TEST_ROOT", temp.path())
            .stdout(child_output.try_clone().unwrap())
            .stderr(child_output)
            .spawn()
            .unwrap(),
    );

    let (stream, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap_or_else(|error| {
            panic!(
                "prepared child startup timed out: {error}; captured output: {:?}",
                std::fs::read_to_string(&child_output_path).unwrap()
            )
        })
        .unwrap();
    let mut stream = BufReader::new(stream);
    for (method, result) in [
        (
            "agent.observe",
            json!({"session":"fake", "observation":1, "captured_ms":1}),
        ),
        (
            "agent.acquire",
            json!({"session":"fake", "lease":"fake-lease", "expires_ms":1000}),
        ),
    ] {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], method);
        let response = json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
        stream
            .get_mut()
            .write_all(format!("{response}\n").as_bytes())
            .await
            .unwrap();
    }
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], "agent.move");
    assert_eq!(request["params"]["action_id"], ACTION_ID);

    let store = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
    assert_eq!(
        store
            .load_action(RUN_ID, ACTION_ID)
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::Prepared
    );
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    drop(stream);
    drop(listener);
    store.close().await;
    drop(store);

    let reopened = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let graph = runner(
        socket,
        reopened.clone(),
        calls.clone(),
        Arc::new(AtomicBool::new(false)),
        false,
    );
    for outcome in [
        graph.command(command()).await,
        graph
            .command(GraphCommand::Resume {
                run_id: RUN_ID.into(),
                approved: true,
            })
            .await,
    ] {
        assert!(
            matches!(
                outcome,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ),
            "{outcome:?}"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        reopened
            .load_action(RUN_ID, ACTION_ID)
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::Uncertain
    );
    drop(graph);
    reopened.close().await;
}

// The real facade, graph, kernel and builtin tool share a scripted daemon.
// The daemon deliberately rejects a second connection while move owns a lease.
mod motion_owner_contract {
    use super::*;
    use claw_api::microduck::{MOTION_DEADLINE_HORIZON_MS, MOTION_TIMEOUT_MS};
    use claw_api::{
        ChatRequest, CommandRequest, FunctionCall, Provider, Response, RunLifecycleState,
        StreamChunk, ToolCall,
    };
    use claw_device_bridge::microduck_agent::{Applied, StopAction};
    use claw_runtime::ToolActionRecord;
    use sqlx::Connection;
    use std::path::Path;
    use std::time::Instant;
    use tokio::net::UnixStream;
    use tokio::sync::oneshot;

    #[derive(Default)]
    struct NoModel(AtomicUsize);

    #[async_trait]
    impl Provider for NoModel {
        fn name(&self) -> &'static str {
            "motion-owner-no-model"
        }
        async fn is_available(&self) -> bool {
            true
        }
        async fn chat(&self, _: &ChatRequest) -> claw_api::Result<Response> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ClawError::Provider(
                "explicit motion must not call a model".into(),
            ))
        }
        async fn stream_chat(
            &self,
            _: &ChatRequest,
        ) -> claw_api::Result<
            Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
        > {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ClawError::Provider(
                "explicit motion must not stream a model".into(),
            ))
        }
        async fn warmup(&self) -> claw_api::Result<()> {
            Ok(())
        }
        async fn models(&self) -> claw_api::Result<Vec<String>> {
            Ok(vec!["motion-owner-no-model".into()])
        }
    }

    #[derive(Clone, Copy)]
    enum Scenario {
        Bound,
        PreparationWait,
        Unbound,
        OtherThread,
        LostAck,
    }

    #[derive(Clone, Copy, Debug)]
    enum ReplaySchedule {
        BeforeHolderDrain,
        AfterHolderDrain,
    }

    #[derive(Debug, Default)]
    struct Frames {
        connections: usize,
        acquires: usize,
        moves: usize,
        stops: usize,
        stop_sequence: Option<u64>,
        prepared: usize,
    }

    async fn assert_no_new_connection(
        listener: &UnixListener,
        endpoint: &str,
        stage: &str,
        frames: &Frames,
    ) {
        match tokio::time::timeout(Duration::from_millis(25), listener.accept()).await {
            Err(_) => {}
            Ok(Err(error)) => panic!(
                "no-connection check failed: stage={stage}, endpoint={endpoint}, accept_error={error:?}, frames={frames:?}"
            ),
            Ok(Ok((stream, address))) => {
                let mut stream = BufReader::new(tokio::io::AsyncReadExt::take(stream, 512));
                let mut bytes = Vec::new();
                let first_frame = match tokio::time::timeout(
                    Duration::from_millis(100),
                    stream.read_until(b'\n', &mut bytes),
                )
                .await
                {
                    Err(_) => format!(
                        "read_timeout=100ms, bytes={}, partial={:?}",
                        bytes.len(),
                        String::from_utf8_lossy(&bytes)
                    ),
                    Ok(Err(error)) => format!(
                        "read_error={error:?}, bytes={}, partial={:?}",
                        bytes.len(),
                        String::from_utf8_lossy(&bytes)
                    ),
                    Ok(Ok(0)) => "read_eof=true, bytes=0".into(),
                    Ok(Ok(length)) => format!(
                        "bytes={length}, newline={}, first_frame={:?}",
                        bytes.last() == Some(&b'\n'),
                        String::from_utf8_lossy(&bytes)
                    ),
                };
                panic!(
                    "unexpected connection: stage={stage}, endpoint={endpoint}, address={address:?}, frames={frames:?}, {first_frame}"
                );
            }
        }
    }

    async fn answer(
        stream: &mut BufReader<tokio::net::UnixStream>,
        expected: &str,
        result: Value,
    ) -> Value {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], expected);
        stream
            .get_mut()
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        request["params"].clone()
    }

    async fn durable_action(config: &Config, action_id: &str) -> ToolActionRecord {
        let url = format!(
            "sqlite://{}?mode=ro",
            config
                .workspace
                .memory_dir
                .join("graph-checkpoints.db")
                .display()
        );
        let mut db = sqlx::SqliteConnection::connect(&url).await.unwrap();
        let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM tool_actions WHERE action_id = ?")
            .bind(action_id)
            .fetch_one(&mut db)
            .await
            .unwrap();
        db.close().await.unwrap();
        serde_json::from_slice(&data).unwrap()
    }

    async fn prepared(config: &Config, action_id: &str) {
        let record = durable_action(config, action_id).await;
        assert_eq!(record.phase, ToolActionPhase::Prepared);
        assert_eq!(record.tool_name, claw_api::microduck::MOTION_TOOL);
        assert_eq!(record.action_id, action_id);
    }

    async fn wait_outcome(
        facade: &RuntimeFacade,
        run_id: &str,
        observe_writes: bool,
    ) -> claw_api::RunSnapshot {
        let started = std::time::Instant::now();
        let mut writes: Vec<(u128, claw_runtime::GraphWriteDiagnostic)> = Vec::new();
        let mut truncated = false;
        let mut samples = tokio::time::interval(Duration::from_millis(5));
        samples.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                samples.tick().await;
                if observe_writes && let Some(page) = facade.try_run_graph_writes(run_id).unwrap() {
                    for write in page.writes {
                        let changed = writes
                            .iter()
                            .rev()
                            .find(|(_, previous)| {
                                previous.run_id == write.run_id
                                    && previous.action_id == write.action_id
                                    && previous.sequence == write.sequence
                            })
                            .is_none_or(|(_, previous)| {
                                previous.stage != write.stage || previous.finished != write.finished
                            });
                        if changed {
                            if writes.len() < 32 {
                                writes.push((started.elapsed().as_micros(), write));
                            } else {
                                truncated = true;
                            }
                        }
                    }
                    truncated |= page.truncated;
                }
                let snapshot = facade.get_run_snapshot(run_id).await.unwrap();
                if snapshot.state.is_terminal()
                    || snapshot.state == RunLifecycleState::RecoveryRequired
                {
                    return snapshot;
                }
            }
        })
        .await;
        if observe_writes {
            let samples = format!("{writes:?}");
            println!(
                "stop graph-write samples: run_id={run_id}, truncated={}, samples={}",
                truncated || samples.chars().count() > 32 * 1024,
                samples.chars().take(32 * 1024).collect::<String>()
            );
        }
        result.unwrap()
    }

    async fn wait_stop_admission(facade: &RuntimeFacade) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let slots = facade.stop_resource_snapshot();
                if slots.active == 0 && slots.waiting == 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the original stop admission must settle without replay");
    }

    async fn run_case(
        scenario: Scenario,
        replay_schedule: ReplaySchedule,
    ) -> (GraphOutcome, Frames, bool, usize) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let mut config = Config::default();
        config.workspace.root = root.into();
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.db");
        config.agent.stream = false;
        let health_socket = root.join("health.sock");
        let agent_socket = root.join("agent.sock");
        let health_listener = UnixListener::bind(&health_socket).unwrap();
        let agent_listener = UnixListener::bind(&agent_socket).unwrap();
        let services =
            start_motion_services(&config, health_socket.clone(), agent_socket.clone()).await;
        services
            .session_manager()
            .ensure_session("verified-thread", "Verified operator")
            .await
            .unwrap();
        services
            .session_manager()
            .ensure_session("other-thread", "Other operator")
            .await
            .unwrap();
        let provider = Arc::new(NoModel::default());
        let factory = provider.clone();
        let controller = Arc::new(
            RuntimeController::new(
                root.join("config.toml"),
                config.clone(),
                provider.clone(),
                services.runtime_bindings(),
                Arc::new(move |_| Ok(factory.clone())),
            )
            .unwrap(),
        );
        let facade = RuntimeFacade::new(controller, services.clone());
        if !matches!(scenario, Scenario::Unbound) {
            facade
                .bind_motion_operator("verified-thread", "verified-operator", 1000)
                .await
                .unwrap();
        }
        if matches!(scenario, Scenario::Bound) {
            facade
                .bind_motion_operator("verified-thread", "verified-operator", 1000)
                .await
                .unwrap();
            for (thread, principal, uid) in [
                ("other-thread", "verified-operator", 1000),
                ("verified-thread", "changed-operator", 1000),
                ("verified-thread", "verified-operator", 1001),
            ] {
                assert!(matches!(
                    facade.bind_motion_operator(thread, principal, uid).await,
                    Err(ClawError::PermissionDenied(_))
                ));
            }
        }
        facade.initialize().await.unwrap();
        let mut preparation_blocker = if matches!(scenario, Scenario::PreparationWait) {
            let url = format!(
                "sqlite://{}?mode=rw",
                config
                    .workspace
                    .memory_dir
                    .join("graph-checkpoints.db")
                    .display()
            );
            Some(sqlx::SqliteConnection::connect(&url).await.unwrap())
        } else {
            None
        };
        let request = |request_id: &str, thread_id: &str| CommandRequest {
            thread_id: thread_id.into(),
            request_id: request_id.into(),
            user_message: "Explicit bounded motion".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: None,
        };
        let call = |id: &str, arguments: Value| ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: claw_api::microduck::MOTION_TOOL.into(),
                arguments: arguments.to_string(),
            },
        };
        let (ready_tx, ready) = oneshot::channel();
        let (preparation_silent, preparation_silence) = oneshot::channel();
        let server_config = config.clone();
        let mut daemon = tokio::spawn(async move {
            let mut frames = Frames::default();
            let (stream, _) = agent_listener.accept().await.unwrap();
            frames.connections += 1;
            let mut stream = BufReader::new(stream);
            answer(
                &mut stream,
                "agent.observe",
                json!({"session":"boot","observation":4,"captured_ms":1000}),
            )
            .await;
            let first_observe_reply_at = std::time::Instant::now();
            answer(
                &mut stream,
                "agent.acquire",
                json!({"session":"boot","lease":"held-lease","expires_ms":2000}),
            )
            .await;
            frames.acquires += 1;
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let move_request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(move_request["method"], "agent.move");
            assert_eq!(move_request["params"]["sequence"], 1);
            let prepared_check_at = std::time::Instant::now();
            let before_prepared_check_us = first_observe_reply_at.elapsed().as_micros();
            prepared(&server_config, "original-move").await;
            let prepared_check_us = prepared_check_at.elapsed().as_micros();
            frames.prepared += 1;
            frames.moves += 1;
            stream.get_mut().write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":move_request["id"],"result":{"action_id":"original-move","accepted":true}})).as_bytes()).await.unwrap();
            answer(&mut stream, "agent.applied", json!({"applied":{"session":"boot","lease":"held-lease","action_id":"original-move","sequence":1,"observation":4,"applied_ms":1010}})).await;
            answer(&mut stream, "agent.observe", json!({"session":"boot","observation":5,"captured_ms":1020,"state":{"move":{"requested":[0.01,0,0],"applied":[0.01,0,0]}}})).await;
            let ready_at = std::time::Instant::now();
            ready_tx
                .send((
                    ready_at,
                    before_prepared_check_us,
                    prepared_check_us,
                    ready_at.duration_since(first_observe_reply_at).as_micros(),
                ))
                .unwrap();
            line.clear();
            if matches!(scenario, Scenario::PreparationWait) {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(450)) => {},
                    read = stream.read_line(&mut line) => panic!("preparation barrier allowed premature I/O or EOF: {read:?}, {line:?}"),
                    connection = agent_listener.accept() => panic!("preparation barrier opened another connection: {connection:?}"),
                }
                preparation_silent.send(()).unwrap();
            }
            tokio::select! {
                accepted = agent_listener.accept() => {
                    // Original defect: independent kernel stop admission opens
                    // another connection, which cannot acquire the held lease.
                    let (second, _) = accepted.unwrap();
                    frames.connections += 1;
                    println!(
                        "daemon second connection: stage=initial stop protocol, schedule={replay_schedule:?}, ready_elapsed_us={}, frames={frames:?}",
                        ready_at.elapsed().as_micros()
                    );
                    let mut second = BufReader::new(second);
                    answer(&mut second, "agent.observe", json!({"session":"boot","observation":6,"captured_ms":1030})).await;
                    let mut acquire = String::new();
                    second.read_line(&mut acquire).await.unwrap();
                    let acquire: Value = serde_json::from_str(&acquire).unwrap();
                    assert_eq!(acquire["method"], "agent.acquire");
                    frames.acquires += 1;
                    second.get_mut().write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":acquire["id"],"error":{"code":-32001,"message":"lease belongs to original connection"}})).as_bytes()).await.unwrap();
                },
                read = stream.read_line(&mut line) => {
                    if read.unwrap() == 0 {
                        println!(
                            "daemon original-connection EOF: stage=initial stop protocol, schedule={replay_schedule:?}, ready_elapsed_us={}, frames={frames:?}",
                            ready_at.elapsed().as_micros()
                        );
                    } else {
                        let observe: Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(observe["method"], "agent.observe");
                        stream.get_mut().write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":observe["id"],"result":{"session":"boot","observation":6,"captured_ms":1030}})).as_bytes()).await.unwrap();
                        line.clear();
                        stream.read_line(&mut line).await.unwrap();
                        let stop: Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(stop["method"], "agent.stop");
                        assert_eq!(stop["params"]["action_id"], "operator-stop");
                        assert_eq!(stop["params"]["lease"], "held-lease");
                        assert_eq!(stop["params"]["session"], "boot");
                        frames.stop_sequence = stop["params"]["sequence"].as_u64();
                        println!(
                            "daemon stop frame: stage=initial stop protocol, schedule={replay_schedule:?}, action_id={}, lease={}, session={}, sequence={}, ready_elapsed_us={}",
                            stop["params"]["action_id"],
                            stop["params"]["lease"],
                            stop["params"]["session"],
                            stop["params"]["sequence"],
                            ready_at.elapsed().as_micros()
                        );
                        prepared(&server_config, "operator-stop").await;
                        frames.prepared += 1;
                        frames.stops += 1;
                        if !matches!(scenario, Scenario::LostAck) {
                            stream.get_mut().write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":stop["id"],"result":{"action_id":"operator-stop","accepted":true}})).as_bytes()).await.unwrap();
                            answer(&mut stream, "agent.observe", json!({"session":"boot","observation":7,"captured_ms":1040,"state":{"move":{"requested":[0,0,0],"applied":[0,0,0]}}})).await;
                        }
                    }
                },
            }
            (frames, agent_listener)
        });
        let movement = facade
            .start_tool(
                request("move-request", "verified-thread"),
                call(
                    "original-move",
                    json!({"action":"move","vx":0.01,"vy":0.0,"vyaw":0.0}),
                ),
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if facade
                    .get_run_snapshot(&movement.run_id)
                    .await
                    .unwrap()
                    .state
                    == RunLifecycleState::WaitingConfirmation
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if matches!(scenario, Scenario::Bound) {
            let tool = services
                .kernel()
                .get_tool(claw_api::microduck::MOTION_TOOL)
                .unwrap();
            let arguments = json!({"action":"move","vx":0.01,"vy":0.0,"vyaw":0.0});
            let context = claw_api::ToolExecutionContext::new(&movement.trace_id, "original-move")
                .with_run_id(Some(format!(
                    "agent:{}:tool:original-move",
                    movement.trace_id
                )))
                .with_snapshot_fingerprint(Some(movement.snapshot_fingerprint.clone()));
            // Confirmation has not happened: even the correct context lacks Prepared.
            assert!(matches!(
                tool.execute_output_with_context(arguments.clone(), &context)
                    .await,
                Err(ClawError::PermissionDenied(_))
            ));
            let mut missing_run = context.clone();
            missing_run.run_id = None;
            let mut wrong_owner = context.clone();
            wrong_owner.trace_id = "forged-trace".into();
            let mut wrong_action = context.clone();
            wrong_action.action_id = "forged-action".into();
            let mut wrong_snapshot = context.clone();
            wrong_snapshot.snapshot_fingerprint = Some("forged-snapshot".into());
            for forged in [missing_run, wrong_owner, wrong_action, wrong_snapshot] {
                assert!(matches!(
                    tool.execute_output_with_context(arguments.clone(), &forged)
                        .await,
                    Err(ClawError::PermissionDenied(_))
                ));
            }
            assert!(matches!(
                tool.execute_output_with_context(json!({"action":"stop"}), &context)
                    .await,
                Err(ClawError::PermissionDenied(_))
            ));
            assert!(matches!(
                tool.execute_output(arguments).await,
                Err(ClawError::PermissionDenied(_))
            ));
            assert!(matches!(
                facade
                    .bind_motion_operator("verified-thread", "verified-operator", 1000)
                    .await,
                Err(ClawError::PermissionDenied(_))
            ));
        }
        facade.resume(&movement.run_id, true).await.unwrap();
        let (ready_at, before_prepared_check_us, prepared_check_us, first_observe_to_ready_us) =
            match tokio::time::timeout(Duration::from_secs(5), ready).await {
                Ok(Ok(timeline)) => timeline,
                _ => {
                    daemon.abort();
                    let _ = daemon.await;
                    facade.shutdown().await.unwrap();
                    panic!("original move did not exchange the daemon protocol");
                }
            };
        println!(
            "move pre-ready timeline: schedule={replay_schedule:?}, first_observe_to_prepared_check_us={before_prepared_check_us}, prepared_check_us={prepared_check_us}, first_observe_to_ready_us={first_observe_to_ready_us}"
        );
        println!(
            "stop timeline: stage=before first replay, event=move_ready_received, ready_elapsed_us={}",
            ready_at.elapsed().as_micros()
        );
        let stop_thread = if matches!(scenario, Scenario::OtherThread) {
            "other-thread"
        } else {
            "verified-thread"
        };
        let stop_request = request("stop-request", stop_thread);
        let stop_call = call("operator-stop", json!({"action":"stop"}));
        if let Some(blocker) = &mut preparation_blocker {
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut *blocker)
                .await
                .unwrap();
        }
        let stopped = facade
            .start_tool(stop_request.clone(), stop_call.clone())
            .await
            .unwrap();
        if let Some(mut blocker) = preparation_blocker {
            preparation_silence.await.unwrap();
            // Explicit tools save their Agent checkpoint before starting the leaf graph.
            let saved: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM checkpoints WHERE trace_id = ?")
                    .bind(&stopped.trace_id)
                    .fetch_one(&mut blocker)
                    .await
                    .unwrap();
            assert_eq!(
                saved, 0,
                "the stop checkpoint must not bypass the writer lock"
            );
            let snapshot = facade.get_run_snapshot(&stopped.run_id).await.unwrap();
            assert!(!snapshot.state.is_terminal());
            assert_ne!(snapshot.state, RunLifecycleState::RecoveryRequired);
            sqlx::query("ROLLBACK").execute(&mut blocker).await.unwrap();
            blocker.close().await.unwrap();
        }
        println!(
            "stop timeline: stage=before first replay, event=start_tool_returned, ready_elapsed_us={}",
            ready_at.elapsed().as_micros()
        );
        let terminal = wait_outcome(&facade, &stopped.run_id, true).await;
        println!(
            "stop timeline: stage=before first replay, event=wait_outcome_returned, ready_elapsed_us={}, state={:?}",
            ready_at.elapsed().as_micros(),
            terminal.state
        );
        let outcome = facade.tool_outcome(&stopped.run_id).await.unwrap();
        let diagnostic = facade.run_diagnostics(&stopped.run_id, None).await.unwrap();
        println!(
            "durable stop state={:?}, worker_settled={:?}, stop_slots={:?}",
            terminal.state,
            diagnostic.worker_settled,
            facade.stop_resource_snapshot()
        );
        let details = format!(
            "outcome={outcome:?}, graph_writes={:?}",
            diagnostic.graph_writes
        );
        println!(
            "durable stop details: chars={}, truncated={}, {}",
            details.chars().count(),
            details.chars().count() > 16 * 1024,
            details.chars().take(16 * 1024).collect::<String>()
        );
        let stop_record = durable_action(&config, "operator-stop").await;
        println!(
            "durable stop record: phase={:?}, error={:?}, result_metadata={:?}",
            stop_record.phase, stop_record.error, stop_record.result_metadata
        );
        // A durable result can precede worker cleanup; replay still uses bounded admission.
        wait_stop_admission(&facade).await;
        let replayed_before_drain = match replay_schedule {
            ReplaySchedule::BeforeHolderDrain => {
                println!(
                    "stop timeline: stage=before first replay, schedule={replay_schedule:?}, run_id={}, trace_id={}, action_id=operator-stop, ready_elapsed_us={}",
                    stopped.run_id,
                    stopped.trace_id,
                    ready_at.elapsed().as_micros()
                );
                let replayed = facade
                    .start_tool(stop_request.clone(), stop_call.clone())
                    .await
                    .unwrap();
                assert_eq!(replayed.run_id, stopped.run_id);
                assert_eq!(replayed.trace_id, stopped.trace_id);
                Some(replayed)
            }
            ReplaySchedule::AfterHolderDrain => None,
        };
        wait_outcome(&facade, &movement.run_id, false).await;
        let (frames, agent_listener) =
            match tokio::time::timeout(Duration::from_secs(5), &mut daemon).await {
                Ok(result) => result.unwrap(),
                Err(error) => {
                    daemon.abort();
                    let _ = daemon.await;
                    facade.shutdown().await.unwrap();
                    panic!("daemon failed to drain: {error}");
                }
            };
        println!(
            "stop timeline: stage=after holder drain, schedule={replay_schedule:?}, event=daemon_joined, ready_elapsed_us={}, frames={frames:?}",
            ready_at.elapsed().as_micros()
        );
        if matches!(replay_schedule, ReplaySchedule::AfterHolderDrain) {
            assert_no_new_connection(&health_listener, "health", "before first replay", &frames)
                .await;
            assert_no_new_connection(&agent_listener, "agent", "before first replay", &frames)
                .await;
        }
        let lost_ack_frames = (
            frames.connections,
            frames.acquires,
            frames.moves,
            frames.stops,
            frames.stop_sequence,
            frames.prepared,
        );
        if matches!(scenario, Scenario::LostAck)
            && matches!(replay_schedule, ReplaySchedule::AfterHolderDrain)
        {
            assert_eq!(
                lost_ack_frames,
                (1, 1, 1, 1, Some(2), 2),
                "lost stop ACK requires the original stop frame: schedule={replay_schedule:?}"
            );
        }
        let replayed = match replayed_before_drain {
            Some(replayed) => replayed,
            None => facade
                .start_tool(stop_request.clone(), stop_call.clone())
                .await
                .unwrap(),
        };
        assert_eq!(replayed.run_id, stopped.run_id);
        assert_eq!(replayed.trace_id, stopped.trace_id);
        let replay = replayed.replay;
        if matches!(scenario, Scenario::LostAck) {
            assert_eq!(terminal.state, RunLifecycleState::RecoveryRequired);
        } else {
            assert!(
                terminal.state.is_terminal()
                    || terminal.state == RunLifecycleState::RecoveryRequired
            );
        }
        assert_no_new_connection(
            &health_listener,
            "health",
            "after first replay, before first shutdown",
            &frames,
        )
        .await;
        assert_no_new_connection(
            &agent_listener,
            "agent",
            "after first replay, before first shutdown",
            &frames,
        )
        .await;
        if matches!(scenario, Scenario::LostAck)
            && matches!(replay_schedule, ReplaySchedule::BeforeHolderDrain)
        {
            assert_eq!(
                lost_ack_frames,
                (1, 1, 1, 1, Some(2), 2),
                "lost stop ACK requires the original stop frame: schedule={replay_schedule:?}"
            );
        }
        let graphs = [
            (
                format!("agent:{}:tool:original-move", movement.trace_id),
                "original-move",
            ),
            (
                format!("agent:{}:tool:operator-stop", stopped.trace_id),
                "operator-stop",
            ),
        ];
        let mut phases = Vec::new();
        if matches!(scenario, Scenario::LostAck) {
            for (graph, action) in &graphs {
                let record = durable_action(&config, action).await;
                assert_eq!(record.run_id, *graph);
                assert_eq!(record.action_id, *action);
                if *action == "operator-stop" {
                    assert_eq!(record.phase, ToolActionPhase::Uncertain);
                }
                phases.push(record.phase);
            }
        }
        facade.shutdown().await.unwrap();
        if matches!(scenario, Scenario::LostAck) {
            drop(facade);
            drop(services);
            let reopened_services =
                start_motion_services(&config, health_socket, agent_socket).await;
            let factory = provider.clone();
            let controller = Arc::new(
                RuntimeController::new(
                    root.join("config.toml"),
                    config.clone(),
                    provider.clone(),
                    reopened_services.runtime_bindings(),
                    Arc::new(move |_| Ok(factory.clone())),
                )
                .unwrap(),
            );
            let reopened = RuntimeFacade::new(controller, reopened_services.clone());
            reopened
                .bind_motion_operator("verified-thread", "verified-operator", 1000)
                .await
                .unwrap();
            reopened.initialize().await.unwrap();
            let restored = reopened.start_tool(stop_request, stop_call).await.unwrap();
            assert!(restored.replay);
            assert_eq!(restored.run_id, stopped.run_id);
            assert_eq!(restored.trace_id, stopped.trace_id);
            assert_eq!(restored.snapshot_fingerprint, stopped.snapshot_fingerprint);
            assert_eq!(
                reopened
                    .get_run_snapshot(&restored.run_id)
                    .await
                    .unwrap()
                    .state,
                RunLifecycleState::RecoveryRequired
            );
            let restored_outcome = reopened.tool_outcome(&restored.run_id).await.unwrap();
            assert!(
                matches!(
                    &restored_outcome,
                    GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
                ),
                "{restored_outcome:?}"
            );
            assert!(matches!(reopened.resume(&restored.run_id, true).await,
                Err(claw_runtime::RuntimeFacadeError::Claw(ClawError::Config(reason))) if reason.contains("not waiting for confirmation")));
            for ((graph, action), phase) in graphs.iter().zip(phases) {
                let record = durable_action(&config, action).await;
                assert_eq!(record.run_id, *graph);
                assert_eq!(record.action_id, *action);
                assert_eq!(record.phase, phase);
            }
            assert_no_new_connection(
                &agent_listener,
                "agent",
                "after restart, before reopened shutdown",
                &frames,
            )
            .await;
            assert_no_new_connection(
                &health_listener,
                "health",
                "after restart, before reopened shutdown",
                &frames,
            )
            .await;
            assert_eq!(provider.0.load(Ordering::SeqCst), 0);
            reopened.shutdown().await.unwrap();
            println!(
                "lost stop ACK: reopened original run and Uncertain records, no socket I/O or provider replay"
            );
        }
        (outcome, frames, replay, provider.0.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn facade_stop_on_authenticated_owner_uses_original_lease_and_durable_action() {
        let (outcome, frames, replay, models) =
            run_case(Scenario::Bound, ReplaySchedule::AfterHolderDrain).await;
        assert!(
            matches!(&outcome, GraphOutcome::Completed(result) if result.state == claw_api::ExecutionState::Succeeded),
            "{outcome:?}, {frames:?}"
        );
        let GraphOutcome::Completed(result) = outcome else {
            unreachable!()
        };
        let value = result.output.structured_value().unwrap();
        assert_eq!(value["controlled_action_id"], "original-move");
        assert_eq!(value["safe_state"], "unconfirmed");
        assert_eq!(frames.connections, 1);
        assert_eq!(frames.acquires, 1);
        assert_eq!(frames.moves, 1);
        assert_eq!(frames.stops, 1);
        assert_eq!(frames.stop_sequence, Some(2));
        assert_eq!(frames.prepared, 2);
        assert!(replay);
        assert_eq!(models, 0);
    }

    #[tokio::test]
    async fn facade_stop_checkpoint_wait_outlives_holder_without_reconnect_or_early_io() {
        let (outcome, frames, replay, models) =
            run_case(Scenario::PreparationWait, ReplaySchedule::AfterHolderDrain).await;
        assert!(
            matches!(&outcome, GraphOutcome::Completed(result) if result.state == claw_api::ExecutionState::Succeeded),
            "{outcome:?}, {frames:?}"
        );
        assert_eq!(
            (
                frames.connections,
                frames.acquires,
                frames.moves,
                frames.stops
            ),
            (1, 1, 1, 1)
        );
        assert_eq!(frames.stop_sequence, Some(2));
        assert_eq!(frames.prepared, 2);
        assert!(replay);
        assert_eq!(models, 0);
    }

    #[tokio::test]
    async fn facade_same_thread_without_host_binding_does_not_grant_cross_run_ownership() {
        let (outcome, frames, replay, models) =
            run_case(Scenario::Unbound, ReplaySchedule::AfterHolderDrain).await;
        assert!(
            !matches!(&outcome, GraphOutcome::Completed(result) if result.state == claw_api::ExecutionState::Succeeded)
        );
        assert_eq!(frames.connections, 1);
        assert_eq!(frames.acquires, 1);
        assert_eq!(frames.stops, 0);
        assert!(replay);
        assert_eq!(models, 0);
    }

    #[tokio::test]
    async fn facade_bound_operator_cannot_stop_another_thread() {
        let (outcome, frames, replay, models) =
            run_case(Scenario::OtherThread, ReplaySchedule::AfterHolderDrain).await;
        assert!(
            !matches!(&outcome, GraphOutcome::Completed(result) if result.state == claw_api::ExecutionState::Succeeded)
        );
        assert_eq!(frames.connections, 1);
        assert_eq!(frames.acquires, 1);
        assert_eq!(frames.stops, 0);
        assert!(replay);
        assert_eq!(models, 0);
    }

    #[tokio::test]
    async fn facade_lost_stop_ack_keeps_separate_recovery_record_and_zero_replay_io() {
        assert_lost_stop_ack(ReplaySchedule::AfterHolderDrain).await;
    }

    #[tokio::test]
    async fn facade_lost_stop_ack_original_replay_schedule_keeps_zero_replay_io() {
        assert_lost_stop_ack(ReplaySchedule::BeforeHolderDrain).await;
    }

    async fn assert_lost_stop_ack(replay_schedule: ReplaySchedule) {
        let (outcome, frames, replay, models) = run_case(Scenario::LostAck, replay_schedule).await;
        assert!(
            matches!(
                &outcome,
                GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
            ),
            "{outcome:?}"
        );
        assert_eq!(frames.connections, 1);
        assert_eq!(frames.acquires, 1);
        assert_eq!(frames.moves, 1);
        assert_eq!(frames.stops, 1);
        assert_eq!(frames.stop_sequence, Some(2));
        assert_eq!(frames.prepared, 2);
        assert!(replay);
        assert_eq!(models, 0);
    }

    struct FakeRobotd(std::process::Child);

    impl Drop for FakeRobotd {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    async fn start_fakeio(root: &Path) -> (FakeRobotd, Arc<RuntimeFacade>, Arc<NoModel>) {
        use std::os::unix::fs::MetadataExt;

        let binary = std::env::var_os("CLAW_MICRODUCK_ROBOTD")
            .expect("the explicit FakeIo gate must provide its pinned binary");
        let health = root.join("health.sock");
        let agent = root.join("agent.sock");
        let log = root.join("robotd.log");
        let stdout = std::fs::File::create(&log).unwrap();
        let mut daemon = FakeRobotd(
            std::process::Command::new(binary)
                .args(["--fake", "--no-policy", "--socket"])
                .arg(&health)
                .arg("--agent-socket")
                .arg(&agent)
                .stdout(stdout.try_clone().unwrap())
                .stderr(stdout)
                .spawn()
                .unwrap(),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                assert!(
                    daemon.0.try_wait().unwrap().is_none(),
                    "FakeIo daemon exited before its sockets appeared"
                );
                if health.exists() && agent.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut config = Config::default();
        config.workspace.root = root.into();
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.db");
        config.agent.stream = false;
        let services = start_motion_services(&config, health, agent).await;
        services
            .session_manager()
            .ensure_session("fakeio-thread", "FakeIo operator")
            .await
            .unwrap();
        let provider = Arc::new(NoModel::default());
        let factory = provider.clone();
        let controller = Arc::new(
            RuntimeController::new(
                root.join("config.toml"),
                config,
                provider.clone(),
                services.runtime_bindings(),
                Arc::new(move |_| Ok(factory.clone())),
            )
            .unwrap(),
        );
        let facade = RuntimeFacade::new(controller, services.clone());
        facade
            .bind_motion_operator(
                "fakeio-thread",
                "fakeio-operator",
                std::fs::metadata(root).unwrap().uid(),
            )
            .await
            .unwrap();
        facade.initialize().await.unwrap();
        (daemon, facade, provider)
    }

    async fn fakeio_write(agent: &Path, move_id: &str) -> (AgentClient<UnixStream>, Applied) {
        let mut observer = AgentClient::connect(agent, Duration::from_secs(1))
            .await
            .unwrap();
        let applied = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match observer.applied().await {
                    Ok(Some(applied)) if applied.action_id == move_id => break applied,
                    Ok(_) | Err(AgentError::Rejected { .. }) => {
                        tokio::time::sleep(Duration::from_millis(5)).await
                    }
                    error => panic!("FakeIo write evidence was lost: {error:?}"),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(applied.sequence, 1);
        (observer, applied)
    }

    async fn facade_control(
        root: &Path,
        facade: &Arc<RuntimeFacade>,
        move_id: &str,
        stop_id: &str,
        paired: bool,
    ) -> Value {
        let request = |request_id: &str| CommandRequest {
            thread_id: "fakeio-thread".into(),
            request_id: request_id.into(),
            user_message: "Bounded FakeIo control".into(),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
            skill_invocations: None,
        };
        let call = |id: &str, arguments: Value| ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: claw_api::microduck::MOTION_TOOL.into(),
                arguments: arguments.to_string(),
            },
        };
        let started = Instant::now();
        let movement = facade
            .start_tool(
                request(&format!("{move_id}-request")),
                call(
                    move_id,
                    json!({"action":"move","vx":0.01,"vy":0.0,"vyaw":0.0}),
                ),
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if facade
                    .get_run_snapshot(&movement.run_id)
                    .await
                    .unwrap()
                    .state
                    == RunLifecycleState::WaitingConfirmation
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut events = facade.subscribe();
        facade.resume(&movement.run_id, true).await.unwrap();
        let agent = root.join("agent.sock");
        let (mut observer, applied) = tokio::select! {
            write = fakeio_write(&agent, move_id) => write,
            failure = async {
                loop {
                    let event = events.recv().await.unwrap();
                    if event.run_id.as_deref() == Some(&movement.run_id)
                        && (matches!(event.state, RunLifecycleState::Failed
                            | RunLifecycleState::Cancelled | RunLifecycleState::RecoveryRequired)
                            || matches!(event.kind, claw_api::RuntimeEventKind::ToolCompleted { is_error: true, .. }))
                    {
                        break event;
                    }
                }
            } => {
                let outcome = facade.tool_outcome(&movement.run_id).await;
                panic!("{move_id} failed before matching Applied: {failure:?}, {outcome:?}");
            }
        };
        let stop_started = Instant::now();
        drop(events);
        let stop_request = request(&format!("{stop_id}-request"));
        let stop_call = call(stop_id, json!({"action":"stop"}));
        let stop = async {
            let stopping = facade
                .start_tool(stop_request.clone(), stop_call.clone())
                .await
                .unwrap();
            wait_outcome(facade, &stopping.run_id, !paired).await;
            let stopped = facade.tool_outcome(&stopping.run_id).await.unwrap();
            (stopping, stopped)
        };
        let (stopping, stopped) = if paired {
            tokio::time::timeout_at(stop_deadline(stop_started).into(), stop)
                .await
                .expect("facade stop reply exceeded the diagnostic deadline")
        } else {
            stop.await
        };
        assert!(
            matches!(&stopped, GraphOutcome::Completed(result) if result.state == claw_api::ExecutionState::Succeeded),
            "{stopped:?}"
        );
        let GraphOutcome::Completed(result) = stopped else {
            unreachable!()
        };
        let output = result.output.structured_value().unwrap();
        assert_eq!(output["control_source"], "original_connection");
        assert_eq!(output["controlled_action_id"], move_id);
        assert_eq!(output["session"], applied.session);
        assert_eq!(output["safe_state"], "unconfirmed");
        let mut sample = Value::Null;
        if paired {
            assert!(!movement.replay && !stopping.replay);
            assert_eq!(output["action_id"], stop_id);
            sample = sample_clear(&mut observer, &applied, started, stop_started).await;
            sample["move_run_id"] = json!(movement.run_id);
            sample["stop_run_id"] = json!(stopping.run_id);
        }
        wait_outcome(facade, &movement.run_id, false).await;
        let url = format!(
            "sqlite://{}?mode=ro",
            root.join("runtime/graph-checkpoints.db").display()
        );
        let mut records = sqlx::SqliteConnection::connect(&url).await.unwrap();
        for (run, action) in [(&movement, move_id), (&stopping, stop_id)] {
            let graph_id = format!("agent:{}:tool:{action}", run.trace_id);
            let data: Vec<u8> =
                sqlx::query_scalar("SELECT data FROM tool_actions WHERE action_id = ?")
                    .bind(action)
                    .fetch_one(&mut records)
                    .await
                    .unwrap();
            let record: ToolActionRecord = serde_json::from_slice(&data).unwrap();
            assert_eq!(record.run_id, graph_id);
            assert_eq!(record.phase, ToolActionPhase::Committed);
            assert_eq!(record.action_id, action);
        }
        records.close().await.unwrap();
        wait_stop_admission(facade).await;
        if paired {
            return sample;
        }
        let replay = facade.start_tool(stop_request, stop_call).await.unwrap();
        assert!(replay.replay);
        assert_eq!(replay.run_id, stopping.run_id);
        assert_eq!(replay.trace_id, stopping.trace_id);
        sample
    }

    #[tokio::test]
    #[ignore = "requires the pinned FakeIo robotd binary in CLAW_MICRODUCK_ROBOTD"]
    async fn pinned_fakeio_facade_move_and_stop_share_original_control_and_commit_separate_actions()
    {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let (daemon, facade, provider) = start_fakeio(root).await;
        facade_control(root, &facade, "fakeio-move", "fakeio-stop", false).await;
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        facade.shutdown().await.unwrap();
        drop(daemon);
        assert!(std::fs::metadata(root.join("robotd.log")).unwrap().len() <= 512 * 1024);
        println!(
            "FakeIo: matching move write, original-connection stop, separate durable actions, zero provider calls, replay without redispatch"
        );
    }

    fn stop_deadline(started: Instant) -> Instant {
        started + Duration::from_millis(MOTION_TIMEOUT_MS)
    }

    // Both paths end at an independent fresh frame after the stop reply. A zero
    // velocity intent and a FakeIo cycle write cannot prove a physical stop.
    async fn sample_clear(
        observer: &mut AgentClient<UnixStream>,
        applied: &Applied,
        started: Instant,
        stop_started: Instant,
    ) -> Value {
        // The daemon decays applied velocity over many frames after accepting stop.
        // Charge both callers' reply and observation to the same total diagnostic budget.
        let replied = Instant::now();
        let deadline = stop_deadline(stop_started);
        assert!(replied <= deadline, "late stop reply");
        let cleared = tokio::time::timeout_at(deadline.into(), async {
            loop {
                match observer.observe().await {
                    Ok(frame) => {
                        assert_eq!(frame.session, applied.session);
                        if frame.observation > applied.observation
                            && frame.captured_ms > applied.applied_ms
                            && frame
                                .state
                                .as_ref()
                                .and_then(|s| s.movement.as_ref())
                                .is_some_and(|m| {
                                    m.requested
                                        .iter()
                                        .chain(&m.applied)
                                        .all(|v| v.abs() <= f64::from(f32::EPSILON))
                                })
                        {
                            break frame;
                        }
                    }
                    Err(AgentError::Rejected {
                        code: -32000,
                        message,
                    }) if message == "busy" => {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Err(error) => panic!("FakeIo clear observation failed: {error:?}"),
                }
            }
        })
        .await
        .expect("fresh zero intent after stop");
        let ended = Instant::now();
        assert!(ended <= deadline, "late clear observation");
        json!({
            "session": applied.session, "move_observation": applied.observation,
            "move_sequence": applied.sequence, "applied_ms": applied.applied_ms,
            "clear_observation": cleared.observation, "clear_ms": cleared.captured_ms,
            "move_us": stop_started.duration_since(started).as_micros(),
            "stop_reply_us": replied.duration_since(stop_started).as_micros(),
            "observe_clear_us": ended.duration_since(replied).as_micros(),
            "stop_us": ended.duration_since(stop_started).as_micros(),
            "total_us": ended.duration_since(started).as_micros(),
            "physical_execution": "unknown",
        })
    }

    async fn bridge_control(agent: &Path, move_id: &str, stop_id: &str) -> Value {
        let started = Instant::now();
        let mut client = AgentClient::connect(agent, Duration::from_millis(MOTION_TIMEOUT_MS))
            .await
            .unwrap();
        let before = client.observe().await.unwrap();
        let lease = client.acquire().await.unwrap().clone();
        assert_eq!(before.session, lease.session);
        let deadline_ms = before
            .captured_ms
            .checked_add(MOTION_DEADLINE_HORIZON_MS)
            .unwrap();
        let moved = client
            .move_action(MoveAction {
                action_id: move_id.into(),
                sequence: 1,
                deadline_ms,
                observation: before.observation,
                vx: 0.01,
                vy: 0.0,
                vyaw: 0.0,
            })
            .await
            .unwrap();
        assert_eq!(moved.action_id, move_id);
        assert!(moved.accepted);
        let (mut observer, applied) = fakeio_write(agent, move_id).await;
        let stop_started = Instant::now();
        assert_eq!(applied.session, before.session);
        assert_eq!(applied.lease, lease.lease);
        assert_eq!(applied.observation, before.observation);
        assert!((before.captured_ms..=deadline_ms).contains(&applied.applied_ms));
        let stopped = tokio::time::timeout_at(stop_deadline(stop_started).into(), async {
            let current = client.observe().await.unwrap();
            assert_eq!(current.session, before.session);
            client
                .stop(StopAction {
                    action_id: stop_id.into(),
                    sequence: 2,
                    deadline_ms: current
                        .captured_ms
                        .checked_add(MOTION_DEADLINE_HORIZON_MS)
                        .unwrap(),
                })
                .await
                .unwrap()
        })
        .await
        .expect("bridge stop reply exceeded the diagnostic deadline");
        assert_eq!(stopped.action_id, stop_id);
        assert!(stopped.accepted);
        sample_clear(&mut observer, &applied, started, stop_started).await
    }

    #[tokio::test]
    #[ignore = "requires the pinned FakeIo robotd binary in CLAW_MICRODUCK_ROBOTD"]
    async fn paired_fakeio_bridge_and_facade() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let (daemon, facade, provider) = start_fakeio(root).await;
        let mut session = None;
        for pair in 0..20 {
            let order = if pair % 2 == 0 {
                ["bridge", "facade"]
            } else {
                ["facade", "bridge"]
            };
            for arm in order {
                let move_id = format!("{arm}-{pair}-move");
                let stop_id = format!("{arm}-{pair}-stop");
                let mut marker = json!({
                    "event": "start", "pair": pair, "arm": arm, "pid": std::process::id(),
                    "runtime_dir": root.join("runtime"), "move_id": move_id, "stop_id": stop_id,
                });
                println!("FAKEIO_PAIR {marker}");
                let sample = if arm == "bridge" {
                    bridge_control(&root.join("agent.sock"), &move_id, &stop_id).await
                } else {
                    facade_control(root, &facade, &move_id, &stop_id, true).await
                };
                let actual = sample["session"].as_str().unwrap();
                let expected = session.get_or_insert_with(|| actual.to_owned());
                assert_eq!(actual, expected.as_str());
                let model_calls = provider.0.load(Ordering::SeqCst);
                assert_eq!(model_calls, 0);
                marker["event"] = json!("end");
                marker["model_calls"] = json!(model_calls);
                marker["sample"] = sample;
                println!("FAKEIO_PAIR {marker}");
            }
        }
        facade.shutdown().await.unwrap();
        drop(daemon);
    }
}
