use std::sync::Arc;
use std::time::Duration;

use claw_api::{RunLifecycleState, RuntimeEvent, RuntimeEventKind};
use claw_runtime::{RequestIdentity, RuntimeEventPersistence, SessionManager};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};
use tokio::sync::oneshot;

struct TestRoot(Option<tempfile::TempDir>);

impl TestRoot {
    fn path(&self) -> &std::path::Path {
        self.0.as_ref().unwrap().path()
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let path = self.0.take().unwrap().keep();
            eprintln!("preserved failing WAL fixture at {}", path.display());
        }
    }
}

fn event(sequence: u64) -> RuntimeEvent {
    RuntimeEvent {
        thread_id: "wal-thread".into(),
        request_id: "wal-request".into(),
        trace_id: "wal-trace".into(),
        run_id: Some("wal-run".into()),
        agent_id: Some("wal-agent".into()),
        sequence,
        snapshot_fingerprint: "sha256:wal-test".into(),
        state: if sequence == 1 {
            RunLifecycleState::Accepted
        } else {
            RunLifecycleState::Running
        },
        kind: if sequence == 1 {
            RuntimeEventKind::Accepted
        } else if sequence.is_multiple_of(2) {
            RuntimeEventKind::ToolStarted {
                action_id: format!("action-{}", sequence / 2),
                tool_name: "test-tool".into(),
            }
        } else {
            RuntimeEventKind::ToolCompleted {
                action_id: format!("action-{}", sequence / 2),
                tool_name: "test-tool".into(),
                output: "done".into(),
                is_error: false,
            }
        },
    }
}

async fn persist_event(sessions: &SessionManager, sequence: u64) {
    let event = event(sequence);
    sessions
        .persist_runtime_event(
            "runtime",
            RuntimeEventPersistence {
                event: &event,
                messages: &[],
                recovery_action: None,
                ack_required: false,
                ecc: None,
            },
        )
        .await
        .unwrap();
}

async fn checkpoint(connection: &mut SqliteConnection, mode: &str) -> (i64, i64, i64) {
    let pragma = match mode {
        "PASSIVE" => "PRAGMA wal_checkpoint(PASSIVE)",
        "NOOP" => "PRAGMA wal_checkpoint(NOOP)",
        "TRUNCATE" => "PRAGMA wal_checkpoint(TRUNCATE)",
        _ => panic!("unknown checkpoint mode"),
    };
    sqlx::query_as(pragma).fetch_one(connection).await.unwrap()
}

#[tokio::test]
async fn event_page_releases_reader_before_slow_consumption() {
    let root = TestRoot(Some(tempfile::tempdir().unwrap()));
    let database = root.path().join("events.sqlite3");
    let options = SqliteConnectOptions::new()
        .filename(&database)
        .create_if_missing(true);
    let mut setup = SqliteConnection::connect_with(&options).await.unwrap();
    let (journal,): (String,) = sqlx::query_as("PRAGMA journal_mode=WAL")
        .fetch_one(&mut setup)
        .await
        .unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    let (version, source): (String, String) =
        sqlx::query_as("SELECT sqlite_version(), sqlite_source_id()")
            .fetch_one(&mut setup)
            .await
            .unwrap();
    let options_used: Vec<String> = sqlx::query_scalar("PRAGMA compile_options")
        .fetch_all(&mut setup)
        .await
        .unwrap();
    eprintln!("SQLite {version}; source {source}; options {options_used:?}");

    let sessions = Arc::new(SessionManager::open(&database).await.unwrap());
    let (journal,): (String,) = sqlx::query_as("PRAGMA journal_mode")
        .fetch_one(&mut setup)
        .await
        .unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    sessions
        .ensure_agent("wal-agent", "WAL agent", "test")
        .await
        .unwrap();
    sessions.ensure_session("wal-thread", "WAL").await.unwrap();
    sessions
        .begin_request_with_agent(
            RequestIdentity {
                namespace: "runtime",
                thread_id: "wal-thread",
                request_id: "wal-request",
                trace_id: "wal-trace",
                snapshot_fingerprint: "sha256:wal-test",
            },
            "read events",
            "wal-agent",
            "wal-run",
        )
        .await
        .unwrap();
    persist_event(&sessions, 1).await;
    // Keep the connection that established WAL open, but make the first
    // checkpoint from a connection opened after schema and event creation.
    let mut observer = SqliteConnection::connect_with(&options).await.unwrap();
    let initial_started = std::time::Instant::now();
    let initial = checkpoint(&mut observer, "TRUNCATE").await;
    eprintln!(
        "initial TRUNCATE elapsed_ms={} result={initial:?}",
        initial_started.elapsed().as_millis()
    );
    assert_eq!(initial.0, 0);

    // The SELECT establishes a real SQLite read snapshot, as a slow consumer
    // would if it held a database transaction while waiting for the network.
    let mut reader = SqliteConnection::connect_with(&options).await.unwrap();
    let mut read_tx = reader.begin().await.unwrap();
    let (requests,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM runtime_requests")
        .fetch_one(&mut *read_tx)
        .await
        .unwrap();
    assert_eq!(requests, 1);
    for sequence in 2..=8 {
        persist_event(&sessions, sequence).await;
    }
    let passive = checkpoint(&mut observer, "PASSIVE").await;
    eprintln!("held reader PASSIVE: {passive:?}");
    assert_eq!(passive.0, 0, "PASSIVE can return zero while frames remain");
    assert!(
        passive.1 > passive.2 && passive.2 >= 0,
        "the held read snapshot must leave WAL frames uncheckpointed: {passive:?}"
    );
    let noop = checkpoint(&mut observer, "NOOP").await;
    eprintln!("held reader NOOP: {noop:?}");
    assert_eq!((noop.1, noop.2), (passive.1, passive.2));
    let wal_path = root.path().join("events.sqlite3-wal");
    let metadata = std::fs::metadata(&wal_path).unwrap();
    eprintln!("held reader: WAL logical bytes {}", metadata.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        eprintln!(
            "held reader: WAL allocated bytes {}",
            metadata.blocks() * 512
        );
    }
    #[cfg(not(unix))]
    eprintln!("held reader: WAL allocated bytes unavailable on this platform");

    read_tx.rollback().await.unwrap();
    reader.close().await.unwrap();
    let released = checkpoint(&mut observer, "PASSIVE").await;
    eprintln!("released reader PASSIVE: {released:?}");
    assert_eq!(released.0, 0);
    assert!(released.1 >= 0);
    assert_eq!(released.1, released.2);

    // Keep the returned page alive behind a channel, as for a slow consumer.
    // Unlike the negative control above, this must not retain a read snapshot.
    let (ready_tx, ready_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let consumer_sessions = Arc::clone(&sessions);
    let consumer = tokio::spawn(async move {
        let page = consumer_sessions
            .runtime_events_page("runtime", "wal-thread", "wal-request", 0, (4, 512 * 1024))
            .await
            .unwrap();
        ready_tx.send(()).unwrap();
        release_rx.await.unwrap();
        page
    });
    tokio::time::timeout(Duration::from_secs(10), ready_rx)
        .await
        .unwrap()
        .unwrap();
    persist_event(&sessions, 9).await;
    let slow_consumer = checkpoint(&mut observer, "PASSIVE").await;
    eprintln!("slow consumer PASSIVE: {slow_consumer:?}");
    assert_eq!(slow_consumer.0, 0);
    assert!(slow_consumer.1 > 0);
    assert_eq!(slow_consumer.1, slow_consumer.2);
    release_tx.send(()).unwrap();
    let page = consumer.await.unwrap();
    assert_eq!(page.events.len(), 4);
    assert!(page.has_more);
    assert!(!page.resync_required);

    sessions.close().await;
    observer.close().await.unwrap();
    setup.close().await.unwrap();
}
