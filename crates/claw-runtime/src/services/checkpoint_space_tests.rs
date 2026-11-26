//! Checkpoint space contract: a settled request keeps its post-terminal
//! main-growth commitment charged against the budget until a measured
//! checkpoint realizes it.

use std::sync::Arc;

use claw_api::budget::{BudgetPhase, ResourceLimits, StorageLimits, TaskBudget};
use claw_api::storage_budget::{
    RequestWalTail, StorageClass, StorageDemand, StorageLimiter, WalDatabase,
};
use claw_api::{Memory, MemoryMetadata};
use claw_memory::SqliteMemory;
use sqlx::Connection;

use crate::storage_budget::{StorageBudget, StorageStatus};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_memory_reads_release_snapshots_before_checkpoint() {
    let root = tempfile::tempdir().unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let services = super::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
        .await
        .unwrap();
    let (first, second) = tokio::join!(services.memory().count(), services.memory().count());
    assert_eq!(first.unwrap(), 0);
    assert_eq!(second.unwrap(), 0);
    services
        .memory()
        .store(
            "after concurrent reads ".repeat(8_000),
            MemoryMetadata {
                source: "concurrent-checkpoint-test".into(),
                timestamp: chrono::Utc::now(),
                tags: Vec::new(),
                importance: 0.5,
            },
        )
        .await
        .unwrap();
    let guard = services.maintenance.try_start().await.unwrap().unwrap();
    let complete = super::checkpoint_managed_database(
        services.memory_backup_manager.database_path(),
        services.sqlite_memory.runtime_wal_vfs().unwrap(),
        config.runtime.resources.storage.memory_db_bytes,
        services.storage.clone(),
        guard.clone(),
    )
    .await
    .unwrap();
    let after = services.storage.status().await.unwrap();
    drop(guard);
    services.shutdown().await.unwrap();
    if !complete {
        eprintln!("preserved failed reader fixture: {}", root.keep().display());
    }
    assert!(
        complete,
        "settled reads must not pin a checkpoint: {after:?}"
    );
    assert_eq!(after.memory_wal_bytes, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn measured_checkpoint_finishes_after_a_contended_writer_releases() {
    use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};

    let root = tempfile::tempdir().unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let services = super::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
        .await
        .unwrap();
    services
        .memory()
        .store(
            "committed before contention".into(),
            MemoryMetadata {
                source: "checkpoint-contention-test".into(),
                timestamp: chrono::Utc::now(),
                tags: Vec::new(),
                importance: 0.5,
            },
        )
        .await
        .unwrap();
    let vfs = services.sqlite_memory.runtime_wal_vfs().unwrap();
    let reservation = services
        .storage_limiter()
        .reserve(&[StorageDemand {
            class: StorageClass::MemoryWalRecovery,
            bytes: config
                .runtime
                .resources
                .storage
                .wal_transaction_growth_bytes,
        }])
        .await
        .unwrap();
    let reservation = ManagedWalReservation::new(reservation, WalDatabase::Memory, None)
        .await
        .unwrap();
    let mut writer = ManagedWalConnection::bind(
        services.sqlite_memory.runtime_shared_pool().await.unwrap(),
        vfs.clone(),
        reservation,
    )
    .await
    .unwrap();
    let (connection, _) = writer.parts().unwrap();
    let transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let path = services.memory_backup_manager.database_path().to_path_buf();
    let guard = services.maintenance.try_start().await.unwrap().unwrap();
    let storage = services.storage.clone();
    let task_guard = guard.clone();
    let checkpoint_path = path.clone();
    let checkpoint_vfs = vfs.clone();
    let max_bytes = config.runtime.resources.storage.memory_db_bytes;
    let mut checkpoint = tokio::spawn(async move {
        super::checkpoint_managed_database(
            &checkpoint_path,
            checkpoint_vfs,
            max_bytes,
            storage,
            task_guard,
        )
        .await
    });
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), &mut checkpoint).await;
    if result.is_err() {
        checkpoint.abort();
        let _ = checkpoint.await;
    }
    transaction.rollback().await.unwrap();
    writer.finish(ManagedWalOutcome::RolledBack).await.unwrap();
    let released = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::checkpoint_managed_database(
            &path,
            vfs,
            max_bytes,
            services.storage.clone(),
            guard.clone(),
        ),
    )
    .await;
    let after = services.storage.status().await.unwrap();
    let count = services.memory().count().await.unwrap();
    drop(guard);
    services.shutdown().await.unwrap();
    if !matches!(result, Ok(Ok(Ok(false)))) || !matches!(released, Ok(Ok(true))) {
        eprintln!(
            "preserved failed contended writer fixture: {}",
            root.keep().display()
        );
    }
    assert!(
        matches!(result, Ok(Ok(Ok(false)))),
        "an occupied writer must defer this checkpoint within two seconds: {result:?}"
    );
    assert!(
        matches!(released, Ok(Ok(true))),
        "a checkpoint after releasing the writer must finish within two seconds: {released:?}"
    );
    assert_eq!(after.memory_wal_bytes, 0);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn measured_checkpoint_counts_existing_reservations_before_the_wal_soft_limit() {
    let root = tempfile::tempdir().unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let services = super::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
        .await
        .unwrap();
    services
        .memory()
        .store(
            "checkpoint pressure ".repeat(8_000),
            MemoryMetadata {
                source: "checkpoint-reservation-test".into(),
                timestamp: chrono::Utc::now(),
                tags: Vec::new(),
                importance: 0.5,
            },
        )
        .await
        .unwrap();
    let trace = "outstanding-checkpoint-pressure";
    let tail = RequestWalTail {
        memory_bytes: config.runtime.resources.storage.wal_soft_bytes / 2,
        graph_bytes: 0,
    };
    services
        .storage
        .reserve_request_tail(trace, tail)
        .await
        .unwrap();
    let before = services.storage.status().await.unwrap();
    assert!(before.memory_wal_bytes > 0);
    assert!(
        before.memory_wal_bytes < config.runtime.resources.storage.wal_per_database_soft_bytes / 2
    );
    assert!(
        before.memory_wal_bytes + before.graph_wal_bytes
            < config.runtime.resources.storage.wal_soft_bytes / 2
    );
    let guard = services.maintenance.try_start().await.unwrap().unwrap();
    services
        .checkpoint_wals_guarded(guard.clone())
        .await
        .unwrap();
    let after = services.storage.status().await.unwrap();
    assert_eq!(
        services
            .storage
            .request_tail_status(trace)
            .await
            .unwrap()
            .unwrap()
            .remaining,
        tail
    );
    services.storage.release_request_tail(trace).await.unwrap();
    drop(guard);
    services.shutdown().await.unwrap();
    assert_eq!(
        after.memory_wal_bytes, 0,
        "outstanding reservations must trigger bounded checkpointing before accepted requests exhaust WAL headroom: before={before:?} after={after:?}"
    );
}

#[tokio::test]
async fn measured_checkpoint_backfills_committed_frames_while_a_writer_is_active() {
    use claw_memory::sqlite::{ManagedWalConnection, ManagedWalOutcome, ManagedWalReservation};

    let root = tempfile::tempdir().unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let services = super::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
        .await
        .unwrap();
    services
        .memory()
        .store(
            "committed before writer ".repeat(8_000),
            MemoryMetadata {
                source: "checkpoint-writer-test".into(),
                timestamp: chrono::Utc::now(),
                tags: Vec::new(),
                importance: 0.5,
            },
        )
        .await
        .unwrap();
    let before = services.storage.status().await.unwrap();
    let limiter = services.storage_limiter();
    let vfs = services.sqlite_memory.runtime_wal_vfs().unwrap();
    let reservation = limiter
        .reserve(&[StorageDemand {
            class: StorageClass::MemoryWalRecovery,
            bytes: config
                .runtime
                .resources
                .storage
                .wal_transaction_growth_bytes,
        }])
        .await
        .unwrap();
    let reservation = ManagedWalReservation::new(reservation, WalDatabase::Memory, None)
        .await
        .unwrap();
    let mut writer = ManagedWalConnection::bind(
        services.sqlite_memory.runtime_shared_pool().await.unwrap(),
        vfs.clone(),
        reservation,
    )
    .await
    .unwrap();
    let (connection, _) = writer.parts().unwrap();
    let transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let guard = services.maintenance.try_start().await.unwrap().unwrap();
    let deferred = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::checkpoint_managed_database(
            services.memory_backup_manager.database_path(),
            vfs.clone(),
            config.runtime.resources.storage.memory_db_bytes,
            services.storage.clone(),
            guard.clone(),
        ),
    )
    .await;
    let during = services.storage.status().await.unwrap();
    transaction.rollback().await.unwrap();
    writer.finish(ManagedWalOutcome::RolledBack).await.unwrap();
    let released = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::checkpoint_managed_database(
            services.memory_backup_manager.database_path(),
            vfs,
            config.runtime.resources.storage.memory_db_bytes,
            services.storage.clone(),
            guard.clone(),
        ),
    )
    .await;
    let after = services.storage.status().await.unwrap();
    let count = services.memory().count().await.unwrap();
    drop(guard);
    services.shutdown().await.unwrap();
    if !matches!(deferred, Ok(Ok(false))) || !matches!(released, Ok(Ok(true))) {
        eprintln!("preserved failed writer fixture: {}", root.keep().display());
    }
    assert!(
        matches!(deferred, Ok(Ok(false))),
        "an active writer must defer truncation within two seconds: {deferred:?}"
    );
    assert!(
        matches!(released, Ok(Ok(true))),
        "a released writer must allow a new checkpoint within two seconds: {released:?}"
    );
    assert_eq!(after.memory_wal_bytes, 0);
    assert_eq!(count, 1);
    assert!(
        during.memory_database_bytes > before.memory_database_bytes,
        "committed frames should be backfilled while truncation is deferred: before={before:?} during={during:?} after={after:?}"
    );
}

fn accounted_bytes(status: &StorageStatus) -> u64 {
    status.memory_database_bytes
        + status.graph_database_bytes
        + status.memory_wal_bytes
        + status.graph_wal_bytes
        + status.backup_temp_bytes
        + status.logs_bytes
        + status.unknown_bytes
}

#[tokio::test]
async fn measured_checkpoint_defers_for_a_reader_then_preserves_committed_memory() {
    let root = tempfile::tempdir().unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.temp_dir = root.path().join("tmp");
    config.memory.path = root.path().join("memory.sqlite3");
    let services = super::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
        .await
        .unwrap();
    let metadata = MemoryMetadata {
        source: "measured-checkpoint".into(),
        timestamp: chrono::Utc::now(),
        tags: Vec::new(),
        importance: 0.5,
    };
    services
        .memory()
        .store("before reader".into(), metadata.clone())
        .await
        .unwrap();
    let pool = services.sqlite_memory.runtime_shared_pool().await.unwrap();
    let mut reader = pool.acquire().await.unwrap();
    let mut snapshot = reader.begin().await.unwrap();
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM memories")
        .fetch_one(&mut *snapshot)
        .await
        .unwrap();
    assert_eq!(count, 1);
    services
        .memory()
        .store("after reader ".repeat(8_000), metadata)
        .await
        .unwrap();
    let before = services.storage.status().await.unwrap();
    assert!(before.memory_wal_bytes > 0);
    let guard = services.maintenance.try_start().await.unwrap().unwrap();
    let vfs = services.sqlite_memory.runtime_wal_vfs().unwrap();
    services
        .storage
        .reconcile_checkpoint_capacity()
        .await
        .unwrap();
    let deferred = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::checkpoint_managed_database(
            services.memory_backup_manager.database_path(),
            vfs.clone(),
            config.runtime.resources.storage.memory_db_bytes,
            Arc::clone(&services.storage),
            Arc::clone(&guard),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!deferred, "an active snapshot must defer truncation");
    assert!(services.storage.status().await.unwrap().memory_wal_bytes > 0);
    snapshot.rollback().await.unwrap();
    drop(reader);
    assert!(
        super::checkpoint_managed_database(
            services.memory_backup_manager.database_path(),
            vfs,
            config.runtime.resources.storage.memory_db_bytes,
            Arc::clone(&services.storage),
            Arc::clone(&guard),
        )
        .await
        .unwrap()
    );
    services
        .storage
        .reconcile_checkpoint_capacity()
        .await
        .unwrap();
    let after = services.storage.status().await.unwrap();
    assert_eq!(after.memory_wal_bytes, 0);
    assert!(after.memory_database_bytes > before.memory_database_bytes);
    assert_eq!(services.memory().count().await.unwrap(), 2);
    drop(guard);
    assert!(services.maintenance.try_start().await.unwrap().is_some());
    drop(pool);
    services.shutdown().await.unwrap();
}

#[tokio::test]
async fn checkpoint_main_growth_commitment_persists_after_receipt_settlement() {
    const MIB: u64 = 1024 * 1024;
    let root = tempfile::tempdir().unwrap();
    let memory_path = root.path().join("memory.db");
    let graph_path = root.path().join("graph.db");
    let memory_backups = root.path().join("memory-backups");
    let graph_backups = root.path().join("graph-backups");
    let logs = root.path().join("logs");
    for directory in [&memory_backups, &graph_backups, &logs] {
        std::fs::create_dir(directory).unwrap();
    }
    let limits = StorageLimits {
        volume_bytes: 16 * MIB,
        memory_db_bytes: 3 * MIB,
        graph_db_bytes: MIB,
        wal_soft_bytes: 4 * MIB,
        wal_reserve_bytes: MIB,
        wal_per_database_soft_bytes: 3 * MIB,
        wal_per_database_hard_bytes: 4 * MIB,
        wal_transaction_growth_bytes: 2 * MIB,
        backup_temp_bytes: 2 * MIB,
        logs_bytes: MIB,
        reserve_bytes: 2 * MIB,
        ..StorageLimits::default()
    };
    limits.validate().unwrap();
    let storage = StorageBudget::new(
        root.path(),
        &memory_path,
        &graph_path,
        &memory_backups,
        &graph_backups,
        &logs,
        limits,
    )
    .unwrap();
    let limiter: Arc<dyn StorageLimiter> = storage.clone();
    let lifecycle = Arc::new(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.path().join("memory.lifecycle.lock"))
            .unwrap(),
    );
    lifecycle.lock_shared().unwrap();
    let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
        &memory_path,
        WalDatabase::Memory,
        limits.wal_per_database_hard_bytes,
    )
    .unwrap();
    let memory = SqliteMemory::open_with_managed_storage(
        &memory_path,
        2,
        &limits,
        Arc::clone(&limiter),
        Arc::clone(&lifecycle),
        vfs.clone(),
    )
    .await
    .unwrap();
    let pool = memory.runtime_shared_pool().await.unwrap();
    let mut reader = pool.acquire().await.unwrap();
    let mut writer = pool.acquire().await.unwrap();
    for connection in [&mut reader, &mut writer] {
        let setting: i64 = sqlx::query_scalar("PRAGMA wal_autocheckpoint=0")
            .fetch_one(&mut **connection)
            .await
            .unwrap();
        assert_eq!(setting, 0);
    }
    let baseline: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    assert_eq!(baseline.0, 0, "baseline checkpoint must complete");
    let initial = storage.status().await.unwrap();
    assert_eq!(initial.reservations, 0);

    // The reader's established snapshot prevents the following frames from
    // being copied back while the request-bound write and receipt finish.
    let mut snapshot = reader.begin().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories")
        .fetch_one(&mut *snapshot)
        .await
        .unwrap();
    drop(writer);
    let trace_id = "checkpoint-space-original-request";
    limiter
        .reserve_request_tail(
            trace_id,
            RequestWalTail {
                memory_bytes: 128 * 1024,
                graph_bytes: 0,
            },
        )
        .await
        .unwrap();
    let budget = TaskBudget::new(
        ResourceLimits {
            storage: limits,
            ..ResourceLimits::default()
        },
        std::time::Instant::now(),
    )
    .unwrap();
    let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
    let id = memory
        .store_for_request(
            trace_id,
            "checkpoint payload ".repeat(7_000),
            MemoryMetadata {
                source: "checkpoint-space-test".to_string(),
                timestamp: chrono::Utc::now(),
                tags: vec!["main-growth-commitment".to_string()],
                importance: 0.5,
            },
            Some(work),
        )
        .await
        .unwrap();
    assert!(!id.is_empty());
    let written = storage.status().await.unwrap();
    assert_eq!(
        written.reservations, 1,
        "only the original request tail remains"
    );
    assert_eq!(written.reserved_bytes, 128 * 1024);
    // Terminal settlement keeps the acknowledgment reserve and commits the
    // released tail margin as pending main-database growth instead of
    // returning it to the shared tail budget.
    limiter.settle_request_tail(trace_id).await.unwrap();
    let settled = storage.status().await.unwrap();
    assert_eq!(
        settled.reservations, 1,
        "a settled request keeps its acknowledgment reserve record"
    );
    assert_eq!(
        settled.reserved_bytes,
        128 * 1024,
        "64 KiB acknowledgment reserve plus the 64 KiB main-growth commitment"
    );
    assert_eq!(
        settled.memory_database_bytes, initial.memory_database_bytes,
        "the commitment is ledger state, not a measured file size"
    );
    assert!(settled.memory_wal_bytes > 0);

    // The commitment occupies the memory-database envelope: a demand that
    // would fit without it must be rejected while it is pending.
    let main_bytes = settled.memory_database_bytes;
    let commitment = 128 * 1024 - 64 * 1024;
    let database_limit = limits.memory_db_bytes;
    assert!(
        main_bytes + commitment < database_limit,
        "fixture headroom must leave room for the blocking probe"
    );
    let blocked_bytes = database_limit - main_bytes - commitment + 1;
    assert!(
        main_bytes + blocked_bytes <= database_limit,
        "without the commitment the same demand would be admitted"
    );
    let blocked = [StorageDemand {
        class: StorageClass::MemoryDatabase,
        bytes: blocked_bytes,
    }];
    let error = match limiter.reserve(&blocked).await {
        Ok(mut reservation) => {
            reservation.release().await.unwrap();
            panic!(
                "the settled main-growth commitment must block a write that exceeds the database envelope"
            );
        }
        Err(error) => error,
    };
    assert!(
        matches!(error, claw_api::ClawError::ResourceLimit(ref message)
        if message.contains("dimension=memory_database")
            && message.contains(&format!("limit_bytes={database_limit}"))),
        "{error:?}"
    );

    // Ordinary admission still works while the commitment is pending.
    let probe = [StorageDemand {
        class: StorageClass::MemoryDatabase,
        bytes: 4096,
    }];
    let mut admission = limiter.reserve(&probe).await.unwrap();
    admission.release().await.unwrap();

    let mut observer = pool.acquire().await.unwrap();
    let pending: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(NOOP)")
        .fetch_one(&mut *observer)
        .await
        .unwrap();
    assert_eq!(pending.0, 0);
    assert!(
        pending.1 > pending.2,
        "the reader must hold uncheckpointed frames"
    );
    snapshot.rollback().await.unwrap();
    drop(reader);
    let checkpoint: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(PASSIVE)")
        .fetch_one(&mut *observer)
        .await
        .unwrap();
    assert_eq!(checkpoint.0, 0);
    assert_eq!(
        checkpoint.1, checkpoint.2,
        "all pending frames must be copied"
    );
    let measured = storage.status().await.unwrap();
    assert!(
        measured.memory_database_bytes > settled.memory_database_bytes,
        "the checkpoint moved the payload into the main database"
    );
    assert!(
        measured.memory_database_bytes - settled.memory_database_bytes >= commitment,
        "the measured growth covers the whole commitment"
    );
    assert_eq!(
        measured.reserved_bytes,
        128 * 1024,
        "status only measures; the commitment is realized by the next limiter operation"
    );

    // The first limiter operation after the checkpoint realizes the
    // commitment against the measured main-database growth.
    let mut realization = limiter.reserve(&probe).await.unwrap();
    let realized = storage.status().await.unwrap();
    assert_eq!(
        realized.reserved_bytes,
        64 * 1024 + 4096,
        "the commitment is realized by the measured growth; only the acknowledgment reserve and the probe remain"
    );
    realization.release().await.unwrap();
    let released = storage.status().await.unwrap();
    assert_eq!(
        released.reserved_bytes,
        64 * 1024,
        "only the acknowledgment reserve remains after realization"
    );
    assert_eq!(released.reservations, 1);
    assert_eq!(
        released.memory_wal_bytes, settled.memory_wal_bytes,
        "the growth moved into the main database; PASSIVE keeps the WAL file in place"
    );

    // Per-database and total occupancy stay inside the frozen 32 MiB bound.
    assert!(released.memory_wal_bytes <= 32 * MIB);
    assert!(released.memory_database_bytes <= 32 * MIB);
    assert!(accounted_bytes(&measured) <= 32 * MIB);
    assert!(accounted_bytes(&released) <= 32 * MIB);
    eprintln!(
        "checkpoint_main_growth_commitment settled_main={} blocked_bytes={blocked_bytes} measured_main={} measured_wal={} reserved_after_realize={} total_after_realize={} pending={pending:?} checkpoint={checkpoint:?}",
        settled.memory_database_bytes,
        measured.memory_database_bytes,
        measured.memory_wal_bytes,
        released.reserved_bytes,
        accounted_bytes(&released),
    );

    // The acknowledgment flow releases the settled record entirely.
    limiter.release_request_tail(trace_id).await.unwrap();
    let final_status = storage.status().await.unwrap();
    assert_eq!(
        (final_status.reservations, final_status.reserved_bytes),
        (0, 0),
        "acknowledgment releases the settled request record"
    );
    assert!(accounted_bytes(&final_status) <= 32 * MIB);

    drop(observer);
    drop(pool);
    memory.close().await;
    drop(memory);
    drop(vfs);
    drop(lifecycle);
    drop(limiter);
    drop(storage);
    root.close().unwrap();
}

#[tokio::test]
async fn checkpoint_headroom_rejects_log_reservation_before_uncheckpointed_growth() {
    const MIB: u64 = 1024 * 1024;
    let root = tempfile::tempdir().unwrap();
    let memory_path = root.path().join("memory.db");
    let graph_path = root.path().join("graph.db");
    let memory_backups = root.path().join("memory-backups");
    let graph_backups = root.path().join("graph-backups");
    let logs = root.path().join("logs");
    for directory in [&memory_backups, &graph_backups, &logs] {
        std::fs::create_dir(directory).unwrap();
    }
    let limits = StorageLimits {
        volume_bytes: 16 * MIB,
        memory_db_bytes: 3 * MIB,
        graph_db_bytes: MIB,
        wal_soft_bytes: 4 * MIB,
        wal_reserve_bytes: MIB,
        wal_per_database_soft_bytes: 3 * MIB,
        wal_per_database_hard_bytes: 4 * MIB,
        wal_transaction_growth_bytes: 2 * MIB,
        backup_temp_bytes: 2 * MIB,
        logs_bytes: MIB,
        reserve_bytes: 2 * MIB,
        ..StorageLimits::default()
    };
    let storage = StorageBudget::new(
        root.path(),
        &memory_path,
        &graph_path,
        &memory_backups,
        &graph_backups,
        &logs,
        limits,
    )
    .unwrap();
    let limiter: Arc<dyn StorageLimiter> = storage.clone();
    let lifecycle = Arc::new(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.path().join("memory.lifecycle.lock"))
            .unwrap(),
    );
    lifecycle.lock_shared().unwrap();
    let vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
        &memory_path,
        WalDatabase::Memory,
        limits.wal_per_database_hard_bytes,
    )
    .unwrap();
    let memory = SqliteMemory::open_with_managed_storage(
        &memory_path,
        2,
        &limits,
        Arc::clone(&limiter),
        Arc::clone(&lifecycle),
        vfs.clone(),
    )
    .await
    .unwrap();
    let pool = memory.runtime_shared_pool().await.unwrap();
    let mut reader = pool.acquire().await.unwrap();
    let mut writer = pool.acquire().await.unwrap();
    for connection in [&mut reader, &mut writer] {
        let setting: i64 = sqlx::query_scalar("PRAGMA wal_autocheckpoint=0")
            .fetch_one(&mut **connection)
            .await
            .unwrap();
        assert_eq!(setting, 0);
    }
    let baseline: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    assert_eq!(baseline.0, 0);
    let mut snapshot = reader.begin().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories")
        .fetch_one(&mut *snapshot)
        .await
        .unwrap();
    drop(writer);
    let trace_id = "checkpoint-headroom-original-request";
    limiter
        .reserve_request_tail(
            trace_id,
            RequestWalTail {
                memory_bytes: 128 * 1024,
                graph_bytes: 0,
            },
        )
        .await
        .unwrap();
    let budget = TaskBudget::new(
        ResourceLimits {
            storage: limits,
            ..ResourceLimits::default()
        },
        std::time::Instant::now(),
    )
    .unwrap();
    let work = budget.try_begin_work(BudgetPhase::Ordinary).unwrap();
    let content = "checkpoint admission ".repeat(6_000);
    let id = memory
        .store_for_request(
            trace_id,
            content.clone(),
            MemoryMetadata {
                source: "checkpoint-headroom-test".to_string(),
                timestamp: chrono::Utc::now(),
                tags: Vec::new(),
                importance: 0.5,
            },
            Some(work),
        )
        .await
        .unwrap();
    limiter.release_request_tail(trace_id).await.unwrap();
    let before = storage.status().await.unwrap();
    assert_eq!((before.reservations, before.reserved_bytes), (0, 0));
    assert!(before.memory_wal_bytes > 0);
    let mut observer = pool.acquire().await.unwrap();
    let pending: (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(NOOP)")
        .fetch_one(&mut *observer)
        .await
        .unwrap();
    assert_eq!(pending.0, 0);
    assert!(pending.1 > pending.2);
    drop(observer);

    let headroom = limits
        .memory_db_bytes
        .checked_sub(before.memory_database_bytes)
        .unwrap();
    let threshold = limits.volume_bytes - limits.reserve_bytes;
    let log_bytes = 64 * 1024;
    let desired_before_log = threshold
        .checked_sub(headroom / 2)
        .unwrap()
        .checked_sub(log_bytes)
        .unwrap();
    let unknown_bytes = desired_before_log
        .checked_sub(accounted_bytes(&before))
        .unwrap();
    std::fs::File::create(root.path().join("unclassified.bin"))
        .unwrap()
        .set_len(unknown_bytes)
        .unwrap();
    let filled = storage.status().await.unwrap();
    let actual_before = accounted_bytes(&filled);
    assert!(
        actual_before + log_bytes <= threshold,
        "old volume comparison would admit the log"
    );
    assert!(actual_before + log_bytes + headroom > threshold);
    assert!(actual_before <= 16 * MIB);
    let log = [StorageDemand {
        class: StorageClass::LogsAndAudit,
        bytes: log_bytes,
    }];
    let error = match limiter.reserve(&log).await {
        Ok(mut reservation) => {
            reservation.release().await.unwrap();
            panic!("uncheckpointed main database growth must be admitted before a new log write");
        }
        Err(error) => error,
    };
    assert!(
        matches!(error, claw_api::ClawError::ResourceLimit(ref message)
        if message.contains("dimension=volume") && message.contains("database_headroom_bytes="))
    );
    assert_eq!(memory.get(&id).await.unwrap().unwrap().content, content);
    let after = storage.status().await.unwrap();
    assert_eq!((after.reservations, after.reserved_bytes), (0, 0));
    assert!(accounted_bytes(&after) <= 16 * MIB);
    eprintln!(
        "checkpoint_headroom pending={pending:?} main={} wal={} unknown_added={unknown_bytes} actual={actual_before} requested_log={log_bytes} database_headroom={headroom} threshold={threshold}",
        before.memory_database_bytes, before.memory_wal_bytes
    );
    snapshot.rollback().await.unwrap();
    drop(reader);
    drop(pool);
    memory.close().await;
    drop(memory);
    drop(vfs);
    drop(lifecycle);
    drop(limiter);
    drop(storage);
    root.close().unwrap();
}
