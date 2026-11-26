#![cfg(all(unix, feature = "robot"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{
    Action, ActionKind, ClawError, Tool, ToolCompletionEvidence, ToolLocalWorkLifetime,
    ToolPolicyHint, ToolRecoveryCapabilities, ToolRisk,
};
use claw_device_bridge::microduck_agent::{AgentClient, AgentError, MoveAction};
use claw_runtime::{
    CheckpointStore, ExecutionKernel, GraphCommand, GraphOutcome, GraphRunner, Interrupt,
    SqliteCheckpointStore, ToolActionPhase,
};
use claw_tools::{PolicyGate, ToolRegistry};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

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
async fn prepared_action_child() {
    let Some(root) = std::env::var_os("FSQ_MICRODUCK_CRASH_TEST_ROOT") else {
        return;
    };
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
            .args(["--exact", "prepared_action_child", "--nocapture"])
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
