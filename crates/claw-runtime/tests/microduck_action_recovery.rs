#![cfg(all(unix, feature = "robot"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claw_api::{Action, ActionKind, ClawError, Tool, ToolPolicyHint, ToolRisk};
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

    async fn execute(&self, _: Value) -> claw_api::Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut client = AgentClient::connect(&self.socket, Duration::from_secs(2))
            .await
            .map_err(|e| ClawError::Tool(e.to_string()))?;
        let observation = client
            .observe()
            .await
            .map_err(|e| ClawError::Tool(e.to_string()))?;
        client
            .acquire()
            .await
            .map_err(|e| ClawError::Tool(e.to_string()))?;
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
            other => panic!("expected uncertain fake move, got {other:?}"),
        }
    }
}

fn runner(
    socket: PathBuf,
    store: Arc<SqliteCheckpointStore>,
    calls: Arc<AtomicUsize>,
    prepared: Arc<AtomicBool>,
) -> GraphRunner {
    let mut registry = ToolRegistry::new();
    registry
        .register(FakeMoveTool {
            socket,
            store: store.clone(),
            calls,
            prepared_before_send: prepared,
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
    let graph = runner(socket, reopened.clone(), calls.clone(), prepared);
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
