//! Assembly-level extension contract tests.
//!
//! The runtime itself names no concrete extension; these tests wire the
//! Microduck extension through the generic `start_with_extension` entry and
//! exercise the host assembly, skill registration, and checkpoint durability
//! boundaries. The Microduck tool implementation lives in `claw-microduck`.

#![cfg(all(feature = "robot", unix))]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use claw_api::extension::ExtensionSockets;
use claw_api::microduck::{MOTION_DEADLINE_HORIZON_MS, MOTION_TOOL};
use claw_api::{Action, ActionKind};
use claw_config::Config;
use claw_runtime::{
    CheckpointStore, ExecutionKernel, GraphCommand, GraphOutcome, GraphRunner, Interrupt,
    RuntimeProfile, RuntimeServices, SqliteCheckpointStore, ToolActionPhase,
};
use claw_tools::{PolicyGate, ToolRegistry};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

/// The shipped skill sources at the repository root. The motion skill there
/// is the artifact the contract tests exercise end to end.
fn shipped_skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills")
}

fn config_with_skill_source(root: &Path, skills: PathBuf) -> Config {
    let mut config = Config::default();
    config.workspace.root = root.to_path_buf();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("tmp");
    config.memory.path = root.join("memory.db");
    config.extensions.skills = vec![claw_config::SkillSourceConfig {
        path: skills,
        required: false,
        // 保持既有行为：技能模型调用仅由任务预算自身期限约束。
        timeout_ms: None,
    }];
    config
}

#[tokio::test]
async fn motion_skill_dropped_on_health_only_host() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("robotd.sock");
    // Bind the health socket so assembly can canonicalize the path; the
    // daemon itself is never contacted by assembly.
    let _health_listener = UnixListener::bind(&socket).unwrap();
    let config = config_with_skill_source(root.path(), shipped_skills_dir());
    let extension = claw_microduck::MicroduckExtensionImpl::health_only().unwrap();
    let services = RuntimeServices::start_with_extension(
        &config,
        RuntimeProfile::PcAgent,
        Some(Arc::new(extension)),
        ExtensionSockets {
            health: Some(socket.clone()),
            agent: None,
        },
        vec!["device-read".into()],
        Vec::new(),
    )
    .await
    .unwrap();
    assert!(
        services
            .skills()
            .iter()
            .all(|template| template.id != "microduck-motion-intent"),
        "the motion skill must be dropped from a health-only host, got: {:?}",
        services
            .skills()
            .iter()
            .map(|t| t.id.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        services.extension_diagnostics().iter().any(|diagnostic| {
            diagnostic.message.contains("microduck-motion-intent")
                && diagnostic.message.contains("references missing tool")
        }),
        "the drop must be explained by a missing-tool diagnostic: {:?}",
        services.extension_diagnostics()
    );
    services.shutdown().await.unwrap();
}

#[tokio::test]
async fn motion_skill_reports_ungranted_capability() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("robotd.sock");
    let _health_listener = UnixListener::bind(&socket).unwrap();
    let config = config_with_skill_source(root.path(), shipped_skills_dir());
    let extension = claw_microduck::MicroduckExtensionImpl::health_only().unwrap();
    let services = RuntimeServices::start_with_extension(
        &config,
        RuntimeProfile::PcAgent,
        Some(Arc::new(extension)),
        ExtensionSockets {
            health: Some(socket),
            agent: None,
        },
        vec!["device-read".into()],
        Vec::new(),
    )
    .await
    .unwrap();
    assert!(
        services.extension_diagnostics().iter().any(|diagnostic| {
            diagnostic.message.contains("microduck-motion-intent")
                && diagnostic
                    .message
                    .contains("requires ungranted capability 'device-write'")
        }),
        "the health-only host must report the ungranted device-write capability: {:?}",
        services.extension_diagnostics()
    );
    services.shutdown().await.unwrap();
}

#[tokio::test]
async fn microduck_motion_graph_persists_prepared_before_the_move_frame() {
    const RUN_ID: &str = "microduck-motion-graph-run";
    const ACTION_ID: &str = "microduck-motion-move";

    let temp = tempfile::tempdir().unwrap();
    // The motion tool speaks to the dedicated agent socket; this fake
    // listener plays that role.
    let socket = temp.path().join("robotd-agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let database_url = format!(
        "sqlite://{}?mode=rwc",
        temp.path().join("graph.db").display()
    );
    let store = Arc::new(SqliteCheckpointStore::new(&database_url).await.unwrap());
    let moves = Arc::new(AtomicUsize::new(0));
    let fake_store = Arc::clone(&store);
    let fake_moves = Arc::clone(&moves);
    let fake = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        for (method, result) in [
            (
                "agent.observe",
                json!({"session": "fake", "observation": 4, "captured_ms": 1_000}),
            ),
            (
                "agent.acquire",
                json!({"session": "fake", "lease": "fake-lease", "expires_ms": 1_500}),
            ),
        ] {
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
        }
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "agent.move");
        assert_eq!(request["params"]["action_id"], ACTION_ID);
        assert_eq!(request["params"]["observation"], 4);
        assert_eq!(
            request["params"]["deadline_ms"],
            1_000 + MOTION_DEADLINE_HORIZON_MS
        );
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
        // Drop without replying: the acknowledgment is lost, so the
        // action stays uncertain and must never be replayed.
    });

    let registry = ToolRegistry::with_tools(vec![Arc::new(
        claw_microduck::motion::MicroduckMotionTool::new(socket),
    )]);
    let policy = PolicyGate::default().with_capabilities(["device-write"]);
    let runner = GraphRunner::new(
        Arc::new(ExecutionKernel::new(registry, policy)),
        Arc::clone(&store) as Arc<dyn CheckpointStore>,
    );
    let command = |run_id: &'static str| GraphCommand::Start {
        run_id: run_id.into(),
        thread_id: "thread".into(),
        goal: "queue one bounded motion".into(),
        action: Action::new(
            ACTION_ID,
            ActionKind::Custom(MOTION_TOOL.into()),
            MOTION_TOOL,
            json!({"action": "move", "vx": 0.01, "vy": 0.0, "vyaw": 0.0}),
        ),
    };
    assert!(matches!(
        runner.command(command(RUN_ID)).await,
        GraphOutcome::Interrupted(Interrupt::Confirmation { .. })
    ));
    let outcome = runner
        .command(GraphCommand::Resume {
            run_id: RUN_ID.into(),
            approved: true,
        })
        .await;
    fake.await.unwrap();
    assert_eq!(moves.load(Ordering::SeqCst), 1);
    assert!(
        matches!(
            outcome,
            GraphOutcome::Interrupted(Interrupt::UncertainSideEffect { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(
        store
            .load_action(RUN_ID, ACTION_ID)
            .await
            .unwrap()
            .unwrap()
            .phase,
        ToolActionPhase::Uncertain
    );

    // Reopening the same run must not resend the move frame.
    for outcome in [
        runner.command(command(RUN_ID)).await,
        runner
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
    assert_eq!(moves.load(Ordering::SeqCst), 1);
    drop(runner);
    store.close().await;
}
