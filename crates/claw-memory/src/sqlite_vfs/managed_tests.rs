use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use claw_api::storage_budget::{WalAllocation, WalDatabase};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Connection, SqliteConnection};

use super::{WalGrant, WalVfsDatabase};

fn grant(id: &str, bytes: u64, limit: u64) -> Arc<WalGrant> {
    let allocation =
        WalAllocation::from_persisted(id.into(), WalDatabase::Memory, bytes, limit).unwrap();
    WalGrant::new(allocation).unwrap()
}

async fn initialized(root: &Path) -> (WalVfsDatabase, SqliteConnection) {
    let database_path = root.join("memory.sqlite3");
    let database =
        WalVfsDatabase::register(&database_path, WalDatabase::Memory, 32 * 1024 * 1024).unwrap();
    let bootstrap_grant = grant("bootstrap", 2 * 1024 * 1024, 2 * 1024 * 1024);
    let options = SqliteConnectOptions::new()
        .filename(&database_path)
        .create_if_missing(true)
        .busy_timeout(Duration::from_secs(5));
    let (options, bootstrap) = database
        .bootstrap_options(options, Arc::clone(&bootstrap_grant))
        .unwrap();
    let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode=WAL")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    sqlx::query("PRAGMA synchronous=FULL")
        .execute(&mut connection)
        .await
        .unwrap();
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("CREATE TABLE items (value TEXT NOT NULL)")
        .execute(&mut *transaction)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    database
        .unbind(&mut connection, Arc::clone(&bootstrap_grant))
        .await
        .unwrap();
    let receipts = bootstrap_grant.take_receipts().unwrap();
    assert_eq!(receipts.receipts.len(), 1);
    drop(bootstrap);
    (database, connection)
}

async fn peer(database: &WalVfsDatabase, root: &Path) -> SqliteConnection {
    let options = database.options(
        SqliteConnectOptions::new()
            .filename(root.join("memory.sqlite3"))
            .busy_timeout(Duration::from_secs(5)),
    );
    SqliteConnection::connect_with(&options).await.unwrap()
}

#[tokio::test]
async fn new_pool_opens_two_unbound_connections_then_writes_with_grant() {
    fn wal_bytes(path: &Path) -> Vec<u8> {
        match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("cannot read WAL: {error}"),
        }
    }

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("pool.sqlite3");
    let wal_path = root.path().join("pool.sqlite3-wal");
    let database = WalVfsDatabase::register(&path, WalDatabase::Memory, 32 * 1024 * 1024).unwrap();
    let options = database.options(
        SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5)),
    );
    assert!(!path.exists());
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("unbound pool startup must accept SQLx connection PRAGMAs");
    assert!(wal_bytes(&wal_path).is_empty());

    let mut first = pool.acquire().await.unwrap();
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode=WAL")
        .fetch_one(&mut *first)
        .await
        .expect("enabling WAL on a new unbound connection failed");
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    let tables: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master")
        .fetch_one(&mut *first)
        .await
        .unwrap();
    assert_eq!(tables, 0);
    let before_second = wal_bytes(&wal_path);
    assert!(before_second.is_empty());

    let mut second = pool
        .acquire()
        .await
        .expect("second unbound pool connection failed");
    assert_eq!(pool.size(), 2, "both pool connections must be live");
    let second_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut *second)
        .await
        .unwrap();
    assert_eq!(second_mode.to_ascii_lowercase(), "wal");
    let second_tables: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master")
        .fetch_one(&mut *second)
        .await
        .unwrap();
    assert_eq!(second_tables, 0);
    assert_eq!(before_second, wal_bytes(&wal_path));

    let maintenance = grant("pool-maintenance", 2 * 1024 * 1024, 2 * 1024 * 1024);
    database
        .bind(&mut first, Arc::clone(&maintenance))
        .await
        .unwrap();
    let mut transaction = first.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("CREATE TABLE pool_probe (value TEXT NOT NULL)")
        .execute(&mut *transaction)
        .await
        .unwrap();
    sqlx::query("INSERT INTO pool_probe(value) VALUES ('persisted')")
        .execute(&mut *transaction)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    database
        .unbind(&mut first, Arc::clone(&maintenance))
        .await
        .unwrap();
    let after_write = wal_bytes(&wal_path);
    let receipts = maintenance.take_receipts().unwrap();
    let net_growth = after_write.len().checked_sub(before_second.len()).unwrap();
    assert!(net_growth > 0, "the test must observe a real WAL extension");
    assert_eq!(receipts.net_growth_bytes, net_growth as u64);
    assert_eq!(receipts.receipts.len(), 1);
    assert_eq!(receipts.receipts[0].allocation_id(), "pool-maintenance");
    assert_eq!(receipts.receipts[0].net_growth_bytes(), net_growth as u64);

    for connection in [&mut *first, &mut *second] {
        let value: String = sqlx::query_scalar("SELECT value FROM pool_probe")
            .fetch_one(connection)
            .await
            .unwrap();
        assert_eq!(value, "persisted");
    }
    first.close().await.unwrap();
    second.close().await.unwrap();
    pool.close().await;
    root.close().unwrap();
}

#[tokio::test]
async fn reopened_connection_reads_without_grant_and_rejects_unbound_write() {
    let root = tempfile::tempdir().unwrap();
    let (database, mut first) = initialized(root.path()).await;
    let seed = grant("reopen-seed", 1024 * 1024, 2 * 1024 * 1024);
    database.bind(&mut first, Arc::clone(&seed)).await.unwrap();
    let mut transaction = first.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO items(value) VALUES ('persisted')")
        .execute(&mut *transaction)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    database
        .unbind(&mut first, Arc::clone(&seed))
        .await
        .unwrap();
    assert_eq!(seed.take_receipts().unwrap().receipts.len(), 1);
    first.close().await.unwrap();

    let shm_path = root.path().join("memory.sqlite3-shm");
    assert!(
        !shm_path.exists(),
        "the last connection did not release its shared index"
    );
    let mut reopened = peer(&database, root.path()).await;
    let value: String = sqlx::query_scalar("SELECT value FROM items")
        .fetch_one(&mut reopened)
        .await
        .unwrap();
    assert_eq!(value, "persisted");
    assert!(shm_path.exists(), "the shared index was not recreated");

    let wal_path = root.path().join("memory.sqlite3-wal");
    let before = std::fs::read(&wal_path).unwrap();
    let pause = database.pause_next_write();
    let mut transaction = reopened.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO items(value) VALUES ('unbound')")
        .execute(&mut *transaction)
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), transaction.commit()).await;
    if result.is_err() {
        pause.release();
    }
    let error = result
        .expect("an unbound write reached the delegated WAL write")
        .unwrap_err();
    let code = match &error {
        sqlx::Error::Database(error) => error.code().map(|code| code.into_owned()),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("13"), "unexpected error: {error}");
    assert_eq!(
        before,
        std::fs::read(&wal_path).unwrap(),
        "an unbound write changed WAL contents"
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items")
        .fetch_one(&mut reopened)
        .await
        .unwrap();
    assert_eq!(count, 1);

    // SQLITE_FULL may make SQLite roll back while SQLx retains a stale
    // transaction depth. Discard this connection instead of returning it to a pool.
    reopened.close().await.unwrap();
    let mut reopened = peer(&database, root.path()).await;

    // A bound write must reach the same pre-write barrier; this proves the
    // unbound check did not pass it and that the barrier was actually armed.
    let current = grant("reopen-bound", 1024 * 1024, 2 * 1024 * 1024);
    database
        .bind(&mut reopened, Arc::clone(&current))
        .await
        .unwrap();
    let worker_database = database.clone();
    let worker_grant = Arc::clone(&current);
    let worker = tokio::spawn(async move {
        let mut transaction = reopened.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("INSERT INTO items(value) VALUES ('bound')")
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        worker_database
            .unbind(&mut reopened, worker_grant)
            .await
            .unwrap();
        reopened.close().await.unwrap();
    });
    let reached = tokio::time::timeout(Duration::from_secs(5), pause.reached()).await;
    pause.release();
    reached.expect("the bound WAL write did not reach the pre-write barrier");
    worker.await.unwrap();
    assert_eq!(current.take_receipts().unwrap().receipts.len(), 1);
    root.close().unwrap();
}

#[tokio::test]
async fn binding_rejects_active_transactions_without_consuming_allocation() {
    let root = tempfile::tempdir().unwrap();
    let (database, mut connection) = initialized(root.path()).await;
    let current = grant("active-transaction", 1024 * 1024, 2 * 1024 * 1024);
    let wal_path = root.path().join("memory.sqlite3-wal");

    for statement in ["BEGIN", "BEGIN IMMEDIATE"] {
        let before = std::fs::read(&wal_path).unwrap();
        sqlx::query(statement)
            .execute(&mut connection)
            .await
            .unwrap();
        let error = database
            .bind(&mut connection, Arc::clone(&current))
            .await
            .expect_err("binding an active transaction must be rejected before claiming a grant");
        assert!(
            error.to_string().contains("active SQLite transaction"),
            "unexpected bind error for {statement}: {error}"
        );
        assert!(current.take_receipts().is_err());
        sqlx::query("ROLLBACK")
            .execute(&mut connection)
            .await
            .unwrap();
        assert_eq!(
            before,
            std::fs::read(&wal_path).unwrap(),
            "rejecting {statement} changed the WAL"
        );
    }

    database
        .bind(&mut connection, Arc::clone(&current))
        .await
        .unwrap();
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO items(value) VALUES ('bound after rollback')")
        .execute(&mut *transaction)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    database
        .unbind(&mut connection, Arc::clone(&current))
        .await
        .unwrap();
    let receipts = current.take_receipts().unwrap();
    assert_eq!(receipts.receipts.len(), 1);
    assert_eq!(receipts.receipts[0].allocation_id(), "active-transaction");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(count, 1);
    connection.close().await.unwrap();
    root.close().unwrap();
}

#[tokio::test]
async fn real_sqlite_denies_wal_growth_beyond_grant_before_write() {
    let root = tempfile::tempdir().unwrap();
    let (database, mut writer) = initialized(root.path()).await;
    let mut reader = peer(&database, root.path()).await;
    let mut snapshot = reader.begin().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM items")
        .fetch_one(&mut *snapshot)
        .await
        .unwrap();

    let limited = grant("limited", 1, 1);
    database
        .bind(&mut writer, Arc::clone(&limited))
        .await
        .unwrap();
    let before = std::fs::metadata(root.path().join("memory.sqlite3-wal"))
        .unwrap()
        .len();
    let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO items(value) VALUES ('one frame')")
        .execute(&mut *transaction)
        .await
        .unwrap();
    let error = transaction.commit().await.unwrap_err();
    eprintln!("expected bounded WAL failure: {error}");
    let code = match &error {
        sqlx::Error::Database(error) => error.code().map(|code| code.into_owned()),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("13"), "expected SQLITE_FULL");
    let after = std::fs::metadata(root.path().join("memory.sqlite3-wal"))
        .unwrap()
        .len();
    assert_eq!(
        before, after,
        "rejected WAL extension changed the file length"
    );
    database
        .unbind(&mut writer, Arc::clone(&limited))
        .await
        .unwrap();
    assert_eq!(limited.take_receipts().unwrap().net_growth_bytes, 0);
    snapshot.rollback().await.unwrap();
    reader.close().await.unwrap();
    writer.close().await.unwrap();
    root.close().unwrap();
}

#[tokio::test]
async fn real_sync_and_unlock_errors_do_not_issue_receipts() {
    for fail_sync in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (database, mut writer) = initialized(root.path()).await;
        let current = grant("fault", 1024 * 1024, 2 * 1024 * 1024);
        database
            .bind(&mut writer, Arc::clone(&current))
            .await
            .unwrap();
        let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("INSERT INTO items(value) VALUES ('fault')")
            .execute(&mut *transaction)
            .await
            .unwrap();
        if fail_sync {
            database.fail_next_sync();
        } else {
            database.fail_next_unlock();
        }
        let result = transaction.commit().await;
        eprintln!("injected failure sync={fail_sync} commit={result:?}");
        if fail_sync {
            assert!(
                !database.sync_failure_pending(),
                "WAL sync fault was not reached"
            );
            assert!(
                result.is_err(),
                "injected WAL sync failure was not propagated"
            );
        } else {
            assert!(
                !database.unlock_failure_pending(),
                "WAL unlock fault was not reached"
            );
        }
        assert!(
            database
                .unbind(&mut writer, Arc::clone(&current))
                .await
                .is_err()
        );
        assert!(current.take_receipts().is_err());
        writer.close().await.unwrap();
        root.close().unwrap();
    }
}

#[tokio::test]
async fn cancelled_waiter_does_not_release_a_blocked_sqlite_worker_grant() {
    let root = tempfile::tempdir().unwrap();
    let (database, mut writer) = initialized(root.path()).await;
    let current = grant("busy-writer", 1024 * 1024, 2 * 1024 * 1024);
    database
        .bind(&mut writer, Arc::clone(&current))
        .await
        .unwrap();
    let pause = database.pause_next_write();
    let worker_database = database.clone();
    let worker_grant = Arc::clone(&current);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        let mut transaction = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("INSERT INTO items(value) VALUES ('after wait')")
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        worker_database
            .unbind(&mut writer, worker_grant)
            .await
            .unwrap();
        writer.close().await.unwrap();
        let _ = done_tx.send(());
    });
    let waiter = tokio::spawn(done_rx);
    tokio::time::timeout(Duration::from_secs(5), pause.reached())
        .await
        .unwrap();
    waiter.abort();
    assert!(!worker.is_finished());
    assert!(current.take_receipts().is_err());
    pause.release();
    worker.await.unwrap();
    let receipts = current.take_receipts().unwrap();
    assert_eq!(receipts.receipts.len(), 1);
    root.close().unwrap();
}

#[tokio::test]
async fn closing_a_bound_connection_cannot_issue_unbound_receipts() {
    let root = tempfile::tempdir().unwrap();
    let (database, mut writer) = initialized(root.path()).await;
    let current = grant("closed", 1024 * 1024, 2 * 1024 * 1024);
    database
        .bind(&mut writer, Arc::clone(&current))
        .await
        .unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut writer)
        .await
        .unwrap();
    sqlx::query("INSERT INTO items(value) VALUES ('uncommitted')")
        .execute(&mut writer)
        .await
        .unwrap();
    assert!(
        current.is_writing().unwrap(),
        "the real writer lock was not acquired"
    );
    writer.close().await.unwrap();
    assert!(current.take_receipts().is_err());
    root.close().unwrap();
}
