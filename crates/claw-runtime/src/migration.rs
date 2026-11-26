//! Offline candidate preparation; activation of real data is a separate operator action.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use claw_api::ClawError;
use claw_config::Config;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};

use crate::file_lock::{FileLock, LockKind};

type RequestMigrationRow = (String, String, String, String, String, String);

/// An isolated converted pair, with its original preimage kept beside it.
#[derive(Debug, Clone, Serialize)]
pub struct StorageMigrationReport {
    pub candidate_config: PathBuf,
    pub preimage: PathBuf,
    pub manifest: PathBuf,
    pub recovery_required: usize,
    pub graph_version: u32,
    pub checkpoint_version: u32,
    pub ledger_version: u32,
    pub original_memory_sha256: String,
    pub original_graph_sha256: String,
    pub candidate_memory_sha256: String,
    pub candidate_graph_sha256: String,
}

/// Prepare a new directory without modifying, deleting, or activating the source state.
/// The source runtime must already be stopped and drained. Failure retains the candidate.
pub async fn prepare_storage_migration(
    config: &Config,
    destination: &Path,
) -> Result<StorageMigrationReport, ClawError> {
    config
        .runtime
        .resources
        .validate()
        .map_err(ClawError::Config)?;
    let original_root = fs::canonicalize(&config.workspace.memory_dir)
        .map_err(|error| ClawError::Io(error.to_string()))?;
    if !original_root
        .join(".claw-storage-ledger.json")
        .try_exists()
        .map_err(|error| ClawError::Io(error.to_string()))?
    {
        return Err(ClawError::Config(
            "migration source has no original storage ledger; inspect its layout before converting"
                .into(),
        ));
    }
    let memory =
        fs::canonicalize(&config.memory.path).map_err(|error| ClawError::Io(error.to_string()))?;
    let graph = original_root.join("graph-checkpoints.db");
    let original_paths = crate::storage_budget::original_ledger_paths(
        &original_root,
        config.runtime.resources.storage,
    )?;
    if original_paths.0 != memory || original_paths.1 != graph {
        return Err(ClawError::Config(
            "migration configuration does not match the original ledger".into(),
        ));
    }
    let parent = destination.parent().ok_or_else(|| {
        ClawError::Config("migration destination needs an existing parent".into())
    })?;
    let parent = fs::canonicalize(parent).map_err(|error| ClawError::Io(error.to_string()))?;
    let destination = parent.join(
        destination
            .file_name()
            .ok_or_else(|| ClawError::Config("migration directory name is missing".into()))?,
    );
    if destination.starts_with(&original_root)
        || original_root.starts_with(&destination)
        || destination == memory
        || destination.starts_with(&original_paths.2)
        || original_paths.2.starts_with(&destination)
    {
        return Err(ClawError::Config(
            "migration candidate and original data must have separate roots".into(),
        ));
    }
    let mut locks = Vec::new();
    for (database, kind) in [
        (&memory, LockKind::Lifecycle),
        (&graph, LockKind::Lifecycle),
        (&graph, LockKind::Maintenance),
        (&graph, LockKind::Execution),
        (&graph, LockKind::Operations),
    ] {
        locks.push(Arc::new(
            FileLock::for_database(database, kind)?
                .try_exclusive()
                .await?
                .ok_or_else(|| ClawError::Busy {
                    scope: "storage_migration".into(),
                    limit: 1,
                    active: 1,
                })?,
        ));
    }
    let writers = OpenOptions::new()
        .read(true)
        .write(true)
        .open(original_root.join(".claw-storage-writers.lock"))
        .map_err(|error| ClawError::Io(format!("open original writer fence: {error}")))?;
    writers.try_lock().map_err(|_| ClawError::Busy {
        scope: "storage_migration_writers".into(),
        limit: 1,
        active: 1,
    })?;
    locks.push(Arc::new(writers));
    let source_recovery =
        crate::StateBackupManager::new(memory.clone(), original_root.join("memory-backups"), 3);
    source_recovery.check_recovery_reviews()?;
    crate::StateBackupManager::new(graph.clone(), original_root.join("backups"), 3)
        .check_recovery_reviews()?;
    fs::create_dir(&destination)
        .map_err(|error| ClawError::Io(format!("create isolated migration candidate: {error}")))?;
    write_new(
        &destination.join("migration.pending"),
        b"candidate preparation is incomplete; do not activate",
    )?;
    let preimage = destination.join("preimage");
    fs::create_dir(&preimage).map_err(|error| ClawError::Io(error.to_string()))?;
    let limits = config.runtime.resources.storage;
    snapshot(
        &memory,
        &preimage.join("memory.db"),
        limits.memory_db_bytes,
        locks.clone(),
    )
    .await?;
    snapshot(
        &graph,
        &preimage.join("graph-checkpoints.db"),
        limits.graph_db_bytes,
        locks.clone(),
    )
    .await?;
    let source_root = original_root.clone();
    let copy_root = destination.clone();
    let file_locks = locks.clone();
    tokio::task::spawn_blocking(move || {
        let _locks = file_locks;
        copy_file(
            &source_root.join(".claw-storage-ledger.json"),
            &copy_root.join("preimage/.claw-storage-ledger.json"),
            256 * 1024,
        )?;
        copy_directory(
            &source_root.join("media"),
            &copy_root.join("preimage/media"),
            limits.graph_db_bytes / 4,
        )?;
        for name in ["backups", "memory-backups"] {
            copy_directory(
                &source_root.join(name),
                &copy_root.join("preimage").join(name),
                limits.backup_temp_bytes,
            )?;
        }
        Ok::<_, ClawError>(())
    })
    .await
    .map_err(|error| ClawError::Io(format!("migration preimage worker failed: {error}")))??;
    let candidate_root = destination.join("runtime");
    fs::create_dir(&candidate_root).map_err(|error| ClawError::Io(error.to_string()))?;
    write_new(
        &candidate_root.join(".claw-migration-pending"),
        b"candidate conversion and validation are incomplete",
    )?;
    for name in ["backups", "memory-backups", "logs"] {
        fs::create_dir(candidate_root.join(name))
            .map_err(|error| ClawError::Io(error.to_string()))?;
    }
    let candidate_memory = candidate_root.join("memory.db");
    let candidate_graph = candidate_root.join("graph-checkpoints.db");
    let candidate = candidate_root.clone();
    let original = preimage.clone();
    tokio::task::spawn_blocking(move || {
        copy_file(
            &original.join("memory.db"),
            &candidate.join("memory.db"),
            limits.memory_db_bytes,
        )?;
        copy_file(
            &original.join("graph-checkpoints.db"),
            &candidate.join("graph-checkpoints.db"),
            limits.graph_db_bytes,
        )?;
        copy_file(
            &original.join(".claw-storage-ledger.json"),
            &candidate.join(".claw-storage-ledger.json"),
            256 * 1024,
        )?;
        copy_directory(
            &original.join("media"),
            &candidate.join("media"),
            limits.graph_db_bytes / 4,
        )?;
        Ok::<_, ClawError>(())
    })
    .await
    .map_err(|error| ClawError::Io(format!("migration candidate worker failed: {error}")))??;
    crate::storage_budget::migrate_candidate_ledger(
        &candidate_root,
        &original_root,
        &candidate_memory,
        &candidate_graph,
        &candidate_root.join("logs"),
        limits,
    )?;
    initialize_candidate_schema(&candidate_memory, &candidate_graph, &candidate_root, limits)
        .await?;
    let recovery_required = convert_pair(
        &candidate_memory,
        &candidate_graph,
        &original_root,
        &candidate_root,
    )
    .await?;
    crate::storage_budget::StorageBudget::new(
        &candidate_root,
        &candidate_memory,
        &candidate_graph,
        &candidate_root.join("memory-backups"),
        &candidate_root.join("backups"),
        &candidate_root.join("logs"),
        limits,
    )?
    .status()
    .await?;
    let mut candidate_config = config.clone();
    candidate_config.workspace.memory_dir = candidate_root.clone();
    candidate_config.memory.path = candidate_memory;
    candidate_config.workspace.logs_dir = candidate_root.join("logs");
    let config_path = destination.join("candidate.toml");
    candidate_config.save(&config_path)?;
    let manifest = destination.join("migration.json");
    let report = StorageMigrationReport {
        candidate_config: config_path,
        preimage: preimage.clone(),
        manifest: manifest.clone(),
        recovery_required,
        graph_version: crate::GRAPH_VERSION,
        checkpoint_version: crate::AGENT_CHECKPOINT_VERSION,
        ledger_version: 3,
        original_memory_sha256: hash_file(&preimage.join("memory.db"))?,
        original_graph_sha256: hash_file(&preimage.join("graph-checkpoints.db"))?,
        candidate_memory_sha256: hash_file(&candidate_root.join("memory.db"))?,
        candidate_graph_sha256: hash_file(&candidate_graph)?,
    };
    let encoded = serde_json::to_vec_pretty(&report)
        .map_err(|error| ClawError::Serialization(error.to_string()))?;
    write_new(&manifest, &encoded)?;
    fs::remove_file(candidate_root.join(".claw-migration-pending"))
        .map_err(|error| ClawError::Io(error.to_string()))?;
    fs::remove_file(destination.join("migration.pending"))
        .map_err(|error| ClawError::Io(error.to_string()))?;
    #[cfg(unix)]
    File::open(&destination)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| ClawError::Io(error.to_string()))?;
    Ok(report)
}

async fn snapshot(
    source: &Path,
    destination: &Path,
    max_bytes: u64,
    locks: Vec<Arc<File>>,
) -> Result<(), ClawError> {
    let options = SqliteConnectOptions::new()
        .filename(source)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::ZERO);
    let options = claw_memory::sqlite::with_sqlite_lifetime_guard(
        options,
        "__claw_migration_source_locks",
        Arc::new(locks.clone()),
    );
    let mut connection = SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
    let destination = destination
        .to_str()
        .ok_or_else(|| ClawError::Io("migration path is not UTF-8".into()))?;
    let result = async {
        let pages: i64 = sqlx::query_scalar("PRAGMA page_count")
            .fetch_one(&mut connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
            .fetch_one(&mut connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if pages
            .checked_mul(page_size)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .is_none_or(|bytes| bytes > max_bytes)
        {
            return Err(ClawError::ResourceLimit(
                "migration source exceeds its original database limit".into(),
            ));
        }
        sqlx::query("VACUUM INTO ?")
            .bind(destination)
            .execute(&mut connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
    }
    .await;
    let closed = connection
        .close()
        .await
        .map_err(|error| ClawError::Database(error.to_string()));
    drop(locks);
    result.and(closed)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), ClawError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| ClawError::Io(error.to_string()))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|error| ClawError::Io(error.to_string()))
}

fn copy_file(source: &Path, destination: &Path, max_bytes: u64) -> Result<(), ClawError> {
    let metadata =
        fs::symlink_metadata(source).map_err(|error| ClawError::Io(error.to_string()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > max_bytes {
        return Err(ClawError::ResourceLimit(
            "migration source file is invalid or over its limit".into(),
        ));
    }
    let mut input = File::open(source).map_err(|error| ClawError::Io(error.to_string()))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| ClawError::Io(error.to_string()))?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut remaining = metadata.len();
    while remaining != 0 {
        let amount = remaining.min(buffer.len() as u64) as usize;
        input
            .read_exact(&mut buffer[..amount])
            .map_err(|error| ClawError::Io(error.to_string()))?;
        output
            .write_all(&buffer[..amount])
            .map_err(|error| ClawError::Io(error.to_string()))?;
        hash.update(&buffer[..amount]);
        remaining -= amount as u64;
    }
    output
        .sync_all()
        .map_err(|error| ClawError::Io(error.to_string()))?;
    if input
        .metadata()
        .map_err(|error| ClawError::Io(error.to_string()))?
        .len()
        != metadata.len()
    {
        return Err(ClawError::Execution(
            "source changed while copying migration preimage".into(),
        ));
    }
    drop(output);
    let expected = hash.finalize();
    let mut verify = File::open(destination).map_err(|error| ClawError::Io(error.to_string()))?;
    let mut actual = Sha256::new();
    loop {
        let read = verify
            .read(&mut buffer)
            .map_err(|error| ClawError::Io(error.to_string()))?;
        if read == 0 {
            break;
        }
        actual.update(&buffer[..read]);
    }
    if actual.finalize() != expected {
        return Err(ClawError::Serialization(
            "migration copy checksum differs".into(),
        ));
    }
    Ok(())
}

fn hash_file(path: &Path) -> Result<String, ClawError> {
    let mut file = File::open(path).map_err(|error| ClawError::Io(error.to_string()))?;
    let mut buffer = [0_u8; 64 * 1024];
    let mut hash = Sha256::new();
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| ClawError::Io(error.to_string()))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn copy_directory(source: &Path, destination: &Path, max_bytes: u64) -> Result<(), ClawError> {
    if !source
        .try_exists()
        .map_err(|error| ClawError::Io(error.to_string()))?
    {
        fs::create_dir(destination).map_err(|error| ClawError::Io(error.to_string()))?;
        return Ok(());
    }
    let mut pending = vec![(source.to_path_buf(), destination.to_path_buf())];
    let mut bytes = 0_u64;
    let mut count = 0;
    while let Some((source, destination)) = pending.pop() {
        if fs::symlink_metadata(&source)
            .map_err(|error| ClawError::Io(error.to_string()))?
            .file_type()
            .is_symlink()
        {
            return Err(ClawError::Config(
                "migration directories cannot contain symlinks".into(),
            ));
        }
        fs::create_dir(&destination).map_err(|error| ClawError::Io(error.to_string()))?;
        for entry in fs::read_dir(&source).map_err(|error| ClawError::Io(error.to_string()))? {
            let entry = entry.map_err(|error| ClawError::Io(error.to_string()))?;
            count += 1;
            if count > 4096 {
                return Err(ClawError::ResourceLimit(
                    "migration directory exceeds its file bound".into(),
                ));
            }
            let metadata = entry
                .metadata()
                .map_err(|error| ClawError::Io(error.to_string()))?;
            if entry
                .file_type()
                .map_err(|error| ClawError::Io(error.to_string()))?
                .is_symlink()
            {
                return Err(ClawError::Config(
                    "migration directories cannot contain symlinks".into(),
                ));
            }
            if metadata.is_dir() {
                pending.push((entry.path(), destination.join(entry.file_name())));
            } else {
                bytes = bytes.checked_add(metadata.len()).ok_or_else(|| {
                    ClawError::ResourceLimit("migration copy length overflow".into())
                })?;
                if bytes > max_bytes {
                    return Err(ClawError::ResourceLimit(
                        "migration directory exceeds its original quota".into(),
                    ));
                }
                copy_file(
                    &entry.path(),
                    &destination.join(entry.file_name()),
                    max_bytes,
                )?;
            }
        }
    }
    Ok(())
}

async fn convert_pair(
    memory: &Path,
    graph: &Path,
    original_root: &Path,
    candidate_root: &Path,
) -> Result<usize, ClawError> {
    let mut graph_connection = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(graph)
            .create_if_missing(false),
    )
    .await
    .map_err(|error| ClawError::Database(error.to_string()))?;
    let memory_connection = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(memory)
            .create_if_missing(false),
    )
    .await;
    let mut memory_connection = match memory_connection {
        Ok(connection) => connection,
        Err(error) => {
            graph_connection
                .close()
                .await
                .map_err(|close| ClawError::Database(close.to_string()))?;
            return Err(ClawError::Database(error.to_string()));
        }
    };
    let result = convert_records(
        &mut memory_connection,
        &mut graph_connection,
        original_root,
        candidate_root,
    )
    .await;
    let result = match result {
        Ok(count) => {
            async {
                for connection in [&mut graph_connection, &mut memory_connection] {
                    let (busy, log, checkpointed): (i64, i64, i64) =
                        sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
                            .fetch_one(connection)
                            .await
                            .map_err(|error| ClawError::Database(error.to_string()))?;
                    if busy != 0 || log != checkpointed {
                        return Err(ClawError::Execution(
                            "migration candidate checkpoint is incomplete".into(),
                        ));
                    }
                }
                Ok(count)
            }
            .await
        }
        Err(error) => Err(error),
    };
    let graph_closed = graph_connection
        .close()
        .await
        .map_err(|error| ClawError::Database(error.to_string()));
    let memory_closed = memory_connection
        .close()
        .await
        .map_err(|error| ClawError::Database(error.to_string()));
    match (result, graph_closed, memory_closed) {
        (Ok(count), Ok(()), Ok(())) => Ok(count),
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => Err(error),
    }
}

async fn initialize_candidate_schema(
    memory: &Path,
    graph: &Path,
    root: &Path,
    limits: claw_api::budget::StorageLimits,
) -> Result<(), ClawError> {
    use claw_api::storage_budget::{StorageLimiter, WalDatabase};
    let storage = crate::storage_budget::StorageBudget::new(
        root,
        memory,
        graph,
        &root.join("memory-backups"),
        &root.join("backups"),
        &root.join("logs"),
        limits,
    )?;
    let limiter: Arc<dyn StorageLimiter> = storage;
    let graph_vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
        graph,
        WalDatabase::Graph,
        limits.wal_per_database_hard_bytes,
    )?;
    let checkpoints = crate::CheckpointManager::open_with_managed_storage(
        graph,
        &limits,
        limiter.clone(),
        graph_vfs.clone(),
    )
    .await?;
    let store = crate::SqliteCheckpointStore::from_shared_pool(
        checkpoints.shared_pool(),
        graph,
        &limits,
        limiter.clone(),
        Some(graph_vfs.clone()),
    )
    .await?;
    crate::media::MediaStore::open(
        checkpoints.shared_pool(),
        graph_vfs,
        limiter.clone(),
        root,
        graph,
        limits,
    )
    .await?;
    store.close().await;
    checkpoints.close().await;
    let memory_vfs = claw_memory::sqlite_vfs::WalVfsDatabase::register(
        memory,
        WalDatabase::Memory,
        limits.wal_per_database_hard_bytes,
    )?;
    let lifecycle = Arc::new(
        FileLock::for_database(memory, LockKind::Lifecycle)?
            .shared()
            .await?,
    );
    let memory = claw_memory::SqliteMemory::open_with_managed_storage(
        memory,
        2,
        &limits,
        limiter.clone(),
        lifecycle,
        memory_vfs.clone(),
    )
    .await?;
    let sessions = crate::SessionManager::from_shared_pool(
        memory.runtime_shared_pool().await?,
        &limits,
        limiter,
        Some(memory_vfs),
    )
    .await?;
    sessions.close().await;
    memory.close().await;
    Ok(())
}

async fn convert_records(
    memory: &mut SqliteConnection,
    graph: &mut SqliteConnection,
    original_root: &Path,
    candidate_root: &Path,
) -> Result<usize, ClawError> {
    for connection in [&mut *memory, &mut *graph] {
        let status: String = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_one(connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if status != "ok" {
            return Err(ClawError::Database(
                "migration candidate integrity check failed".into(),
            ));
        }
    }
    for (table, field, graph_database) in [
        ("graph_runs", "data", true),
        ("tool_actions", "data", true),
        ("checkpoints", "data", true),
        ("sessions", "messages", false),
        ("runtime_requests", "messages", false),
    ] {
        let connection = if graph_database {
            &mut *graph
        } else {
            &mut *memory
        };
        if table_exists(connection, table).await? {
            let sql = format!(
                "SELECT EXISTS(SELECT 1 FROM {table} WHERE length(CAST({field} AS BLOB)) > 262144)"
            );
            let oversized: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(connection)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            if oversized != 0 {
                return Err(ClawError::ResourceLimit(format!(
                    "migration retains oversized {table}.{field}; inspect the preimage"
                )));
            }
        }
    }
    let recovery_required = convert_graph_checkpoints(graph).await?;
    convert_action_records(graph).await?;
    convert_agent_checkpoints(graph).await?;
    convert_session_messages(memory).await?;
    convert_request_records(memory).await?;
    if table_exists(memory, "runtime_storage_layout").await? {
        let original_graph = original_root.join("graph-checkpoints.db");
        let candidate_graph = candidate_root.join("graph-checkpoints.db");
        sqlx::query(
            "UPDATE runtime_storage_layout SET graph_database = ?, memory_backups = ? WHERE id = 1",
        )
        .bind(
            candidate_graph
                .to_str()
                .ok_or_else(|| ClawError::Io("candidate path is not UTF-8".into()))?,
        )
        .bind(
            candidate_root
                .join("memory-backups")
                .to_str()
                .ok_or_else(|| ClawError::Io("candidate backup path is not UTF-8".into()))?,
        )
        .execute(&mut *memory)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        if table_exists(memory, "runtime_requests").await? {
            sqlx::query("UPDATE runtime_requests SET graph_gc = json_set(graph_gc, '$.store_id', ?) WHERE graph_gc IS NOT NULL AND json_valid(graph_gc) AND json_extract(graph_gc, '$.store_id') = ?")
                .bind(candidate_graph.to_str()).bind(original_graph.to_str()).execute(&mut *memory).await.map_err(|error| ClawError::Database(error.to_string()))?;
        }
    }
    let media = crate::media::file_inventory(graph).await?;
    for reference in media {
        let file = candidate_root
            .join("media")
            .join(format!("{}.bin", reference.id));
        let metadata =
            fs::symlink_metadata(&file).map_err(|error| ClawError::Io(error.to_string()))?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() != reference.length
        {
            return Err(ClawError::Serialization(
                "migration media is missing or invalid".into(),
            ));
        }
        let bytes = fs::read(file).map_err(|error| ClawError::Io(error.to_string()))?;
        if bytes.len() as u64 != reference.length
            || format!("{:x}", Sha256::digest(&bytes)) != reference.sha256
        {
            return Err(ClawError::Serialization(
                "migration media checksum differs".into(),
            ));
        }
    }
    for connection in [&mut *memory, &mut *graph] {
        let status: String = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_one(connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if status != "ok" {
            return Err(ClawError::Database(
                "converted migration candidate failed integrity check".into(),
            ));
        }
    }
    Ok(recovery_required)
}

async fn convert_graph_checkpoints(graph: &mut SqliteConnection) -> Result<usize, ClawError> {
    let mut recovery_required = 0;
    if table_exists(graph, "graph_runs").await? {
        let mut cursor = String::new();
        loop {
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as("SELECT run_id, data FROM graph_runs WHERE run_id > ? AND length(data) <= 262144 ORDER BY run_id LIMIT 32")
                .bind(&cursor).fetch_all(&mut *graph).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if rows.is_empty() {
                break;
            }
            let mut transaction = graph
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            for (run_id, data) in rows {
                cursor = run_id.clone();
                let mut checkpoint: crate::GraphCheckpoint = serde_json::from_slice(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if checkpoint.graph_version > crate::GRAPH_VERSION || checkpoint.run_id != run_id {
                    return Err(ClawError::Serialization(
                        "unknown graph format or identity".into(),
                    ));
                }
                checkpoint.graph_version = crate::GRAPH_VERSION;
                if !checkpoint.status.is_terminal() {
                    checkpoint.status = crate::RunStatus::Waiting;
                    checkpoint.interrupt = Some(crate::Interrupt::UncertainSideEffect {
                        action_id: checkpoint.state.action.id.clone(),
                        tool_name: checkpoint.state.action.name.clone(),
                    });
                    recovery_required += 1;
                }
                let data = encode_bounded(&checkpoint)?;
                sqlx::query("UPDATE graph_runs SET data = ? WHERE run_id = ?")
                    .bind(data)
                    .bind(run_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
            transaction
                .commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
    }
    Ok(recovery_required)
}

async fn convert_action_records(graph: &mut SqliteConnection) -> Result<(), ClawError> {
    if table_exists(graph, "tool_actions").await? {
        let mut cursor = (String::new(), String::new());
        loop {
            let rows: Vec<(String, String, Vec<u8>)> = sqlx::query_as("SELECT run_id, action_id, data FROM tool_actions WHERE (run_id, action_id) > (?, ?) AND length(data) <= 262144 ORDER BY run_id, action_id LIMIT 32")
                .bind(&cursor.0).bind(&cursor.1).fetch_all(&mut *graph).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if rows.is_empty() {
                break;
            }
            let mut transaction = graph
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            for (run, id, data) in rows {
                cursor = (run.clone(), id.clone());
                let action: crate::ToolActionRecord = serde_json::from_slice(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if action.run_id != run || action.action_id != id {
                    return Err(ClawError::Serialization(
                        "legacy action identity does not match its row".into(),
                    ));
                }
                sqlx::query("UPDATE tool_actions SET data = ? WHERE run_id = ? AND action_id = ?")
                    .bind(encode_bounded(&action)?)
                    .bind(run)
                    .bind(id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
            transaction
                .commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
    }
    Ok(())
}

async fn convert_agent_checkpoints(graph: &mut SqliteConnection) -> Result<(), ClawError> {
    if table_exists(graph, "checkpoints").await? {
        let mut cursor = String::new();
        loop {
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as("SELECT trace_id, data FROM checkpoints WHERE trace_id > ? AND length(data) <= 262144 ORDER BY trace_id LIMIT 32")
                .bind(&cursor).fetch_all(&mut *graph).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if rows.is_empty() {
                break;
            }
            let mut transaction = graph
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            for (trace_id, data) in rows {
                cursor = trace_id.clone();
                let mut checkpoint: crate::AgentCheckpoint = serde_json::from_slice(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                if checkpoint.version > crate::AGENT_CHECKPOINT_VERSION
                    || checkpoint.trace_id != trace_id
                {
                    return Err(ClawError::Serialization(
                        "unknown checkpoint format or identity".into(),
                    ));
                }
                checkpoint.version = crate::AGENT_CHECKPOINT_VERSION;
                convert_messages(&mut checkpoint.messages);
                sqlx::query("UPDATE checkpoints SET data = ? WHERE trace_id = ?")
                    .bind(encode_bounded(&checkpoint)?)
                    .bind(trace_id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
            transaction
                .commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
    }
    Ok(())
}

async fn convert_session_messages(memory: &mut SqliteConnection) -> Result<(), ClawError> {
    if table_exists(memory, "sessions").await? {
        let mut cursor = String::new();
        loop {
            let rows: Vec<(String, String)> = sqlx::query_as("SELECT id, messages FROM sessions WHERE id > ? AND length(CAST(messages AS BLOB)) <= 262144 ORDER BY id LIMIT 32")
                .bind(&cursor).fetch_all(&mut *memory).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if rows.is_empty() {
                break;
            }
            let mut transaction = memory
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            for (id, data) in rows {
                cursor = id.clone();
                let mut messages: Vec<claw_api::Message> = serde_json::from_str(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                convert_messages(&mut messages);
                let encoded = String::from_utf8(encode_bounded(&messages)?)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                sqlx::query("UPDATE sessions SET messages = ? WHERE id = ?")
                    .bind(encoded)
                    .bind(id)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
            }
            transaction
                .commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
    }
    Ok(())
}

async fn convert_request_records(memory: &mut SqliteConnection) -> Result<(), ClawError> {
    if table_exists(memory, "runtime_requests").await? {
        let mut cursor = (String::new(), String::new(), String::new());
        loop {
            let rows: Vec<RequestMigrationRow> = sqlx::query_as("SELECT namespace, thread_id, request_id, trace_id, run_id, messages FROM runtime_requests WHERE (namespace, thread_id, request_id) > (?, ?, ?) AND length(CAST(messages AS BLOB)) <= 262144 ORDER BY namespace, thread_id, request_id LIMIT 32")
                .bind(&cursor.0).bind(&cursor.1).bind(&cursor.2).fetch_all(&mut *memory).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if rows.is_empty() {
                break;
            }
            let mut transaction = memory
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            for (namespace, thread_id, request_id, trace_id, run_id, data) in rows {
                cursor = (namespace.clone(), thread_id.clone(), request_id.clone());
                let mut messages: Vec<claw_api::Message> = serde_json::from_str(&data)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                convert_messages(&mut messages);
                let error = claw_api::RuntimeErrorInfo::from_error(&ClawError::ContextRecoveryRequired { trace_id, run_id, reason:"offline migration retains the original context; explicit reconciliation is required before resuming".into() });
                let encoded = String::from_utf8(encode_bounded(&messages)?)
                    .map_err(|error| ClawError::Serialization(error.to_string()))?;
                sqlx::query("UPDATE runtime_requests SET messages = ?, lifecycle_state = CASE WHEN lifecycle_state IN ('completed','completed_pending_ack','cancelled','failed') THEN lifecycle_state ELSE 'recovery_required' END, runtime_error_json = CASE WHEN lifecycle_state IN ('completed','completed_pending_ack','cancelled','failed') THEN runtime_error_json ELSE ? END WHERE namespace = ? AND thread_id = ? AND request_id = ?")
                    .bind(encoded).bind(serde_json::to_string(&error).map_err(|error| ClawError::Serialization(error.to_string()))?)
                    .bind(namespace).bind(thread_id).bind(request_id).execute(&mut *transaction).await.map_err(|error| ClawError::Database(error.to_string()))?;
            }
            transaction
                .commit()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
        }
    }
    Ok(())
}

async fn table_exists(connection: &mut SqliteConnection, name: &str) -> Result<bool, ClawError> {
    sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
    )
    .bind(name)
    .fetch_one(connection)
    .await
    .map(|count| count != 0)
    .map_err(|error| ClawError::Database(error.to_string()))
}

fn encode_bounded(value: &impl Serialize) -> Result<Vec<u8>, ClawError> {
    claw_api::budget::serialized_json_size(value, 256 * 1024)?;
    serde_json::to_vec(value).map_err(|error| ClawError::Serialization(error.to_string()))
}

fn convert_messages(messages: &mut [claw_api::Message]) {
    for message in messages {
        if message.role == claw_api::Role::Tool
            && let claw_api::MessageContent::Text(text) = &message.content
        {
            let output = if text.starts_with("Error:") || text.starts_with("Tool not found") {
                claw_api::ToolOutput::error(text)
            } else {
                claw_api::ToolOutput::text(text)
            };
            message.content = output.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn failed_candidate_retains_pending_marker_preimage_and_original_database() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("original");
        fs::create_dir(&root).unwrap();
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.db");
        let services = crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        services.shutdown().await.unwrap();
        drop(services);
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let mut graph =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&graph_path))
                .await
                .unwrap();
        sqlx::query("INSERT INTO graph_runs (run_id,data) VALUES ('oversized', ?)")
            .bind(vec![b'x'; 262_145])
            .execute(&mut graph)
            .await
            .unwrap();
        graph.close().await.unwrap();
        let original = hash_file(&graph_path).unwrap();
        let candidate = directory.path().join("failed-candidate");
        assert!(matches!(
            prepare_storage_migration(&config, &candidate).await,
            Err(ClawError::ResourceLimit(_))
        ));
        assert_eq!(hash_file(&graph_path).unwrap(), original);
        assert!(candidate.join("migration.pending").exists());
        assert!(candidate.join("runtime/.claw-migration-pending").exists());
        assert!(candidate.join("preimage/graph-checkpoints.db").exists());
        let mut incomplete = config.clone();
        incomplete.workspace.memory_dir = candidate.join("runtime");
        incomplete.memory.path = candidate.join("runtime/memory.db");
        assert!(matches!(
            crate::RuntimeServices::start(&incomplete, crate::RuntimeProfile::PcAgent).await,
            Err(crate::RuntimeServiceError::RecoveryRequired(_))
        ));
        assert!(
            prepare_storage_migration(&config, &candidate)
                .await
                .is_err()
        );
        assert_eq!(hash_file(&graph_path).unwrap(), original);
    }

    #[tokio::test]
    async fn offline_candidate_preserves_original_files_and_quarantines_unknown_context() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("original");
        fs::create_dir(&root).unwrap();
        let mut config = Config::default();
        config.workspace.root = root.clone();
        config.workspace.memory_dir = root.join("runtime");
        config.workspace.logs_dir = root.join("logs");
        config.workspace.temp_dir = root.join("tmp");
        config.memory.path = root.join("memory.db");
        let services = crate::RuntimeServices::start(&config, crate::RuntimeProfile::PcAgent)
            .await
            .unwrap();
        let blocked = directory.path().join("blocked-candidate");
        assert!(prepare_storage_migration(&config, &blocked).await.is_err());
        assert!(!blocked.exists());
        services.shutdown().await.unwrap();
        drop(services);
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let mut graph =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&graph_path))
                .await
                .unwrap();
        let now = chrono::Utc::now();
        let checkpoint = crate::GraphCheckpoint {
            graph_version: 1,
            run_id: "legacy-run".into(),
            thread_id: "legacy-thread".into(),
            status: crate::RunStatus::Running,
            current_node: crate::NodeId::ExecuteTool,
            sequence: 1,
            state: crate::GraphState {
                goal: "legacy".into(),
                action: claw_api::Action::new(
                    "action",
                    claw_api::ActionKind::Custom("capture".into()),
                    "capture",
                    json!({}),
                ),
                parent_namespace: Vec::new(),
                confirmation_granted: false,
                snapshot_fingerprint: None,
                budget: None,
                skill_plan: None,
            },
            interrupt: None,
            updated_at: now,
            owner: None,
            collected: false,
        };
        sqlx::query("INSERT INTO graph_runs (run_id, data) VALUES (?, ?)")
            .bind(&checkpoint.run_id)
            .bind(serde_json::to_vec(&checkpoint).unwrap())
            .execute(&mut graph)
            .await
            .unwrap();
        let action = crate::ToolActionRecord {
            result_metadata: None,
            run_id: checkpoint.run_id.clone(),
            action_id: "action".into(),
            tool_name: "capture".into(),
            idempotency_key: "original-key".into(),
            semantics: claw_api::ToolSemantics::default(),
            phase: crate::ToolActionPhase::Prepared,
            output: Some(claw_api::ToolOutput::text("saved result")),
            error: None,
            updated_at: now,
            recovery: None,
        };
        let mut old_action = serde_json::to_value(&action).unwrap();
        old_action["output"] = json!("saved result");
        sqlx::query("INSERT INTO tool_actions (run_id, action_id, data) VALUES (?, ?, ?)")
            .bind(&action.run_id)
            .bind(&action.action_id)
            .bind(serde_json::to_vec(&old_action).unwrap())
            .execute(&mut graph)
            .await
            .unwrap();
        graph.close().await.unwrap();
        let checkpoints = crate::CheckpointManager::new(&format!(
            "sqlite://{}",
            graph_path.to_string_lossy().replace('\\', "/")
        ))
        .await
        .unwrap();
        let old_checkpoint = crate::AgentCheckpoint {
            tool_call: None,
            version: 4,
            trace_id: "legacy-trace".into(),
            user_message: "legacy input".into(),
            input_parts: Vec::new(),
            skill_invocations: None,
            messages: vec![claw_api::Message {
                role: claw_api::Role::Tool,
                content: "saved tool text".into(),
                name: Some("capture".into()),
                tool_call_id: Some("action".into()),
                tool_calls: None,
            }],
            iteration: 1,
            tool_calls_received: 1,
            phase: crate::AgentCheckpointPhase::ToolsPending,
            pending_tool_calls: Vec::new(),
            final_response: None,
            saved_at: chrono::Utc::now().to_rfc3339(),
            estimated_tokens: 8,
        };
        checkpoints.save(&old_checkpoint).await.unwrap();
        checkpoints.close().await;
        let mut memory = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(&config.memory.path),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO sessions (id,name,created_at,updated_at,messages) VALUES ('legacy-thread','Legacy','old','old',?)")
            .bind(r#"[{"role":"Tool","content":"Error: failed capture","tool_call_id":"action"}]"#).execute(&mut memory).await.unwrap();
        sqlx::query("INSERT INTO runtime_requests (namespace,thread_id,request_id,user_message,trace_id,snapshot_fingerprint,run_id,state,lifecycle_state,created_at,updated_at) VALUES ('runtime','legacy-thread','legacy-request','legacy input','legacy-trace','old','agent:legacy-trace','running','running','old','old')")
            .execute(&mut memory).await.unwrap();
        memory.close().await.unwrap();
        let ledger_path = config
            .workspace
            .memory_dir
            .join(".claw-storage-ledger.json");
        let mut ledger: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
        ledger["version"] = json!(2);
        fs::write(&ledger_path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        let original_ledger = fs::read(&ledger_path).unwrap();
        let original_memory = hash_file(&config.memory.path).unwrap();
        let original_graph = hash_file(&graph_path).unwrap();
        let report = prepare_storage_migration(&config, &directory.path().join("candidate"))
            .await
            .unwrap();
        assert_eq!(fs::read(&ledger_path).unwrap(), original_ledger);
        assert_eq!(hash_file(&config.memory.path).unwrap(), original_memory);
        assert_eq!(hash_file(&graph_path).unwrap(), original_graph);
        assert_eq!(report.recovery_required, 1);
        assert!(report.manifest.exists());
        assert!(
            !report
                .manifest
                .parent()
                .unwrap()
                .join("migration.pending")
                .exists()
        );
        let candidate = Config::load(&report.candidate_config).unwrap();
        let mut graph = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(candidate.workspace.memory_dir.join("graph-checkpoints.db")),
        )
        .await
        .unwrap();
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM graph_runs WHERE run_id='legacy-run'")
                .fetch_one(&mut graph)
                .await
                .unwrap();
        let converted: crate::GraphCheckpoint = serde_json::from_slice(&data).unwrap();
        assert_eq!(converted.graph_version, crate::GRAPH_VERSION);
        assert_eq!(converted.status, crate::RunStatus::Waiting);
        assert!(converted.owner.is_none());
        assert!(converted.state.budget.is_none());
        assert!(matches!(
            converted.interrupt,
            Some(crate::Interrupt::UncertainSideEffect { .. })
        ));
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM checkpoints WHERE trace_id='legacy-trace'")
                .fetch_one(&mut graph)
                .await
                .unwrap();
        let converted_checkpoint: crate::AgentCheckpoint = serde_json::from_slice(&data).unwrap();
        assert_eq!(
            converted_checkpoint.version,
            crate::AGENT_CHECKPOINT_VERSION
        );
        assert!(
            matches!(&converted_checkpoint.messages[0].content, claw_api::MessageContent::Tool(output) if !output.is_error)
        );
        let data: Vec<u8> = sqlx::query_scalar(
            "SELECT data FROM tool_actions WHERE run_id='legacy-run' AND action_id='action'",
        )
        .fetch_one(&mut graph)
        .await
        .unwrap();
        let converted_action: crate::ToolActionRecord = serde_json::from_slice(&data).unwrap();
        assert_eq!(converted_action.phase, crate::ToolActionPhase::Prepared);
        assert_eq!(
            converted_action.output.unwrap().text_projection(),
            "saved result"
        );
        graph.close().await.unwrap();
        let mut memory = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(&candidate.memory.path),
        )
        .await
        .unwrap();
        let state: String = sqlx::query_scalar(
            "SELECT lifecycle_state FROM runtime_requests WHERE request_id='legacy-request'",
        )
        .fetch_one(&mut memory)
        .await
        .unwrap();
        assert_eq!(state, "recovery_required");
        let messages: String =
            sqlx::query_scalar("SELECT messages FROM sessions WHERE id='legacy-thread'")
                .fetch_one(&mut memory)
                .await
                .unwrap();
        let messages: Vec<claw_api::Message> = serde_json::from_str(&messages).unwrap();
        assert!(
            matches!(&messages[0].content, claw_api::MessageContent::Tool(output) if output.is_error)
        );
        memory.close().await.unwrap();
        assert!(
            fs::read(report.preimage.join(".claw-storage-ledger.json")).unwrap() == original_ledger
        );
    }
}
