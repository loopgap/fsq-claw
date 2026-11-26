//! Versioned, checksummed snapshots for the runtime state database.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::ClawError;
use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter};
use claw_memory::SqliteMemory;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};

use crate::{CheckpointManager, GraphOwner};

const BACKUP_MANIFEST_VERSION: u32 = 1;
static NEXT_BACKUP_ID: AtomicU64 = AtomicU64::new(1);

#[async_trait]
pub trait ConsistentSqliteSource: Send + Sync {
    async fn consistent_copy(&self, destination: &Path) -> Result<(), ClawError>;
}

#[async_trait]
impl ConsistentSqliteSource for CheckpointManager {
    async fn consistent_copy(&self, destination: &Path) -> Result<(), ClawError> {
        CheckpointManager::consistent_copy(self, destination).await
    }
}

#[async_trait]
impl ConsistentSqliteSource for SqliteMemory {
    async fn consistent_copy(&self, destination: &Path) -> Result<(), ClawError> {
        SqliteMemory::consistent_copy(self, destination).await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub created_at: String,
    pub database_file: String,
    pub size_bytes: u64,
    pub sha256: String,
    /// A paired snapshot is usable only after this common manifest is published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_manifest: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairedBackupManifest {
    schema_version: u32,
    id: String,
    created_at: String,
    memory_database: PathBuf,
    graph_database: PathBuf,
    memory_manifest: PathBuf,
    graph_manifest: PathBuf,
    memory_sha256: String,
    graph_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    media: Vec<claw_api::media::MediaRef>,
}

/// Published snapshots from one consistent pair of database views.
#[derive(Debug, Clone)]
pub(crate) struct PairedBackupReport {
    pub memory: BackupReport,
    pub graph: BackupReport,
    pub manifest: PathBuf,
}

/// Both databases restored from the same published pair.
#[derive(Debug, Clone)]
pub(crate) struct PairedRestoreReport {
    pub memory: RestoreReport,
    pub graph: RestoreReport,
    pub manifest: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
struct RecoveryReview {
    schema_version: u32,
    database_path: String,
    backup_manifest_path: String,
    backup_sha256: String,
    created_at: String,
    status: String,
    reconciled_by: Option<String>,
    reconciliation_note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BackupReport {
    pub database: PathBuf,
    pub manifest: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Cheap recovery projection. `latest_verified` is computed from the
/// manifest checksum, while the database itself remains owned by the runtime
/// recovery path and is never exposed to presentation layers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupStatus {
    pub database_path: String,
    pub backup_directory: String,
    pub retention: usize,
    pub available_manifests: usize,
    pub latest_created_at: Option<String>,
    pub latest_sha256: Option<String>,
    pub latest_verified: bool,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub restored_from: PathBuf,
    pub quarantined_database: Option<PathBuf>,
}

#[derive(Debug)]
pub struct StateBackupManager {
    database_path: PathBuf,
    backup_dir: PathBuf,
    retention: usize,
    status_cache: Mutex<Option<(Instant, BackupStatus)>>,
    verification: Mutex<Option<BackupVerification>>,
    #[cfg(test)]
    pair_pause: Mutex<Option<Arc<PairSnapshotPause>>>,
    #[cfg(test)]
    pair_io_pause: Mutex<Option<Arc<crate::sqlite_backup::TestIoPause>>>,
    #[cfg(test)]
    pair_cancel_after_publish: AtomicBool,
    #[cfg(test)]
    fail_restore_before_activation: AtomicBool,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct PairSnapshotPause {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct CancelBackupOnDrop {
    cancel: Arc<AtomicBool>,
    complete: bool,
}

struct BackupLifetime {
    _maintenance: Arc<crate::file_lock::MaintenanceGuard>,
    _operation: File,
    _execution: File,
    _limiter: Arc<dyn StorageLimiter>,
}

impl Drop for CancelBackupOnDrop {
    fn drop(&mut self) {
        if !self.complete {
            self.cancel.store(true, Ordering::Release);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BackupStamp {
    manifest: PathBuf,
    manifest_size: u64,
    manifest_modified: Option<std::time::SystemTime>,
    database: PathBuf,
    database_size: u64,
    database_modified: Option<std::time::SystemTime>,
    database_created: Option<std::time::SystemTime>,
    expected_sha256: String,
    #[cfg(unix)]
    database_device: u64,
    #[cfg(unix)]
    database_inode: u64,
}

#[derive(Debug)]
struct BackupVerification {
    files: Vec<BackupStamp>,
    handles: Vec<File>,
    index: usize,
    offset: u64,
    hasher: Sha256,
}

struct SnapshotLifetime {
    _limiter: Arc<dyn StorageLimiter>,
    _maintenance: Arc<crate::file_lock::MaintenanceGuard>,
    _operation: Arc<File>,
    _memory_lifecycle: Option<Arc<File>>,
    _graph_lifecycle: Option<Arc<File>>,
}

impl StateBackupManager {
    #[must_use]
    pub fn new(database_path: PathBuf, backup_dir: PathBuf, retention: usize) -> Self {
        Self {
            database_path,
            backup_dir,
            retention: retention.max(1),
            status_cache: Mutex::new(None),
            verification: Mutex::new(None),
            #[cfg(test)]
            pair_pause: Mutex::new(None),
            #[cfg(test)]
            pair_io_pause: Mutex::new(None),
            #[cfg(test)]
            pair_cancel_after_publish: AtomicBool::new(false),
            #[cfg(test)]
            fail_restore_before_activation: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn database_path(&self) -> &Path {
        &self.database_path
    }

    #[must_use]
    pub fn backup_directory(&self) -> &Path {
        &self.backup_dir
    }

    pub(crate) fn check_recovery_reviews(&self) -> Result<(), ClawError> {
        let entries = match fs::read_dir(&self.backup_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(ClawError::Io(format!(
                    "inspect recovery reviews {}: {error}",
                    self.backup_dir.display()
                )));
            }
        };
        let database = self
            .database_path
            .to_str()
            .ok_or_else(|| ClawError::Io("database path is not UTF-8".to_string()))?;
        for entry in entries {
            let entry = entry
                .map_err(|error| ClawError::Io(format!("inspect recovery review: {error}")))?;
            let name = entry.file_name();
            if !name.to_str().is_some_and(|name| {
                name.starts_with("recovery-required-") && name.ends_with(".json")
            }) {
                continue;
            }
            let path = entry.path();
            let data = fs::read(&path).map_err(|error| {
                ClawError::Io(format!("read recovery review {}: {error}", path.display()))
            })?;
            let review: RecoveryReview = serde_json::from_slice(&data).map_err(|error| {
                ClawError::Serialization(format!(
                    "invalid recovery review {}: {error}",
                    path.display()
                ))
            })?;
            let manifest = Path::new(&review.backup_manifest_path);
            let valid = review.schema_version == 1
                && review.database_path == database
                && manifest.parent() == Some(self.backup_dir.as_path())
                && manifest
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with("state-") && name.ends_with(".manifest.json")
                    })
                && review.backup_sha256.len() == 64
                && review
                    .backup_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
                && chrono::DateTime::parse_from_rfc3339(&review.created_at).is_ok();
            if !valid
                || review.status != "reconciled"
                || !review
                    .reconciled_by
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                || !review
                    .reconciliation_note
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
            {
                return Err(ClawError::Execution(format!(
                    "recovery requires manual reconciliation: {}",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    fn write_recovery_review(
        &self,
        manifest_path: &Path,
        manifest: &BackupManifest,
    ) -> Result<(), ClawError> {
        let database = self
            .database_path
            .to_str()
            .ok_or_else(|| ClawError::Io("database path is not UTF-8".to_string()))?;
        let manifest_path = manifest_path
            .to_str()
            .ok_or_else(|| ClawError::Io("backup manifest path is not UTF-8".to_string()))?;
        let review = RecoveryReview {
            schema_version: 1,
            database_path: database.to_string(),
            backup_manifest_path: manifest_path.to_string(),
            backup_sha256: manifest.sha256.clone(),
            created_at: chrono::Utc::now().to_rfc3339(),
            status: "pending".to_string(),
            reconciled_by: None,
            reconciliation_note: None,
        };
        let id = uuid::Uuid::new_v4();
        let temporary = self.backup_dir.join(format!(".recovery-required-{id}.tmp"));
        let final_path = self.backup_dir.join(format!("recovery-required-{id}.json"));
        let bytes = serde_json::to_vec_pretty(&review)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        write_new_synced(&temporary, &bytes)?;
        fs::rename(&temporary, &final_path).map_err(|error| {
            ClawError::Io(format!(
                "publish recovery review {}: {error}",
                final_path.display()
            ))
        })?;
        #[cfg(unix)]
        File::open(&self.backup_dir)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| {
                ClawError::Io(format!(
                    "sync recovery review directory {}: {error}",
                    self.backup_dir.display()
                ))
            })?;
        Ok(())
    }

    pub(crate) fn has_recovery_evidence(&self) -> Result<bool, ClawError> {
        if !self.manifest_paths()?.is_empty() {
            return Ok(true);
        }
        match fs::read_dir(&self.backup_dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry
                        .map_err(|error| ClawError::Io(format!("inspect backup entry: {error}")))?;
                    let name = entry.file_name();
                    if name.to_str().is_some_and(|name| {
                        (name.starts_with("state-") && name.ends_with(".sqlite3"))
                            || (name.starts_with(".state-") && name.ends_with(".tmp"))
                    }) {
                        return Ok(true);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ClawError::Io(format!(
                    "inspect backup directory {}: {error}",
                    self.backup_dir.display()
                )));
            }
        }
        let parent = self.database_path.parent().ok_or_else(|| {
            ClawError::Io("state database must have a parent directory".to_string())
        })?;
        let entries = fs::read_dir(parent).map_err(|error| {
            ClawError::Io(format!(
                "inspect recovery directory {}: {error}",
                parent.display()
            ))
        })?;
        for entry in entries {
            let entry =
                entry.map_err(|error| ClawError::Io(format!("inspect recovery entry: {error}")))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(id) = name
                .strip_prefix("state-corrupt-")
                .and_then(|name| name.strip_suffix(".sqlite3"))
            else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            let temporary = parent.join(format!(".state-restore-{id}.tmp"));
            match temporary.metadata() {
                Ok(metadata) if metadata.is_file() => return Ok(true),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(ClawError::Io(format!(
                        "inspect restore temporary file {}: {error}",
                        temporary.display()
                    )));
                }
            }
        }
        Ok(false)
    }

    /// Verify immutable backup files incrementally while the caller's
    /// maintenance and operation locks remain held by the blocking worker.
    pub(crate) async fn verify_recovery_snapshots_bounded(
        self: &Arc<Self>,
        max_bytes: usize,
        maintenance: Arc<crate::file_lock::MaintenanceGuard>,
        operation: Arc<File>,
    ) -> Result<(Option<Vec<PathBuf>>, usize), ClawError> {
        let manager = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _maintenance = maintenance;
            let _operation = operation;
            manager.verify_recovery_snapshots_step(max_bytes)
        })
        .await
        .map_err(|error| ClawError::Io(format!("backup verification worker failed: {error}")))?
    }

    fn verify_recovery_snapshots_step(
        &self,
        max_bytes: usize,
    ) -> Result<(Option<Vec<PathBuf>>, usize), ClawError> {
        let (files, mut used) = self.inspect_backup_stamps(max_bytes)?;
        let mut state = self.verification.lock().map_err(|_| {
            ClawError::Execution("backup verification lock is poisoned".to_string())
        })?;
        if state.as_ref().is_none_or(|state| state.files != files) {
            let mut handles = Vec::with_capacity(files.len());
            for stamp in &files {
                let file = File::open(&stamp.database).map_err(|error| {
                    ClawError::Io(format!("open backup {}: {error}", stamp.database.display()))
                })?;
                if !backup_handle_matches(&file, stamp)? {
                    return Err(ClawError::Execution(
                        "backup changed while verification started".to_string(),
                    ));
                }
                handles.push(file);
            }
            *state = Some(BackupVerification {
                files,
                handles,
                index: 0,
                offset: 0,
                hasher: Sha256::new(),
            });
        }
        let Some(state) = state.as_mut() else {
            return Err(ClawError::Execution(
                "backup verification state is missing".to_string(),
            ));
        };
        let mut buffer = [0_u8; 64 * 1024];
        while state.index < state.files.len() {
            let stamp = &state.files[state.index];
            let handle = &mut state.handles[state.index];
            if !backup_handle_matches(handle, stamp)? {
                return Err(ClawError::Execution(
                    "backup changed during verification".to_string(),
                ));
            }
            if state.offset < stamp.database_size {
                let remaining = max_bytes.saturating_sub(used);
                if remaining == 0 {
                    return Ok((None, used));
                }
                let file_remaining =
                    usize::try_from(stamp.database_size - state.offset).unwrap_or(usize::MAX);
                let chunk = remaining.min(buffer.len()).min(file_remaining);
                handle
                    .seek(SeekFrom::Start(state.offset))
                    .map_err(|error| ClawError::Io(format!("seek backup: {error}")))?;
                let read = handle
                    .read(&mut buffer[..chunk])
                    .map_err(|error| ClawError::Io(format!("read backup: {error}")))?;
                if read == 0 {
                    return Err(ClawError::Serialization(
                        "backup ended during verification".to_string(),
                    ));
                }
                state.hasher.update(&buffer[..read]);
                state.offset += u64::try_from(read).unwrap_or(u64::MAX);
                used += read;
            }
            if state.offset == stamp.database_size {
                let actual = format!("{:x}", state.hasher.clone().finalize());
                if actual != stamp.expected_sha256 || !backup_handle_matches(handle, stamp)? {
                    return Err(ClawError::Serialization(format!(
                        "backup {} cannot be verified",
                        stamp.database.display()
                    )));
                }
                state.index += 1;
                state.offset = 0;
                state.hasher = Sha256::new();
            }
        }
        Ok((
            Some(
                state
                    .files
                    .iter()
                    .map(|file| file.database.clone())
                    .collect(),
            ),
            used,
        ))
    }

    fn inspect_backup_stamps(
        &self,
        max_bytes: usize,
    ) -> Result<(Vec<BackupStamp>, usize), ClawError> {
        let mut paths = Vec::new();
        match fs::read_dir(&self.backup_dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry =
                        entry.map_err(|error| ClawError::Io(format!("list backup: {error}")))?;
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.ends_with(".manifest.json"))
                    {
                        if paths.len() == 16 {
                            return Err(ClawError::ResourceLimit(
                                "too many backup manifests for bounded verification".to_string(),
                            ));
                        }
                        paths.push(entry.path());
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), 0));
            }
            Err(error) => return Err(ClawError::Io(format!("list backups: {error}"))),
        }
        paths.sort();
        let mut files = Vec::with_capacity(paths.len());
        let mut used = 0_usize;
        for manifest_path in paths {
            let metadata = fs::symlink_metadata(&manifest_path)
                .map_err(|error| ClawError::Io(format!("inspect backup manifest: {error}")))?;
            let length = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
            if !metadata.is_file() || length > 256 * 1024 || length > max_bytes.saturating_sub(used)
            {
                return Err(ClawError::ResourceLimit(
                    "backup manifests exceed the verification batch limit".to_string(),
                ));
            }
            let modified = metadata
                .modified()
                .map_err(|error| ClawError::Io(format!("inspect backup manifest time: {error}")))?;
            let file = File::open(&manifest_path)
                .map_err(|error| ClawError::Io(format!("open backup manifest: {error}")))?;
            let mut bytes = Vec::with_capacity(length);
            file.take(u64::try_from(length).unwrap_or(u64::MAX))
                .read_to_end(&mut bytes)
                .map_err(|error| ClawError::Io(format!("read backup manifest: {error}")))?;
            used += bytes.len();
            let after = fs::symlink_metadata(&manifest_path)
                .map_err(|error| ClawError::Io(format!("reinspect backup manifest: {error}")))?;
            if bytes.len() != length
                || after.len() != metadata.len()
                || after.modified().ok() != Some(modified)
            {
                return Err(ClawError::Execution(
                    "backup manifest changed during verification".to_string(),
                ));
            }
            let manifest: BackupManifest = serde_json::from_slice(&bytes)
                .map_err(|error| ClawError::Serialization(error.to_string()))?;
            let database = self.manifest_database_path(&manifest).ok_or_else(|| {
                ClawError::Serialization("invalid backup database path".to_string())
            })?;
            let database_metadata = fs::symlink_metadata(&database)
                .map_err(|error| ClawError::Io(format!("inspect backup database: {error}")))?;
            if !database_metadata.is_file()
                || manifest.version != BACKUP_MANIFEST_VERSION
                || database_metadata.len() != manifest.size_bytes
                || manifest.sha256.len() != 64
                || !manifest.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(ClawError::Serialization(format!(
                    "backup {} cannot be verified",
                    database.display()
                )));
            }
            #[cfg(unix)]
            use std::os::unix::fs::MetadataExt;
            files.push(BackupStamp {
                manifest: manifest_path,
                manifest_size: metadata.len(),
                manifest_modified: Some(modified),
                database,
                database_size: database_metadata.len(),
                database_modified: Some(
                    database_metadata
                        .modified()
                        .map_err(|error| ClawError::Io(format!("inspect backup time: {error}")))?,
                ),
                database_created: database_metadata.created().ok(),
                expected_sha256: manifest.sha256,
                #[cfg(unix)]
                database_device: database_metadata.dev(),
                #[cfg(unix)]
                database_inode: database_metadata.ino(),
            });
        }
        Ok((files, used))
    }

    pub(crate) async fn open_verified_recovery_snapshots(
        &self,
        databases: &[PathBuf],
    ) -> Result<Vec<SqliteConnection>, ClawError> {
        let mut snapshots = Vec::new();
        for database in databases {
            let options = SqliteConnectOptions::new()
                .filename(database)
                .read_only(true);
            let connection = SqliteConnection::connect_with(&options)
                .await
                .map_err(|error| {
                    ClawError::Database(format!("open backup {}: {error}", database.display()))
                })?;
            snapshots.push(connection);
        }
        Ok(snapshots)
    }

    pub(crate) async fn snapshots_protect_request(
        snapshots: &mut [SqliteConnection],
        owner: &GraphOwner,
        budget: &mut crate::checkpoint::CollectionBudget,
    ) -> Result<bool, ClawError> {
        for snapshot in snapshots {
            let has_requests: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'runtime_requests'")
                .fetch_one(&mut *snapshot).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if has_requests.0 == 0 {
                continue;
            }
            let lengths: Option<(i64, i64)> = sqlx::query_as("SELECT length(CAST(lifecycle_state AS BLOB)), length(CAST(run_id AS BLOB)) FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ?")
                .bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&owner.trace_id)
                .fetch_optional(&mut *snapshot).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((state_length, run_length)) = lengths else {
                continue;
            };
            if !(0..=262_144).contains(&state_length)
                || !(0..=262_144).contains(&run_length)
                || !budget
                    .consume_bytes(usize::try_from(state_length + run_length).unwrap_or(usize::MAX))
            {
                tracing::warn!(request_id = %owner.request_id, "retaining request with oversized or deferred backup fields");
                return Ok(true);
            }
            let row: Option<(String, i64, i64, String)> = sqlx::query_as(
                "SELECT lifecycle_state, ack_required, recovery_action IS NOT NULL, run_id FROM runtime_requests WHERE namespace = ? AND thread_id = ? AND request_id = ? AND trace_id = ?",
            ).bind(&owner.namespace).bind(&owner.thread_id).bind(&owner.request_id).bind(&owner.trace_id)
                .fetch_optional(&mut *snapshot).await.map_err(|error| ClawError::Database(error.to_string()))?;
            let Some((state, ack_required, recovery_action, run_id)) = row else {
                continue;
            };
            if state != "completed" || ack_required != 0 || recovery_action != 0 {
                return Ok(true);
            }
            let has_ecc: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'ecc_cycles'",
            )
            .fetch_one(&mut *snapshot)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            if has_ecc.0 != 0 {
                let (protected,): (i64,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM ecc_cycles WHERE namespace = ? AND run_id = ? AND (review_status IS NULL OR review_status NOT IN ('approved', 'rejected', 'not_required') OR stage IS NULL OR stage NOT IN ('observed', 'corrected', 'verified', 'closed')))")
                    .bind(&owner.namespace).bind(run_id).fetch_one(&mut *snapshot).await
                    .map_err(|error| ClawError::Database(error.to_string()))?;
                if protected != 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    #[cfg(test)]
    pub(crate) async fn verify_memory_restore_layout(
        &self,
        graph_database: &str,
    ) -> Result<(), ClawError> {
        let Some((_, _, database)) = self.latest_valid()? else {
            return Ok(());
        };
        self.verify_memory_restore_layout_at(&database, graph_database, None)
            .await
    }

    async fn verify_memory_restore_layout_at(
        &self,
        database: &Path,
        graph_database: &str,
        guard: Option<Arc<SnapshotLifetime>>,
    ) -> Result<(), ClawError> {
        let backup_path = self.backup_dir.to_str().ok_or_else(|| {
            ClawError::Io("memory backup directory path is not UTF-8".to_string())
        })?;
        let mut options = SqliteConnectOptions::new()
            .filename(database)
            .read_only(true);
        if let Some(guard) = guard {
            options = claw_memory::sqlite::with_sqlite_lifetime_guard(
                options,
                "__claw_snapshot_lifetime",
                guard,
            );
        }
        let mut connection = SqliteConnection::connect_with(&options)
            .await
            .map_err(|error| {
                ClawError::Database(format!(
                    "open restore backup {}: {error}",
                    database.display()
                ))
            })?;
        let (has_layout,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'runtime_storage_layout'")
            .fetch_one(&mut connection).await.map_err(|error| ClawError::Database(error.to_string()))?;
        if has_layout != 0 {
            let layout: Option<(String, String)> = sqlx::query_as(
                "SELECT graph_database, memory_backups FROM runtime_storage_layout WHERE id = 1",
            )
            .fetch_optional(&mut connection)
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
            if layout
                .as_ref()
                .is_some_and(|(graph, backups)| graph != graph_database || backups != backup_path)
            {
                return Err(ClawError::Config(
                    "memory backup belongs to another graph database or backup directory"
                        .to_string(),
                ));
            }
        }
        let (has_progress,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_requests') WHERE name = 'graph_gc'",
        )
        .fetch_one(&mut connection)
        .await
        .map_err(|error| ClawError::Database(error.to_string()))?;
        if has_progress != 0 {
            let (conflicts,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM runtime_requests WHERE graph_gc IS NOT NULL AND CASE WHEN json_valid(graph_gc) THEN COALESCE(json_extract(graph_gc, '$.store_id'), '') != ? ELSE 1 END")
                .bind(graph_database).fetch_one(&mut connection).await.map_err(|error| ClawError::Database(error.to_string()))?;
            if conflicts != 0 {
                return Err(ClawError::Config(
                    "memory backup contains requests owned by another graph database".to_string(),
                ));
            }
        }
        connection
            .close()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        Ok(())
    }

    /// Return a lightweight, checksum-backed recovery projection.
    pub fn status(&self) -> Result<BackupStatus, ClawError> {
        if let Ok(cache) = self.status_cache.lock()
            && let Some((checked_at, status)) = cache.as_ref()
            && checked_at.elapsed() < Duration::from_secs(30)
        {
            return Ok(status.clone());
        }
        let manifests = self.manifest_paths()?;
        let latest = self.latest_valid()?;
        let status = BackupStatus {
            database_path: self.database_path.display().to_string(),
            backup_directory: self.backup_dir.display().to_string(),
            retention: self.retention,
            available_manifests: manifests.len(),
            latest_created_at: latest
                .as_ref()
                .map(|(_, manifest, _)| manifest.created_at.clone()),
            latest_sha256: latest
                .as_ref()
                .map(|(_, manifest, _)| manifest.sha256.clone()),
            latest_verified: latest.is_some(),
        };
        if let Ok(mut cache) = self.status_cache.lock() {
            *cache = Some((Instant::now(), status.clone()));
        }
        Ok(status)
    }

    pub async fn create(
        &self,
        source: &dyn ConsistentSqliteSource,
    ) -> Result<BackupReport, ClawError> {
        fs::create_dir_all(&self.backup_dir)
            .map_err(|error| ClawError::Io(format!("create backup directory: {error}")))?;
        let id = backup_id();
        let database_name = format!("state-{id}.sqlite3");
        let manifest_name = format!("state-{id}.manifest.json");
        let final_database = self.backup_dir.join(&database_name);
        let final_manifest = self.backup_dir.join(manifest_name);
        let temporary_database = self.backup_dir.join(format!(".{database_name}.tmp"));
        let temporary_manifest = self.backup_dir.join(format!(".state-{id}.manifest.tmp"));

        source.consistent_copy(&temporary_database).await?;
        let size_bytes = temporary_database
            .metadata()
            .map_err(|error| ClawError::Io(format!("inspect backup: {error}")))?
            .len();
        let sha256 = hash_file(&temporary_database)?;
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            created_at: chrono::Utc::now().to_rfc3339(),
            database_file: database_name,
            size_bytes,
            sha256: sha256.clone(),
            pair_manifest: None,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        write_new_synced(&temporary_manifest, &manifest_bytes)?;

        if let Err(error) = fs::rename(&temporary_database, &final_database) {
            let _ = fs::remove_file(&temporary_database);
            let _ = fs::remove_file(&temporary_manifest);
            return Err(ClawError::Io(format!("publish state backup: {error}")));
        }
        if let Err(error) = fs::rename(&temporary_manifest, &final_manifest) {
            let _ = fs::remove_file(&final_database);
            let _ = fs::remove_file(&temporary_manifest);
            return Err(ClawError::Io(format!("publish backup manifest: {error}")));
        }

        if let Ok(mut cache) = self.status_cache.lock() {
            *cache = None;
        }
        Ok(BackupReport {
            database: final_database,
            manifest: final_manifest,
            size_bytes,
            sha256,
        })
    }

    /// Publish two snapshots only after both databases were held stable.
    /// A busy maintenance or graph lock defers the snapshot without waiting.
    pub(crate) async fn create_pair(
        memory: Arc<Self>,
        graph: Arc<Self>,
        limits: claw_api::budget::StorageLimits,
        limiter: Arc<dyn StorageLimiter>,
    ) -> Result<Option<PairedBackupReport>, ClawError> {
        let received = Instant::now();
        let deadline = received
            .checked_add(Duration::from_millis(limits.backup_deadline_ms))
            .ok_or_else(|| ClawError::Config("paired backup deadline overflow".to_string()))?;
        let cancel = Arc::new(AtomicBool::new(false));
        let budget =
            crate::sqlite_backup::IoBudget::new(received, deadline, Arc::clone(&cancel), limits)?;
        #[cfg(test)]
        {
            let pause = memory
                .pair_io_pause
                .lock()
                .map_err(|_| ClawError::Execution("backup test IO pause poisoned".to_string()))?
                .clone();
            if let Some(pause) = pause {
                budget.set_test_io_pause(pause)?;
            }
        }
        let mut cancel_on_drop = CancelBackupOnDrop {
            cancel,
            complete: false,
        };
        let published = Arc::new(AtomicBool::new(false));
        let result = tokio::spawn(async move {
            let bytes = limits
                .memory_db_bytes
                .checked_add(limits.graph_db_bytes)
                .and_then(|size| size.checked_add(3 * 256 * 1024))
                .ok_or_else(|| {
                    ClawError::ResourceLimit("backup reservation overflow".to_string())
                })?;
            let mut reservation = limiter
                .reserve(&[StorageDemand {
                    class: StorageClass::BackupsAndTemporary,
                    bytes,
                }])
                .await?;
            let settlement_budget = Arc::clone(&budget);
            let result = Self::create_pair_inner(
                memory,
                graph,
                limits,
                limiter,
                budget,
                Arc::clone(&published),
            )
            .await;
            let finished = if settlement_budget.has_unclosed_connection() {
                Err(ClawError::Execution(if published.load(Ordering::Acquire) {
                    "paired backup was published but a SQLite connection remains open; reservation retained".to_string()
                } else {
                    "paired backup SQLite connection remains open; reservation retained".to_string()
                }))
            } else if result.is_ok() || published.load(Ordering::Acquire) {
                claw_api::storage_budget::commit_storage_reservation(reservation.as_mut()).await
            } else {
                reservation.release().await
            };
            let result = match (result, finished) {
                (Ok(value), Ok(())) => Ok(value),
                (Err(error), Ok(())) => Err(error),
                (Ok(_), Err(error)) => Err(error),
                (Err(error), Err(release)) => Err(ClawError::Execution(format!(
                    "{error}; backup reservation remains: {release}"
                ))),
            };
            if published.load(Ordering::Acquire) {
                result
                    .and_then(|value| settlement_budget.check().map(|()| value))
                    .map_err(|error| ClawError::Execution(format!(
                        "paired backup was published but completion failed: {error}; inspect the published pair before retrying"
                    )))
            } else {
                result
            }
        })
        .await
        .map_err(|error| ClawError::Io(format!("paired backup task failed: {error}")));
        cancel_on_drop.complete = true;
        result?
    }

    async fn create_pair_inner(
        memory: Arc<Self>,
        graph: Arc<Self>,
        limits: claw_api::budget::StorageLimits,
        limiter: Arc<dyn StorageLimiter>,
        budget: Arc<crate::sqlite_backup::IoBudget>,
        published: Arc<AtomicBool>,
    ) -> Result<Option<PairedBackupReport>, ClawError> {
        limits.validate().map_err(ClawError::Config)?;
        budget.check()?;
        let maintenance = crate::file_lock::MaintenanceGate::for_database(&graph.database_path)?;
        let maintenance = maintenance.try_start().await?;
        budget.check()?;
        let Some(maintenance) = maintenance else {
            return Ok(None);
        };
        let execution = crate::file_lock::FileLock::for_database(
            &graph.database_path,
            crate::file_lock::LockKind::Execution,
        )?
        .try_exclusive()
        .await?;
        budget.check()?;
        let Some(execution) = execution else {
            return Ok(None);
        };
        let operation = crate::file_lock::FileLock::for_database(
            &graph.database_path,
            crate::file_lock::LockKind::Operations,
        )?;
        let operation = operation.try_exclusive().await?;
        budget.check()?;
        let Some(operation) = operation else {
            return Ok(None);
        };
        let lifetime = Arc::new(BackupLifetime {
            _maintenance: maintenance,
            _operation: operation,
            _execution: execution,
            _limiter: limiter,
        });
        budget.retain_lifetime(Arc::clone(&lifetime) as Arc<dyn Send + Sync>)?;
        #[cfg(test)]
        let pause = memory
            .pair_pause
            .lock()
            .map_err(|_| ClawError::Execution("backup test pause poisoned".to_string()))?
            .clone();
        let runtime = tokio::runtime::Handle::current();
        #[cfg(test)]
        let pause_runtime = runtime.clone();
        let worker_memory = Arc::clone(&memory);
        let worker_graph = Arc::clone(&graph);
        let publication_state = Arc::clone(&published);
        let pair = tokio::task::spawn_blocking(move || {
            // The real worker owns these until its SQLite and file IO return.
            let _guards = lifetime;
            budget.check()?;
            fs::create_dir_all(&worker_memory.backup_dir)
                .map_err(|error| ClawError::Io(format!("create memory backup directory: {error}")))?;
            budget.check()?;
            fs::create_dir_all(&worker_graph.backup_dir)
                .map_err(|error| ClawError::Io(format!("create graph backup directory: {error}")))?;
            budget.check()?;
            let memory_dir = fs::canonicalize(&worker_memory.backup_dir)
                .map_err(|error| ClawError::Io(format!("resolve memory backup directory: {error}")))?;
            budget.check()?;
            let graph_dir = fs::canonicalize(&worker_graph.backup_dir)
                .map_err(|error| ClawError::Io(format!("resolve graph backup directory: {error}")))?;
            if memory_dir == graph_dir {
                return Err(ClawError::Config("paired backup directories must be distinct".to_string()));
            }
            budget.check()?;
            let memory_database = canonical_database_path(&worker_memory.database_path)?;
            budget.check()?;
            let graph_database = canonical_database_path(&worker_graph.database_path)?;
            if memory_database == graph_database {
                return Err(ClawError::Config("paired backup databases must be distinct".to_string()));
            }
            let used = directory_bytes(&memory_dir, &budget)?
                .checked_add(directory_bytes(&graph_dir, &budget)?)
                .ok_or_else(|| ClawError::ResourceLimit("paired backup usage overflow".to_string()))?;
            let worst_case = limits.memory_db_bytes.checked_add(limits.graph_db_bytes)
                .ok_or_else(|| ClawError::ResourceLimit("backup reservation overflow".to_string()))?;
            if used.checked_add(worst_case).is_none_or(|total| total > limits.backup_temp_bytes) {
                return Err(ClawError::ResourceLimit("paired backup and temporary files have insufficient reserved space".to_string()));
            }
            let id = next_pair_id(&graph_dir, &budget)?;
            let filename = format!("state-{id}.sqlite3");
            let memory_temp = memory_dir.join(format!(".{filename}.tmp"));
            let graph_temp = graph_dir.join(format!(".{filename}.tmp"));
            #[cfg(test)]
            let pause_budget = Arc::clone(&budget);
            let result = crate::sqlite_backup::with_pair(
                &memory_database, &graph_database, &memory_temp, &graph_temp, &memory_dir, &budget,
                move || {
                    #[cfg(test)]
                    if let Some(pause) = pause {
                        pause.reached.notify_one();
                        pause_runtime.block_on(async {
                            loop {
                                pause_budget.check()?;
                                if tokio::time::timeout(Duration::from_millis(20), pause.release.notified()).await.is_ok() {
                                    return Ok::<(), ClawError>(());
                                }
                            }
                        })?;
                    }
                    Ok(())
                },
                |budget| publish_pair(
                    &id, &memory_database, &graph_database, &memory_dir, &graph_dir,
                    &memory_temp, &graph_temp, limits, budget, &published, &runtime,
                    #[cfg(test)]
                    worker_memory.pair_cancel_after_publish.load(Ordering::Acquire),
                ),
            );
            if result.is_err() {
                tracing::warn!(memory_temp = %memory_temp.display(), graph_temp = %graph_temp.display(), "failed paired backup may have retained current-generation temporary files");
            }
            result
        }).await.map_err(|error| ClawError::Io(format!("paired backup worker failed: {error}"))).and_then(|result| result);
        if pair.is_ok() || publication_state.load(Ordering::Acquire) {
            for manager in [&memory, &graph] {
                if let Ok(mut cache) = manager.status_cache.lock() {
                    *cache = None;
                }
            }
        }
        pair
    }
    /// Restore both databases from one published pair. Both pools must already
    /// be closed. Durable reconciliation markers are written before replacing
    /// either database; callers must refuse execution until they are resolved.
    #[cfg(test)]
    pub(crate) async fn restore_latest_pair(
        memory: Arc<Self>,
        graph: Arc<Self>,
        limiter: Arc<dyn StorageLimiter>,
    ) -> Result<Option<PairedRestoreReport>, ClawError> {
        tokio::spawn(
            async move { Self::restore_latest_pair_inner(memory, graph, limiter, false).await },
        )
        .await
        .map_err(|error| ClawError::Io(format!("paired restore task failed: {error}")))?
    }

    /// Restore only if at least one live database remains missing or damaged
    /// after both lifecycle locks and the operation lock have been acquired.
    pub(crate) async fn restore_damaged_pair(
        memory: Arc<Self>,
        graph: Arc<Self>,
        limiter: Arc<dyn StorageLimiter>,
    ) -> Result<Option<PairedRestoreReport>, ClawError> {
        tokio::spawn(
            async move { Self::restore_latest_pair_inner(memory, graph, limiter, true).await },
        )
        .await
        .map_err(|error| ClawError::Io(format!("paired restore task failed: {error}")))?
    }

    async fn restore_latest_pair_inner(
        memory: Arc<Self>,
        graph: Arc<Self>,
        limiter: Arc<dyn StorageLimiter>,
        only_if_damaged: bool,
    ) -> Result<Option<PairedRestoreReport>, ClawError> {
        let memory_lifecycle = crate::file_lock::FileLock::for_database(
            &memory.database_path,
            crate::file_lock::LockKind::Lifecycle,
        )?;
        let graph_lifecycle = crate::file_lock::FileLock::for_database(
            &graph.database_path,
            crate::file_lock::LockKind::Lifecycle,
        )?;
        let memory_guard = Arc::new(
            memory_lifecycle
                .try_exclusive()
                .await?
                .ok_or_else(backup_busy)?,
        );
        let graph_guard = Arc::new(
            graph_lifecycle
                .try_exclusive()
                .await?
                .ok_or_else(backup_busy)?,
        );
        let maintenance = crate::file_lock::MaintenanceGate::for_database(&graph.database_path)?
            .try_start()
            .await?
            .ok_or_else(backup_busy)?;
        let operation = Arc::new(
            crate::file_lock::FileLock::for_database(
                &graph.database_path,
                crate::file_lock::LockKind::Operations,
            )?
            .try_exclusive()
            .await?
            .ok_or_else(backup_busy)?,
        );
        let lifetime = Arc::new(SnapshotLifetime {
            _limiter: Arc::clone(&limiter),
            _maintenance: Arc::clone(&maintenance),
            _operation: Arc::clone(&operation),
            _memory_lifecycle: Some(Arc::clone(&memory_guard)),
            _graph_lifecycle: Some(Arc::clone(&graph_guard)),
        });
        memory.check_recovery_reviews()?;
        graph.check_recovery_reviews()?;
        if only_if_damaged
            && quick_check_live(&memory.database_path, Arc::clone(&lifetime)).await
            && quick_check_live(&graph.database_path, Arc::clone(&lifetime)).await
        {
            return Err(ClawError::Busy {
                scope: "database_changed_before_restore".to_string(),
                limit: 1,
                active: 1,
            });
        }
        let memory_for_selection = Arc::clone(&memory);
        let graph_for_selection = Arc::clone(&graph);
        let memory_selection_guard = Arc::clone(&memory_guard);
        let graph_selection_guard = Arc::clone(&graph_guard);
        let maintenance_selection_guard = Arc::clone(&maintenance);
        let operation_selection_guard = Arc::clone(&operation);
        let selected = tokio::task::spawn_blocking(move || {
            let _guards = (
                memory_selection_guard,
                graph_selection_guard,
                maintenance_selection_guard,
                operation_selection_guard,
            );
            select_latest_pair(&memory_for_selection, &graph_for_selection)
        })
        .await
        .map_err(|error| ClawError::Io(format!("select paired backup task failed: {error}")))??;
        let Some(selected) = selected else {
            return Ok(None);
        };
        for database in [&selected.memory_database, &selected.graph_database] {
            let mut connection =
                open_snapshot_connection_guarded(database, true, Arc::clone(&lifetime)).await?;
            let (integrity,): (String,) = sqlx::query_as("PRAGMA quick_check")
                .fetch_one(&mut connection)
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            connection
                .close()
                .await
                .map_err(|error| ClawError::Database(error.to_string()))?;
            if integrity != "ok" {
                return Err(ClawError::Serialization(
                    "paired backup failed SQLite integrity check".to_string(),
                ));
            }
        }
        let mut media_connection =
            open_snapshot_connection_guarded(&selected.graph_database, true, Arc::clone(&lifetime))
                .await?;
        let media_inventory = crate::media::file_inventory(&mut media_connection).await;
        media_connection
            .close()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        if media_inventory? != selected.media {
            return Err(ClawError::Serialization(
                "graph snapshot and media manifest differ".into(),
            ));
        }
        let graph_identity = canonical_database_path(&graph.database_path)?;
        let graph_identity = graph_identity
            .to_str()
            .ok_or_else(|| ClawError::Io("graph database path is not UTF-8".to_string()))?;
        memory
            .verify_memory_restore_layout_at(
                &selected.memory_database,
                graph_identity,
                Some(Arc::clone(&lifetime)),
            )
            .await?;
        let restore_bytes = selected
            .memory_manifest
            .size_bytes
            .checked_add(selected.graph_manifest.size_bytes)
            .and_then(|size| size.checked_add(2 * 256 * 1024))
            .ok_or_else(|| ClawError::ResourceLimit("restore reservation overflow".to_string()))?;
        let media_bytes = selected
            .media
            .iter()
            .try_fold(0_u64, |sum, reference| sum.checked_add(reference.length))
            .ok_or_else(|| ClawError::ResourceLimit("restore media length overflow".into()))?;
        let mut demands = vec![StorageDemand {
            class: StorageClass::BackupsAndTemporary,
            bytes: restore_bytes,
        }];
        if media_bytes != 0 {
            demands.push(StorageDemand {
                class: StorageClass::MediaFiles,
                bytes: media_bytes,
            });
        }
        let mut reservation = limiter.reserve(&demands).await?;
        let report =
            tokio::task::spawn_blocking(move || -> Result<PairedRestoreReport, ClawError> {
                let _guards = (memory_guard, graph_guard, maintenance, operation);
                memory.write_recovery_review(
                    &selected.memory_manifest_path,
                    &selected.memory_manifest,
                )?;
                graph.write_recovery_review(
                    &selected.graph_manifest_path,
                    &selected.graph_manifest,
                )?;
                restore_media_files(&graph.database_path, &selected)?;
                let memory_report = memory
                    .restore_selected(&selected.memory_manifest, &selected.memory_database)?;
                let graph_report =
                    graph.restore_selected(&selected.graph_manifest, &selected.graph_database)?;
                Ok(PairedRestoreReport {
                    memory: memory_report,
                    graph: graph_report,
                    manifest: selected.pair_manifest_path,
                })
            })
            .await
            .map_err(|error| ClawError::Io(format!("paired restore worker failed: {error}")))
            .and_then(|result| result);
        // A failed restore may already have published media or quarantined database files.
        let finished =
            claw_api::storage_budget::commit_storage_reservation(reservation.as_mut()).await;
        match (report, finished) {
            (Ok(report), Ok(())) => Ok(Some(report)),
            (Err(error), Ok(())) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Err(error), Err(release)) => Err(ClawError::Execution(format!(
                "{error}; restore reservation remains: {release}"
            ))),
        }
    }

    /// Restore the newest valid snapshot. Invalid or partial snapshots are
    /// skipped; the damaged live database is quarantined rather than deleted.
    #[cfg(test)]
    pub fn restore_latest(&self) -> Result<Option<RestoreReport>, ClawError> {
        self.check_recovery_reviews()?;
        let Some((manifest_path, manifest, backup_path)) = self.latest_valid()? else {
            return Ok(None);
        };
        self.write_recovery_review(&manifest_path, &manifest)?;
        self.restore_selected(&manifest, &backup_path).map(Some)
    }

    fn restore_selected(
        &self,
        manifest: &BackupManifest,
        backup_path: &Path,
    ) -> Result<RestoreReport, ClawError> {
        let parent = self.database_path.parent().ok_or_else(|| {
            ClawError::Io("state database must have a parent directory".to_string())
        })?;
        fs::create_dir_all(parent)
            .map_err(|error| ClawError::Io(format!("create state directory: {error}")))?;
        let id = backup_id();
        let restore_temp = parent.join(format!(".state-restore-{id}.tmp"));
        copy_synced(backup_path, &restore_temp)?;
        if hash_file(&restore_temp)? != manifest.sha256 {
            let _ = fs::remove_file(&restore_temp);
            return Err(ClawError::Serialization(
                "restored backup failed checksum verification".to_string(),
            ));
        }

        let quarantined_database = if self.database_path.exists() {
            let quarantine = parent.join(format!("state-corrupt-{id}.sqlite3"));
            rename_with_retry(&self.database_path, &quarantine)
                .map_err(|error| ClawError::Io(format!("quarantine state database: {error}")))?;
            Some(quarantine)
        } else {
            None
        };

        // Old WAL, SHM and rollback-journal files belong to the quarantined
        // database. Move them out before publishing the restored image so
        // SQLite cannot replay an incompatible journal against the snapshot.
        let mut quarantined_sidecars = Vec::new();
        for suffix in ["wal", "shm", "journal"] {
            match self.quarantine_sidecar(suffix, &id) {
                Ok(Some(paths)) => quarantined_sidecars.push(paths),
                Ok(None) => {}
                Err(error) => {
                    restore_sidecars(&quarantined_sidecars);
                    if let Some(quarantine) = &quarantined_database {
                        let _ = rename_with_retry(quarantine, &self.database_path);
                    }
                    let _ = fs::remove_file(&restore_temp);
                    return Err(error);
                }
            }
        }

        let activate = || {
            #[cfg(test)]
            if self.fail_restore_before_activation.load(Ordering::Acquire) {
                return Err(std::io::Error::other("injected restore activation failure"));
            }
            rename_with_retry(&restore_temp, &self.database_path)
        };
        if let Err(error) = activate() {
            if let Some(quarantine) = &quarantined_database {
                let _ = rename_with_retry(quarantine, &self.database_path);
            }
            restore_sidecars(&quarantined_sidecars);
            let _ = fs::remove_file(&restore_temp);
            return Err(ClawError::Io(format!(
                "activate restored database: {error}"
            )));
        }
        Ok(RestoreReport {
            restored_from: backup_path.to_path_buf(),
            quarantined_database,
        })
    }

    fn latest_valid(&self) -> Result<Option<(PathBuf, BackupManifest, PathBuf)>, ClawError> {
        let mut manifests = self.manifest_paths()?;
        manifests.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
        for manifest_path in manifests {
            let Ok(bytes) = fs::read(&manifest_path) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<BackupManifest>(&bytes) else {
                continue;
            };
            if manifest.version != BACKUP_MANIFEST_VERSION {
                continue;
            }
            if let Some(pair_path) = &manifest.pair_manifest {
                let Ok(pair) = read_backup_json::<PairedBackupManifest>(pair_path) else {
                    continue;
                };
                let member_matches = (pair.memory_manifest == manifest_path
                    && pair.memory_sha256 == manifest.sha256)
                    || (pair.graph_manifest == manifest_path
                        && pair.graph_sha256 == manifest.sha256);
                if !matches!(pair.schema_version, 1 | 2) || !member_matches {
                    continue;
                }
                if pair.id.len() > 128
                    || pair.id.is_empty()
                    || !pair
                        .id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    continue;
                }
                let Some(directory) = pair_path.parent() else {
                    continue;
                };
                if verify_snapshot_media(
                    &directory.join(format!("state-{}.media", pair.id)),
                    &pair.media,
                )
                .is_err()
                {
                    continue;
                }
            }
            let Some(database) = self.manifest_database_path(&manifest) else {
                continue;
            };
            let Ok(metadata) = database.metadata() else {
                continue;
            };
            if metadata.len() != manifest.size_bytes {
                continue;
            }
            if hash_file(&database).ok().as_deref() != Some(manifest.sha256.as_str()) {
                continue;
            }
            return Ok(Some((manifest_path, manifest, database)));
        }
        Ok(None)
    }

    fn manifest_paths(&self) -> Result<Vec<PathBuf>, ClawError> {
        match fs::read_dir(&self.backup_dir) {
            Ok(entries) => Ok(entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".manifest.json"))
                })
                .collect()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(ClawError::Io(format!("list backups: {error}"))),
        }
    }

    #[cfg(test)]
    fn enforce_retention(&self) -> Result<(), ClawError> {
        let mut manifests = fs::read_dir(&self.backup_dir)
            .map_err(|error| ClawError::Io(format!("list backups: {error}")))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".manifest.json"))
            })
            .collect::<Vec<_>>();
        manifests.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
        for manifest_path in manifests.into_iter().skip(self.retention) {
            let database = fs::read(&manifest_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<BackupManifest>(&bytes).ok())
                .filter(|manifest| manifest.pair_manifest.is_none())
                .and_then(|manifest| self.manifest_database_path(&manifest));
            if let Some(database) = database {
                let _ = fs::remove_file(database);
                let _ = fs::remove_file(manifest_path);
            }
        }
        Ok(())
    }

    fn manifest_database_path(&self, manifest: &BackupManifest) -> Option<PathBuf> {
        let name = manifest.database_file.as_str();
        let path = Path::new(name);
        (path.file_name() == Some(std::ffi::OsStr::new(name))
            && name.starts_with("state-")
            && name.ends_with(".sqlite3"))
        .then(|| self.backup_dir.join(name))
    }

    fn quarantine_sidecar(
        &self,
        suffix: &str,
        id: &str,
    ) -> Result<Option<(PathBuf, PathBuf)>, ClawError> {
        let sidecar = PathBuf::from(format!("{}-{suffix}", self.database_path.display()));
        if !sidecar.exists() {
            return Ok(None);
        }
        let quarantine = PathBuf::from(format!("{}.corrupt-{id}", sidecar.display()));
        rename_with_retry(&sidecar, &quarantine)
            .map_err(|error| ClawError::Io(format!("quarantine SQLite sidecar: {error}")))?;
        Ok(Some((sidecar, quarantine)))
    }
}

fn backup_handle_matches(file: &File, stamp: &BackupStamp) -> Result<bool, ClawError> {
    let handle = file
        .metadata()
        .map_err(|error| ClawError::Io(format!("inspect open backup: {error}")))?;
    let path = fs::symlink_metadata(&stamp.database)
        .map_err(|error| ClawError::Io(format!("inspect backup path: {error}")))?;
    if !path.is_file()
        || handle.len() != stamp.database_size
        || path.len() != stamp.database_size
        || handle.modified().ok() != stamp.database_modified
        || path.modified().ok() != stamp.database_modified
        || handle.created().ok() != stamp.database_created
        || path.created().ok() != stamp.database_created
    {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if handle.dev() != stamp.database_device
            || path.dev() != stamp.database_device
            || handle.ino() != stamp.database_inode
            || path.ino() != stamp.database_inode
        {
            return Ok(false);
        }
    }
    Ok(true)
}

struct SelectedPair {
    pair_manifest_path: PathBuf,
    memory_manifest_path: PathBuf,
    graph_manifest_path: PathBuf,
    memory_manifest: BackupManifest,
    graph_manifest: BackupManifest,
    memory_database: PathBuf,
    graph_database: PathBuf,
    media: Vec<claw_api::media::MediaRef>,
    media_directory: PathBuf,
}

fn backup_busy() -> ClawError {
    ClawError::Busy {
        scope: "database_maintenance".to_string(),
        limit: 1,
        active: 1,
    }
}

fn next_pair_id(
    directory: &Path,
    budget: &crate::sqlite_backup::IoBudget,
) -> Result<String, ClawError> {
    budget.check()?;
    let mut generation = 0_u64;
    for entry in fs::read_dir(directory)
        .map_err(|error| ClawError::Io(format!("list paired backups: {error}")))?
    {
        budget.check()?;
        let entry = entry.map_err(|error| ClawError::Io(format!("list paired backup: {error}")))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name
            .strip_prefix("state-pair-")
            .and_then(|name| name.strip_suffix(".pair.json"))
        else {
            continue;
        };
        let Some((number, _)) = id.split_once('-') else {
            return Err(ClawError::Serialization(
                "invalid paired backup generation".to_string(),
            ));
        };
        if number.len() != 20 {
            return Err(ClawError::Serialization(
                "invalid paired backup generation".to_string(),
            ));
        }
        let number = number.parse::<u64>().map_err(|_| {
            ClawError::Serialization("invalid paired backup generation".to_string())
        })?;
        generation = generation.max(number);
    }
    let generation = generation.checked_add(1).ok_or_else(|| {
        ClawError::ResourceLimit("paired backup generation exhausted".to_string())
    })?;
    Ok(format!("{generation:020}-{}", uuid::Uuid::new_v4()))
}

async fn open_snapshot_connection(
    path: &Path,
    read_only: bool,
) -> Result<SqliteConnection, ClawError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(read_only)
        .create_if_missing(false)
        .busy_timeout(Duration::ZERO);
    SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| ClawError::Database(format!("open {}: {error}", path.display())))
}

async fn open_snapshot_connection_guarded(
    path: &Path,
    read_only: bool,
    guard: Arc<SnapshotLifetime>,
) -> Result<SqliteConnection, ClawError> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(read_only)
        .create_if_missing(false)
        .busy_timeout(Duration::ZERO);
    let options =
        claw_memory::sqlite::with_sqlite_lifetime_guard(options, "__claw_snapshot_lifetime", guard);
    SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| ClawError::Database(format!("open {}: {error}", path.display())))
}

async fn quick_check_live(path: &Path, guard: Arc<SnapshotLifetime>) -> bool {
    if !path.exists() {
        return false;
    }
    let Ok(mut connection) = open_snapshot_connection_guarded(path, true, guard).await else {
        return false;
    };
    let result: std::result::Result<(String,), _> = sqlx::query_as("PRAGMA quick_check")
        .fetch_one(&mut connection)
        .await;
    let closed = connection.close().await;
    matches!(result, Ok((status,)) if status == "ok") && closed.is_ok()
}

fn canonical_database_path(path: &Path) -> Result<PathBuf, ClawError> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or_else(|| {
                ClawError::Io(format!("database has no parent: {}", path.display()))
            })?;
            let filename = path.file_name().ok_or_else(|| {
                ClawError::Io(format!("database has no filename: {}", path.display()))
            })?;
            Ok(fs::canonicalize(parent)
                .map_err(|error| ClawError::Io(format!("resolve database parent: {error}")))?
                .join(filename))
        }
        Err(error) => Err(ClawError::Io(format!("resolve database path: {error}"))),
    }
}

fn directory_bytes(root: &Path, budget: &crate::sqlite_backup::IoBudget) -> Result<u64, ClawError> {
    let mut directories = vec![root.to_path_buf()];
    let mut total = 0_u64;
    while let Some(directory) = directories.pop() {
        budget.check()?;
        for entry in fs::read_dir(&directory)
            .map_err(|error| ClawError::Io(format!("read backup directory: {error}")))?
        {
            budget.check()?;
            let entry =
                entry.map_err(|error| ClawError::Io(format!("read backup entry: {error}")))?;
            let metadata = entry
                .metadata()
                .map_err(|error| ClawError::Io(format!("inspect backup entry: {error}")))?;
            budget.check()?;
            if entry
                .file_type()
                .map_err(|error| ClawError::Io(format!("inspect backup entry: {error}")))?
                .is_symlink()
            {
                return Err(ClawError::Config(
                    "backup directories cannot contain symlinks".to_string(),
                ));
            }
            if metadata.is_dir() {
                directories.push(entry.path());
            } else if metadata.is_file() {
                total = total
                    .checked_add(metadata.len())
                    .ok_or_else(|| ClawError::ResourceLimit("backup size overflow".to_string()))?;
            } else {
                return Err(ClawError::Config(
                    "unsupported file in backup directory".to_string(),
                ));
            }
        }
    }
    Ok(total)
}

#[allow(clippy::too_many_arguments)]
fn publish_pair(
    id: &str,
    memory_database: &Path,
    graph_database: &Path,
    memory_dir: &Path,
    graph_dir: &Path,
    memory_temp: &Path,
    graph_temp: &Path,
    limits: claw_api::budget::StorageLimits,
    budget: &crate::sqlite_backup::IoBudget,
    published: &AtomicBool,
    runtime: &tokio::runtime::Handle,
    #[cfg(test)] cancel_after_publish: bool,
) -> Result<PairedBackupReport, ClawError> {
    let pair_path = graph_dir.join(format!("state-pair-{id}.pair.json"));
    let created_at = chrono::Utc::now().to_rfc3339();
    let filename = format!("state-{id}.sqlite3");
    let manifest_name = format!("state-{id}.manifest.json");
    let mut manifests = Vec::with_capacity(2);
    for (directory, temporary, limit) in [
        (memory_dir, memory_temp, limits.memory_db_bytes),
        (graph_dir, graph_temp, limits.graph_db_bytes),
    ] {
        budget.check()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(temporary)
            .map_err(|error| ClawError::Io(format!("open paired snapshot: {error}")))?;
        file.sync_all()
            .map_err(|error| ClawError::Io(format!("sync paired snapshot: {error}")))?;
        budget.check()?;
        let size = file
            .metadata()
            .map_err(|error| ClawError::Io(format!("inspect paired snapshot: {error}")))?
            .len();
        drop(file);
        if size > limit {
            return Err(ClawError::ResourceLimit(
                "paired snapshot exceeds its database limit".to_string(),
            ));
        }
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            created_at: created_at.clone(),
            database_file: filename.clone(),
            size_bytes: size,
            sha256: budget.hash_file(temporary)?,
            pair_manifest: Some(pair_path.clone()),
        };
        let final_database = directory.join(&filename);
        let final_manifest = directory.join(&manifest_name);
        let temporary_manifest = directory.join(format!(".{manifest_name}.tmp"));
        let encoded = serde_json::to_vec(&manifest)
            .map_err(|error| ClawError::Serialization(error.to_string()))?;
        budget.write_new_synced(&temporary_manifest, &encoded)?;
        budget.check()?;
        fs::rename(temporary, &final_database)
            .map_err(|error| ClawError::Io(format!("publish paired database: {error}")))?;
        budget.check()?;
        fs::rename(&temporary_manifest, &final_manifest)
            .map_err(|error| ClawError::Io(format!("publish paired database manifest: {error}")))?;
        budget.check()?;
        sync_directory(directory)?;
        budget.check()?;
        manifests.push((manifest, final_database, final_manifest));
    }
    let (memory_manifest, memory_snapshot, memory_manifest_path) = &manifests[0];
    let (graph_manifest, graph_snapshot, graph_manifest_path) = &manifests[1];
    let media = runtime.block_on(async {
        let mut connection = open_snapshot_connection(graph_snapshot, true).await?;
        let inventory = crate::media::file_inventory(&mut connection).await;
        connection
            .close()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        inventory
    })?;
    let media_root = graph_database
        .parent()
        .ok_or_else(|| ClawError::Io("graph data root is unavailable".into()))?
        .join("media");
    let media_temp = graph_dir.join(format!(".state-{id}.media.tmp"));
    let media_final = graph_dir.join(format!("state-{id}.media"));
    if !media.is_empty() {
        let total = media
            .iter()
            .try_fold(0_u64, |sum, reference| sum.checked_add(reference.length))
            .ok_or_else(|| ClawError::ResourceLimit("media backup length overflow".into()))?;
        if total > limits.graph_db_bytes / 4
            || graph_manifest.size_bytes.saturating_add(total) > limits.graph_db_bytes
        {
            return Err(ClawError::ResourceLimit(
                "graph snapshot and media exceed their joint quota".into(),
            ));
        }
        budget.require_feasible(total)?;
        fs::create_dir(&media_temp)
            .map_err(|error| ClawError::Io(format!("create media snapshot: {error}")))?;
        for reference in &media {
            let source = media_root.join(format!("{}.bin", reference.id));
            verify_media_file(&source, reference, Some(budget))?;
            copy_media_file(
                &source,
                &media_temp.join(format!("{}.bin", reference.id)),
                reference.length,
                Some(budget),
            )?;
            verify_media_file(
                &media_temp.join(format!("{}.bin", reference.id)),
                reference,
                Some(budget),
            )?;
        }
        sync_directory(&media_temp)?;
        fs::rename(&media_temp, &media_final)
            .map_err(|error| ClawError::Io(format!("publish media snapshot: {error}")))?;
        sync_directory(graph_dir)?;
    }
    let pair = PairedBackupManifest {
        schema_version: 2,
        id: id.to_string(),
        created_at,
        memory_database: memory_database.to_path_buf(),
        graph_database: graph_database.to_path_buf(),
        memory_manifest: memory_manifest_path.clone(),
        graph_manifest: graph_manifest_path.clone(),
        memory_sha256: memory_manifest.sha256.clone(),
        graph_sha256: graph_manifest.sha256.clone(),
        media,
    };
    let temporary_pair = graph_dir.join(format!(".state-pair-{id}.pair.tmp"));
    let encoded =
        serde_json::to_vec(&pair).map_err(|error| ClawError::Serialization(error.to_string()))?;
    budget.write_new_synced(&temporary_pair, &encoded)?;
    budget.check()?;
    fs::rename(&temporary_pair, &pair_path)
        .map_err(|error| ClawError::Io(format!("publish paired manifest: {error}")))?;
    published.store(true, Ordering::Release);
    // The marker is already visible. Complete its required directory sync and
    // report that publication really happened even if this syscall overran.
    sync_directory(graph_dir).map_err(|error| {
        ClawError::Execution(format!(
            "paired backup was published but directory sync failed: {error}"
        ))
    })?;
    #[cfg(test)]
    if cancel_after_publish {
        budget.cancel_for_test();
    }
    budget.check()?;
    Ok(PairedBackupReport {
        memory: BackupReport {
            database: memory_snapshot.clone(),
            manifest: memory_manifest_path.clone(),
            size_bytes: memory_manifest.size_bytes,
            sha256: memory_manifest.sha256.clone(),
        },
        graph: BackupReport {
            database: graph_snapshot.clone(),
            manifest: graph_manifest_path.clone(),
            size_bytes: graph_manifest.size_bytes,
            sha256: graph_manifest.sha256.clone(),
        },
        manifest: pair_path,
    })
}

fn sync_directory(path: &Path) -> Result<(), ClawError> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| ClawError::Io(format!("sync directory {}: {error}", path.display())))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn read_backup_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ClawError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        ClawError::Io(format!(
            "inspect backup manifest {}: {error}",
            path.display()
        ))
    })?;
    if !metadata.is_file() || metadata.len() > 256 * 1024 {
        return Err(ClawError::ResourceLimit(
            "backup manifest exceeds 256 KiB or is not a file".to_string(),
        ));
    }
    let data = fs::read(path).map_err(|error| {
        ClawError::Io(format!("read backup manifest {}: {error}", path.display()))
    })?;
    if u64::try_from(data.len()).ok() != Some(metadata.len()) {
        return Err(ClawError::Execution(
            "backup manifest changed while reading".to_string(),
        ));
    }
    serde_json::from_slice(&data).map_err(|error| ClawError::Serialization(error.to_string()))
}

fn select_latest_pair(
    memory: &StateBackupManager,
    graph: &StateBackupManager,
) -> Result<Option<SelectedPair>, ClawError> {
    let graph_dir = match fs::canonicalize(&graph.backup_dir) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ClawError::Io(format!("resolve backup directory: {error}"))),
    };
    let mut latest: Option<PathBuf> = None;
    for entry in fs::read_dir(&graph_dir)
        .map_err(|error| ClawError::Io(format!("list paired backups: {error}")))?
    {
        let entry = entry.map_err(|error| ClawError::Io(format!("list paired backup: {error}")))?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("state-pair-") && name.ends_with(".pair.json"))
            && latest.as_ref().is_none_or(|path| entry.path() > *path)
        {
            latest = Some(entry.path());
        }
    }
    let Some(pair_manifest_path) = latest else {
        return Ok(None);
    };
    let pair: PairedBackupManifest = read_backup_json(&pair_manifest_path)?;
    if !matches!(pair.schema_version, 1 | 2)
        || pair.id.is_empty()
        || pair.id.len() > 128
        || !pair
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || pair_manifest_path != graph_dir.join(format!("state-pair-{}.pair.json", pair.id))
        || pair.memory_database != canonical_database_path(&memory.database_path)?
        || pair.graph_database != canonical_database_path(&graph.database_path)?
    {
        return Err(ClawError::Serialization(
            "invalid paired backup identity".to_string(),
        ));
    }
    let memory_dir = fs::canonicalize(&memory.backup_dir)
        .map_err(|error| ClawError::Io(format!("resolve memory backup directory: {error}")))?;
    let name = format!("state-{}.manifest.json", pair.id);
    if pair.memory_manifest != memory_dir.join(&name)
        || pair.graph_manifest != graph_dir.join(&name)
    {
        return Err(ClawError::Serialization(
            "paired backup manifest paths do not match".to_string(),
        ));
    }
    let memory_manifest: BackupManifest = read_backup_json(&pair.memory_manifest)?;
    let graph_manifest: BackupManifest = read_backup_json(&pair.graph_manifest)?;
    let database_name = format!("state-{}.sqlite3", pair.id);
    let memory_database = memory_dir.join(&database_name);
    let graph_database = graph_dir.join(&database_name);
    for (manifest, expected_hash, database) in [
        (&memory_manifest, &pair.memory_sha256, &memory_database),
        (&graph_manifest, &pair.graph_sha256, &graph_database),
    ] {
        let metadata = fs::symlink_metadata(database)
            .map_err(|error| ClawError::Io(format!("inspect paired database: {error}")))?;
        if manifest.version != BACKUP_MANIFEST_VERSION
            || manifest.database_file != database_name
            || manifest.pair_manifest.as_ref() != Some(&pair_manifest_path)
            || manifest.sha256 != *expected_hash
            || expected_hash.len() != 64
            || !metadata.is_file()
            || metadata.len() != manifest.size_bytes
            || hash_file(database)? != *expected_hash
        {
            return Err(ClawError::Serialization(
                "paired backup member is invalid or from another generation".to_string(),
            ));
        }
    }
    let media_directory = graph_dir.join(format!("state-{}.media", pair.id));
    if pair.media.len() > 512 || (pair.schema_version == 1 && !pair.media.is_empty()) {
        return Err(ClawError::Serialization(
            "invalid media backup inventory".into(),
        ));
    }
    verify_snapshot_media(&media_directory, &pair.media)?;
    Ok(Some(SelectedPair {
        pair_manifest_path,
        memory_manifest_path: pair.memory_manifest,
        graph_manifest_path: pair.graph_manifest,
        memory_manifest,
        graph_manifest,
        memory_database,
        graph_database,
        media: pair.media,
        media_directory,
    }))
}

fn restore_sidecars(paths: &[(PathBuf, PathBuf)]) {
    for (original, quarantine) in paths.iter().rev() {
        let _ = rename_with_retry(quarantine, original);
    }
}

fn verify_snapshot_media(
    directory: &Path,
    media: &[claw_api::media::MediaRef],
) -> Result<(), ClawError> {
    if media.is_empty() {
        return Ok(());
    }
    if media.len() > 512
        || fs::symlink_metadata(directory)
            .map_err(|error| ClawError::Io(error.to_string()))?
            .file_type()
            .is_symlink()
    {
        return Err(ClawError::Serialization(
            "invalid media backup directory or inventory".into(),
        ));
    }
    let mut previous = None;
    for reference in media {
        if reference.id.len() != 32
            || !reference.id.bytes().all(|byte| byte.is_ascii_hexdigit())
            || previous.is_some_and(|id: &str| id >= reference.id.as_str())
        {
            return Err(ClawError::Serialization(
                "invalid media backup identity or order".into(),
            ));
        }
        verify_media_file(
            &directory.join(format!("{}.bin", reference.id)),
            reference,
            None,
        )?;
        previous = Some(reference.id.as_str());
    }
    Ok(())
}

fn verify_media_file(
    path: &Path,
    reference: &claw_api::media::MediaRef,
    budget: Option<&crate::sqlite_backup::IoBudget>,
) -> Result<(), ClawError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| ClawError::Io(format!("inspect snapshot media: {error}")))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || reference.length <= 64 * 1024
        || reference.length > 256 * 1024
        || metadata.len() != reference.length
    {
        return Err(ClawError::Serialization(
            "invalid snapshot media file".into(),
        ));
    }
    let hash = match budget {
        Some(budget) => budget.hash_file(path)?,
        None => hash_file(path)?,
    };
    if hash != reference.sha256 {
        return Err(ClawError::Serialization(
            "snapshot media checksum differs".into(),
        ));
    }
    Ok(())
}

fn copy_media_file(
    source: &Path,
    destination: &Path,
    length: u64,
    budget: Option<&crate::sqlite_backup::IoBudget>,
) -> Result<(), ClawError> {
    let mut source = File::open(source)
        .map_err(|error| ClawError::Io(format!("open snapshot media: {error}")))?;
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| ClawError::Io(format!("create snapshot media copy: {error}")))?;
    let mut remaining = length;
    let mut buffer = [0_u8; 4096];
    while remaining != 0 {
        let amount = remaining.min(buffer.len() as u64) as usize;
        if let Some(budget) = budget {
            budget.read(amount as u64)?;
        }
        source
            .read_exact(&mut buffer[..amount])
            .map_err(|error| ClawError::Io(format!("read snapshot media: {error}")))?;
        if let Some(budget) = budget {
            budget.write(amount as u64)?;
        }
        destination
            .write_all(&buffer[..amount])
            .map_err(|error| ClawError::Io(format!("copy snapshot media: {error}")))?;
        remaining -= amount as u64;
    }
    destination
        .sync_all()
        .map_err(|error| ClawError::Io(format!("sync snapshot media copy: {error}")))
}

fn restore_media_files(graph: &Path, selected: &SelectedPair) -> Result<(), ClawError> {
    if selected.media.is_empty() {
        return Ok(());
    }
    let root = graph
        .parent()
        .ok_or_else(|| ClawError::Io("graph data root is unavailable".into()))?
        .join("media");
    fs::create_dir_all(&root)
        .map_err(|error| ClawError::Io(format!("create restored media directory: {error}")))?;
    if fs::symlink_metadata(&root)
        .map_err(|error| ClawError::Io(error.to_string()))?
        .file_type()
        .is_symlink()
    {
        return Err(ClawError::Config(
            "restored media root must not be a symlink".into(),
        ));
    }
    for reference in &selected.media {
        let name = format!("{}.bin", reference.id);
        let destination = root.join(&name);
        if verify_media_file(&destination, reference, None).is_ok() {
            continue;
        }
        let temporary = root.join(format!(".{}.restore.tmp", reference.id));
        copy_media_file(
            &selected.media_directory.join(&name),
            &temporary,
            reference.length,
            None,
        )?;
        verify_media_file(&temporary, reference, None)?;
        if destination
            .try_exists()
            .map_err(|error| ClawError::Io(error.to_string()))?
        {
            let preimage = root.join(format!(".{}.{}.preimage", reference.id, backup_id()));
            fs::rename(&destination, preimage)
                .map_err(|error| ClawError::Io(format!("preserve prior media: {error}")))?;
        }
        fs::rename(temporary, destination)
            .map_err(|error| ClawError::Io(format!("activate restored media: {error}")))?;
        sync_directory(&root)?;
    }
    Ok(())
}

fn backup_id() -> String {
    format!(
        "{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ"),
        NEXT_BACKUP_ID.fetch_add(1, Ordering::Relaxed)
    )
}

fn hash_file(path: &Path) -> Result<String, ClawError> {
    let mut file = File::open(path)
        .map_err(|error| ClawError::Io(format!("open file for checksum: {error}")))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| ClawError::Io(format!("read file for checksum: {error}")))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn write_new_synced(path: &Path, bytes: &[u8]) -> Result<(), ClawError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| ClawError::Io(format!("create backup artifact: {error}")))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| ClawError::Io(format!("sync backup artifact: {error}")))
}

fn copy_synced(source: &Path, destination: &Path) -> Result<(), ClawError> {
    let mut source = File::open(source)
        .map_err(|error| ClawError::Io(format!("open backup for restore: {error}")))?;
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| ClawError::Io(format!("create restore file: {error}")))?;
    std::io::copy(&mut source, &mut destination)
        .and_then(|_| destination.sync_all())
        .map_err(|error| ClawError::Io(format!("copy backup for restore: {error}")))
}

fn rename_with_retry(source: &Path, destination: &Path) -> std::io::Result<()> {
    const RETRIES: usize = 40;
    for attempt in 0..RETRIES {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(error) if attempt + 1 < RETRIES && is_transient_rename_error(&error) => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("rename retry loop always returns")
}

fn is_transient_rename_error(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        // Windows sharing/lock violations are often classified as `Other`.
        matches!(error.raw_os_error(), Some(32 | 33))
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AGENT_CHECKPOINT_VERSION, AgentCheckpoint, AgentCheckpointPhase};
    use claw_api::{Message, Role};

    struct RecordingLimiter {
        inner: Arc<dyn StorageLimiter>,
        commits: Arc<std::sync::atomic::AtomicUsize>,
        releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    struct RecordingReservation {
        inner: Box<dyn claw_api::storage_budget::StorageReservation>,
        commits: Arc<std::sync::atomic::AtomicUsize>,
        releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl StorageLimiter for RecordingLimiter {
        async fn reserve(
            &self,
            demands: &[StorageDemand],
        ) -> Result<Box<dyn claw_api::storage_budget::StorageReservation>, ClawError> {
            Ok(Box::new(RecordingReservation {
                inner: self.inner.reserve(demands).await?,
                commits: Arc::clone(&self.commits),
                releases: Arc::clone(&self.releases),
            }))
        }
    }

    #[async_trait::async_trait]
    impl claw_api::storage_budget::StorageReservation for RecordingReservation {
        async fn commit(&mut self) -> Result<(), ClawError> {
            self.inner.commit().await?;
            self.commits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn release(&mut self) -> Result<(), ClawError> {
            self.inner.release().await?;
            self.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct AcceptanceProvider {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl claw_api::Provider for AcceptanceProvider {
        fn name(&self) -> &'static str {
            "storage-acceptance"
        }

        async fn is_available(&self) -> bool {
            true
        }

        async fn chat(&self, _: &claw_api::ChatRequest) -> Result<claw_api::Response, ClawError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let tool = match call {
                0 => Some("acceptance-confirmed"),
                2 => Some("acceptance-uncertain"),
                _ => None,
            };
            Ok(if let Some(tool) = tool {
                claw_api::Response {
                    content: None,
                    tool_calls: Some(vec![claw_api::ToolCall {
                        id: format!("action-{call}"),
                        function: claw_api::FunctionCall {
                            name: tool.into(),
                            arguments: "{}".into(),
                        },
                    }]),
                    finish_reason: Some("tool_calls".into()),
                    usage: None,
                }
            } else {
                claw_api::Response {
                    content: Some("done".into()),
                    tool_calls: None,
                    finish_reason: Some("stop".into()),
                    usage: None,
                }
            })
        }

        async fn stream_chat(
            &self,
            _: &claw_api::ChatRequest,
        ) -> Result<
            Box<
                dyn futures::Stream<Item = Result<claw_api::StreamChunk, ClawError>> + Send + Unpin,
            >,
            ClawError,
        > {
            Err(ClawError::Provider("streaming is not used".into()))
        }

        async fn warmup(&self) -> Result<(), ClawError> {
            Ok(())
        }

        async fn models(&self) -> Result<Vec<String>, ClawError> {
            Ok(vec!["storage-acceptance".into()])
        }
    }

    struct AcceptanceTool {
        uncertain: bool,
        calls: Arc<std::sync::atomic::AtomicUsize>,
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl claw_api::Tool for AcceptanceTool {
        fn name(&self) -> &str {
            if self.uncertain {
                "acceptance-uncertain"
            } else {
                "acceptance-confirmed"
            }
        }

        fn description(&self) -> &str {
            "isolated test-only external effect"
        }

        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn requires_confirmation(&self) -> bool {
            !self.uncertain
        }

        async fn execute(&self, _: serde_json::Value) -> claw_api::Result<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            if self.uncertain {
                Err(ClawError::Tool("result lost after effect".into()))
            } else {
                self.release.notified().await;
                Ok("effect committed".into())
            }
        }

        fn semantics(&self) -> claw_api::ToolSemantics {
            claw_api::ToolSemantics {
                read_only: false,
                idempotent: false,
                destructive: false,
                external_side_effect: true,
                safety_action: false,
            }
        }

        fn recovery_capabilities_for(
            &self,
            _: &serde_json::Value,
        ) -> claw_api::ToolRecoveryCapabilities {
            claw_api::ToolRecoveryCapabilities {
                local_work: claw_api::ToolLocalWorkLifetime::FutureOwnsWork,
                completion: if self.uncertain {
                    Default::default()
                } else {
                    claw_api::ToolCompletionEvidence::ExecutionFinished
                },
                ..Default::default()
            }
        }
    }

    async fn acceptance_runtime(
        config: &claw_config::Config,
        provider_calls: Arc<std::sync::atomic::AtomicUsize>,
        confirmed: Arc<AcceptanceTool>,
        uncertain: Arc<AcceptanceTool>,
    ) -> (Arc<crate::RuntimeServices>, Arc<crate::RuntimeFacade>) {
        let services = Arc::new(
            crate::RuntimeServices::start_with_tools(
                config,
                crate::RuntimeProfile::PcAgent,
                vec![confirmed, uncertain],
            )
            .await
            .unwrap(),
        );
        let provider: Arc<dyn claw_api::Provider> = Arc::new(AcceptanceProvider {
            calls: provider_calls,
        });
        let factory_provider = Arc::clone(&provider);
        let controller = Arc::new(
            crate::RuntimeController::new(
                config.workspace.root.join("config.toml"),
                config.clone(),
                provider,
                services.runtime_bindings(),
                Arc::new(move |_| Ok(Arc::clone(&factory_provider))),
            )
            .unwrap(),
        );
        let facade = crate::RuntimeFacade::new(controller, Arc::clone(&services));
        facade.initialize().await.unwrap();
        (services, facade)
    }

    fn acceptance_request(
        facade: &crate::RuntimeFacade,
        request_id: &str,
    ) -> claw_api::CommandRequest {
        claw_api::CommandRequest {
            skill_invocations: None,
            thread_id: "acceptance-thread".into(),
            request_id: request_id.into(),
            user_message: format!("execute {request_id}"),
            snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
            agent_id: None,
            input_parts: Vec::new(),
        }
    }

    async fn snapshot_database(source: &Path, destination: &Path) {
        let mut connection = open_snapshot_connection(source, true).await.unwrap();
        sqlx::query("VACUUM INTO ?")
            .bind(destination.to_str().unwrap())
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
    }

    async fn kill_test_child_at_boundary(
        mut child: tokio::process::Child,
        prefix: &str,
        expected: &serde_json::Value,
    ) {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut output = BufReader::new(child.stdout.take().unwrap());
        let ready = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                if output
                    .read_line(&mut line)
                    .await
                    .map_err(|error| error.to_string())?
                    == 0
                {
                    return Err("child exited before the backup boundary".to_string());
                }
                if let Some((_, frame)) = line.trim().split_once(prefix) {
                    let frame: serde_json::Value =
                        serde_json::from_str(frame).map_err(|error| error.to_string())?;
                    return if &frame == expected {
                        Ok(())
                    } else {
                        Err(format!("unexpected child boundary: {frame}"))
                    };
                }
            }
        })
        .await;
        // Reap our child before any assertion, including a failed handshake.
        let killed = child.start_kill();
        let exited = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        killed.unwrap();
        let exited = exited.expect("killed child must be reaped").unwrap();
        ready.expect("child backup boundary timed out").unwrap();
        assert!(!exited.success(), "the parent must kill the open work");
    }

    fn restore_test_manifest(snapshot: &Path) -> BackupManifest {
        BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            created_at: chrono::Utc::now().to_rfc3339(),
            database_file: snapshot.file_name().unwrap().to_string_lossy().into_owned(),
            size_bytes: fs::metadata(snapshot).unwrap().len(),
            sha256: hash_file(snapshot).unwrap(),
            pair_manifest: None,
        }
    }

    #[tokio::test]
    async fn restore_quarantines_hot_journal_before_activation() {
        const CHILD_DATABASE: &str = "CLAW_TEST_HOT_JOURNAL_DATABASE";
        const CHILD_NONCE: &str = "CLAW_TEST_HOT_JOURNAL_NONCE";
        const READY: &str = "claw-hot-journal-ready:";
        if let Some(path) = std::env::var_os(CHILD_DATABASE) {
            let path = PathBuf::from(path).canonicalize().unwrap();
            let temp_root = std::env::temp_dir().canonicalize().unwrap();
            assert!(path.starts_with(temp_root));
            assert_eq!(path.file_name().unwrap(), "live.sqlite3");
            assert!(
                path.parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("claw-hot-journal-")
            );
            let mut connection =
                SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                    .await
                    .unwrap();
            for statement in [
                "PRAGMA journal_mode=DELETE",
                "PRAGMA synchronous=FULL",
                "PRAGMA cache_size=2",
                "PRAGMA cache_spill=ON",
                "BEGIN IMMEDIATE",
                "UPDATE records SET value='uncommitted'",
            ] {
                sqlx::query(statement)
                    .execute(&mut connection)
                    .await
                    .unwrap();
            }
            use std::io::Write;
            println!(
                "{READY}{}",
                serde_json::json!({
                    "nonce":std::env::var(CHILD_NONCE).unwrap(),
                    "database":path,
                    "boundary":"uncommitted-journal",
                })
            );
            std::io::stdout().flush().unwrap();
            // Keep the actual transaction open until the owning parent kills us.
            let mut release = String::new();
            std::io::stdin().read_line(&mut release).unwrap();
            return;
        }

        let root = tempfile::Builder::new()
            .prefix("claw-hot-journal-")
            .tempdir()
            .unwrap();
        let live = root.path().join("live.sqlite3");
        let snapshot = root.path().join("snapshot.sqlite3");
        let mut connection = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&live)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        for statement in [
            "PRAGMA journal_mode=DELETE",
            "CREATE TABLE records(id INTEGER PRIMARY KEY, value TEXT NOT NULL, padding BLOB NOT NULL)",
            "WITH RECURSIVE nums(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM nums WHERE n<128) INSERT INTO records SELECT n, 'snapshot', zeroblob(4096) FROM nums",
        ] {
            sqlx::query(statement)
                .execute(&mut connection)
                .await
                .unwrap();
        }
        connection.close().await.unwrap();
        snapshot_database(&live, &snapshot).await;
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&live))
                .await
                .unwrap();
        sqlx::query("UPDATE records SET value='committed'")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let committed = fs::read(&live).unwrap();
        use std::process::Stdio;

        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let expected = serde_json::json!({
            "nonce":nonce,
            "database":live.canonicalize().unwrap(),
            "boundary":"uncommitted-journal",
        });
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("backup::tests::restore_quarantines_hot_journal_before_activation")
            .arg("--nocapture")
            .env(CHILD_DATABASE, &live)
            .env(CHILD_NONCE, &nonce)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        kill_test_child_at_boundary(child, READY, &expected).await;
        let journal = PathBuf::from(format!("{}-journal", live.display()));
        let journal_bytes = fs::read(&journal).unwrap();
        assert!(journal_bytes.starts_with(&[0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7]));
        assert_ne!(
            fs::read(&live).unwrap(),
            committed,
            "the child must spill dirty pages"
        );

        // Confirm SQLite itself treats a copy as hot without consuming the
        // original journal that the restore path must quarantine.
        let proof = root.path().join("proof.sqlite3");
        let proof_journal = PathBuf::from(format!("{}-journal", proof.display()));
        fs::copy(&live, &proof).unwrap();
        fs::copy(&journal, &proof_journal).unwrap();
        let mut proof_connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&proof))
                .await
                .unwrap();
        let (committed_rows,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM records WHERE value='committed'")
                .fetch_one(&mut proof_connection)
                .await
                .unwrap();
        assert_eq!(committed_rows, 128);
        proof_connection.close().await.unwrap();
        assert!(!proof_journal.exists());

        let manager = StateBackupManager::new(live.clone(), root.path().join("backups"), 3);
        let report = manager
            .restore_selected(&restore_test_manifest(&snapshot), &snapshot)
            .unwrap();
        assert!(!journal.exists());
        let quarantined = report.quarantined_database.unwrap();
        let name = quarantined.file_name().unwrap().to_str().unwrap();
        let id = name
            .strip_prefix("state-corrupt-")
            .unwrap()
            .strip_suffix(".sqlite3")
            .unwrap();
        let quarantined_journal = PathBuf::from(format!("{}.corrupt-{id}", journal.display()));
        assert_eq!(fs::read(quarantined_journal).unwrap(), journal_bytes);
        for _ in 0..2 {
            let mut restored =
                SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&live))
                    .await
                    .unwrap();
            let (integrity,): (String,) = sqlx::query_as("PRAGMA quick_check")
                .fetch_one(&mut restored)
                .await
                .unwrap();
            assert_eq!(integrity, "ok");
            let (snapshot_rows,): (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM records WHERE value='snapshot'")
                    .fetch_one(&mut restored)
                    .await
                    .unwrap();
            assert_eq!(snapshot_rows, 128);
            restored.close().await.unwrap();
        }
        println!("hot_journal_process_death={expected}");
    }

    #[test]
    fn restore_activation_failure_puts_all_sidecars_and_database_back() {
        let root = tempfile::tempdir().unwrap();
        let live = root.path().join("live.sqlite3");
        let snapshot = root.path().join("snapshot.sqlite3");
        fs::write(&live, b"original database").unwrap();
        fs::write(&snapshot, b"restore snapshot").unwrap();
        for suffix in ["wal", "shm", "journal"] {
            fs::write(format!("{}-{suffix}", live.display()), suffix).unwrap();
        }
        let manager = StateBackupManager::new(live.clone(), root.path().join("backups"), 3);
        manager
            .fail_restore_before_activation
            .store(true, Ordering::Release);
        let result = manager.restore_selected(&restore_test_manifest(&snapshot), &snapshot);
        assert!(matches!(result, Err(ClawError::Io(_))));
        assert_eq!(fs::read(&live).unwrap(), b"original database");
        for suffix in ["wal", "shm", "journal"] {
            assert_eq!(
                fs::read(format!("{}-{suffix}", live.display())).unwrap(),
                suffix.as_bytes()
            );
        }
        assert!(fs::read_dir(root.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("corrupt-")
        }));
    }

    struct AcceptanceSnapshot {
        run_id: String,
        trace_id: String,
        lifecycle: String,
        graph_gc: String,
        dedupe_expires_at: i64,
        checkpoint: crate::GraphCheckpoint,
        action: crate::ToolActionRecord,
    }

    async fn snapshot_business_state(
        memory: &Path,
        graph: &Path,
        request_id: &str,
    ) -> AcceptanceSnapshot {
        let mut memory = open_snapshot_connection(memory, true).await.unwrap();
        let (integrity,): (String,) = sqlx::query_as("PRAGMA quick_check")
            .fetch_one(&mut memory)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
        let (run, trace, lifecycle, gc, dedupe): (String, String, String, String, i64) = sqlx::query_as(
            "SELECT run_id, trace_id, lifecycle_state, graph_gc, dedupe_expires_at FROM runtime_requests WHERE namespace = 'runtime' AND thread_id = 'acceptance-thread' AND request_id = ?",
        ).bind(request_id).fetch_one(&mut memory).await.unwrap();
        memory.close().await.unwrap();
        let mut graph = open_snapshot_connection(graph, true).await.unwrap();
        let (integrity,): (String,) = sqlx::query_as("PRAGMA quick_check")
            .fetch_one(&mut graph)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
        let (checkpoint,): (Vec<u8>,) = sqlx::query_as(
            "SELECT data FROM graph_runs WHERE owner_namespace = 'runtime' AND owner_trace_id = ?",
        )
        .bind(&trace)
        .fetch_one(&mut graph)
        .await
        .unwrap();
        let checkpoint: crate::GraphCheckpoint = serde_json::from_slice(&checkpoint).unwrap();
        let (action,): (Vec<u8>,) =
            sqlx::query_as("SELECT data FROM tool_actions WHERE run_id = ?")
                .bind(&checkpoint.run_id)
                .fetch_one(&mut graph)
                .await
                .unwrap();
        let action: crate::ToolActionRecord = serde_json::from_slice(&action).unwrap();
        graph.close().await.unwrap();
        AcceptanceSnapshot {
            run_id: run,
            trace_id: trace,
            lifecycle,
            graph_gc: gc,
            dedupe_expires_at: dedupe,
            checkpoint,
            action,
        }
    }

    async fn wait_for_acceptance_state(
        facade: &Arc<crate::RuntimeFacade>,
        services: &Arc<crate::RuntimeServices>,
        run_id: &str,
        expected: claw_api::RunLifecycleState,
    ) -> claw_api::RunSnapshot {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let snapshot = facade.get_run_snapshot(run_id).await.unwrap();
                let record = services
                    .session_manager()
                    .get_request_by_run("runtime", run_id)
                    .await
                    .unwrap()
                    .unwrap();
                if snapshot.state == expected
                    && record.lifecycle_state == expected
                    && snapshot.sequence == record.last_sequence
                {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("runtime and durable request did not reach the expected state")
    }

    struct AcceptanceRoot(Option<tempfile::TempDir>);

    impl Drop for AcceptanceRoot {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let path = self.0.take().unwrap().keep();
                eprintln!("preserved failing storage fixture at {}", path.display());
            }
        }
    }

    fn preserve_fixture_file(root: &Path, source: &Path, destination: &Path) {
        let root = fs::canonicalize(root).unwrap();
        let source = fs::canonicalize(source).unwrap();
        let parent = fs::canonicalize(destination.parent().unwrap()).unwrap();
        assert!(source.starts_with(&root));
        assert!(parent.starts_with(&root));
        let destination = parent.join(destination.file_name().unwrap());
        assert!(!destination.exists());
        fs::rename(source, destination).unwrap();
    }

    #[tokio::test]
    async fn paired_backup_blocks_interleaved_request_and_preserves_business_state() {
        const CHILD_ROOT: &str = "CLAW_TEST_PAIRED_BACKUP_ROOT";
        const CHILD_NONCE: &str = "CLAW_TEST_PAIRED_BACKUP_NONCE";
        const READY: &str = "claw-paired-backup-ready:";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root).canonicalize().unwrap();
            assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()));
            assert!(
                root.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".tmp")
            );
            let data_root = root.join("runtime").canonicalize().unwrap();
            assert!(!root.join(".claw-storage-ledger.json").exists());
            let memory_path = root.join("memory.sqlite3");
            let graph_path = data_root.join("graph-checkpoints.db");
            let memory_dir = data_root.join("memory-backups");
            let graph_dir = data_root.join("backups");
            let memory = Arc::new(StateBackupManager::new(
                memory_path.clone(),
                memory_dir.clone(),
                3,
            ));
            let graph = Arc::new(StateBackupManager::new(
                graph_path.clone(),
                graph_dir.clone(),
                3,
            ));
            let selected = select_latest_pair(&memory, &graph).unwrap().unwrap();
            let confirmed = snapshot_business_state(&memory_path, &graph_path, "confirmed").await;
            let uncertain = snapshot_business_state(&memory_path, &graph_path, "uncertain").await;
            let limits = claw_api::budget::StorageLimits::default();
            let storage = crate::storage_budget::StorageBudget::new(
                &data_root,
                &memory_path,
                &graph_path,
                &memory_dir,
                &graph_dir,
                &root.join("logs"),
                limits,
            )
            .unwrap();
            let before = storage.status().await.unwrap().reservation_records.unwrap();
            assert_eq!(before.ordinary_reservations, 0);
            let pause = crate::sqlite_backup::TestIoPause::new();
            *memory.pair_io_pause.lock().unwrap() = Some(Arc::clone(&pause));
            let _worker = tokio::spawn(StateBackupManager::create_pair(
                memory,
                graph,
                limits,
                storage.clone(),
            ));
            tokio::time::timeout(Duration::from_secs(10), pause.reached.notified())
                .await
                .expect("child must reach the actual SQLite backup read");
            let counts = storage.status().await.unwrap().reservation_records.unwrap();
            use std::io::Write;
            println!(
                "{READY}{}",
                serde_json::json!({
                    "nonce":std::env::var(CHILD_NONCE).unwrap(),
                    "root":root,
                    "data_root":data_root,
                    "ordinary_reservations":counts.ordinary_reservations,
                    "boundary":"paired-backup-read",
                    "manifest":selected.pair_manifest_path,
                    "manifest_sha256":hash_file(&selected.pair_manifest_path).unwrap(),
                    "run_id":confirmed.run_id,
                    "uncertain_run_id":uncertain.run_id,
                    "action_id":uncertain.action.action_id,
                })
            );
            std::io::stdout().flush().unwrap();
            let mut release = String::new();
            std::io::stdin().read_line(&mut release).unwrap();
            return;
        }
        let root = AcceptanceRoot(Some(tempfile::tempdir().unwrap()));
        let root_path = root.0.as_ref().unwrap().path();
        let mut config = claw_config::Config::default();
        config.workspace.root = root_path.to_path_buf();
        config.workspace.logs_dir = root_path.join("logs");
        config.workspace.memory_dir = root_path.join("runtime");
        config.workspace.temp_dir = root_path.join("tmp");
        config.memory.path = root_path.join("memory.sqlite3");
        config.agent.stream = false;
        config.agent.max_concurrent_runs = 1;
        config.runtime.max_outstanding_runs = 8;
        let graph_path = config.workspace.memory_dir.join("graph-checkpoints.db");
        let graph_dir = config.workspace.memory_dir.join("backups");
        let memory_dir = config.workspace.memory_dir.join("memory-backups");

        let provider_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let confirmed_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let uncertain_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let confirmed = Arc::new(AcceptanceTool {
            uncertain: false,
            calls: Arc::clone(&confirmed_calls),
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        });
        let uncertain = Arc::new(AcceptanceTool {
            uncertain: true,
            calls: Arc::clone(&uncertain_calls),
            started: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
        });
        let (services, facade) = acceptance_runtime(
            &config,
            Arc::clone(&provider_calls),
            Arc::clone(&confirmed),
            Arc::clone(&uncertain),
        )
        .await;
        services
            .session_manager()
            .ensure_session("acceptance-thread", "Acceptance")
            .await
            .unwrap();
        let memory = Arc::new(StateBackupManager::new(
            fs::canonicalize(&config.memory.path).unwrap(),
            fs::canonicalize(memory_dir).unwrap(),
            3,
        ));
        let graph = Arc::new(StateBackupManager::new(
            fs::canonicalize(&graph_path).unwrap(),
            fs::canonicalize(&graph_dir).unwrap(),
            3,
        ));
        let data_root = services.data_root().to_path_buf();
        assert_eq!(
            data_root,
            config.workspace.memory_dir.canonicalize().unwrap()
        );
        assert!(!root_path.join(".claw-storage-ledger.json").exists());
        let limiter = services.storage_limiter();

        let accepted = facade
            .start(acceptance_request(&facade, "confirmed"))
            .await
            .unwrap();
        wait_for_acceptance_state(
            &facade,
            &services,
            &accepted.run_id,
            claw_api::RunLifecycleState::WaitingConfirmation,
        )
        .await;
        let resume_facade = Arc::clone(&facade);
        let resume_id = accepted.run_id.clone();
        let resume = tokio::spawn(async move { resume_facade.resume(&resume_id, true).await });
        tokio::time::timeout(Duration::from_secs(15), started.notified())
            .await
            .unwrap();
        assert_eq!(confirmed_calls.load(Ordering::SeqCst), 1);
        assert!(
            StateBackupManager::create_pair(
                Arc::clone(&memory),
                Arc::clone(&graph),
                config.runtime.resources.storage,
                Arc::clone(&limiter)
            )
            .await
            .unwrap()
            .is_none(),
            "an in-flight graph operation must defer a pair"
        );
        let old_graph = root_path.join("independent-graph.sqlite3");
        snapshot_database(&graph_path, &old_graph).await;
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(15), resume)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        wait_for_acceptance_state(
            &facade,
            &services,
            &accepted.run_id,
            claw_api::RunLifecycleState::CompletedPendingAck,
        )
        .await;
        facade.acknowledge(&accepted.run_id).await.unwrap();
        let new_memory = root_path.join("independent-memory.sqlite3");
        snapshot_database(&config.memory.path, &new_memory).await;
        let mismatched = snapshot_business_state(&new_memory, &old_graph, "confirmed").await;
        assert_eq!(mismatched.run_id, accepted.run_id);
        assert_eq!(mismatched.trace_id, accepted.trace_id);
        assert_eq!(mismatched.lifecycle, "completed");
        assert_eq!(
            mismatched.checkpoint.owner.as_ref().unwrap().request_id,
            "confirmed"
        );
        assert_eq!(mismatched.action.phase, crate::ToolActionPhase::Prepared);
        assert!(!mismatched.action.semantics.idempotent);
        assert!(mismatched.action.semantics.external_side_effect);

        let uncertain_accepted = facade
            .start(acceptance_request(&facade, "uncertain"))
            .await
            .unwrap();
        let uncertain_snapshot = wait_for_acceptance_state(
            &facade,
            &services,
            &uncertain_accepted.run_id,
            claw_api::RunLifecycleState::RecoveryRequired,
        )
        .await;
        let pending = uncertain_snapshot.pending_action.unwrap();
        assert_eq!(uncertain_calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider_calls.load(Ordering::SeqCst), 3);

        // Wait for the actual graph operation to leave its shared lock before
        // starting the coordinated snapshot, rather than sleeping for it.
        let operation = crate::file_lock::FileLock::for_database(
            &graph_path,
            crate::file_lock::LockKind::Operations,
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(guard) = operation.try_exclusive().await.unwrap() {
                    drop(guard);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let pause = Arc::new(PairSnapshotPause::default());
        *memory.pair_pause.lock().unwrap() = Some(Arc::clone(&pause));
        let pair_memory = Arc::clone(&memory);
        let pair_graph = Arc::clone(&graph);
        let pair_limiter = Arc::clone(&limiter);
        let limits = config.runtime.resources.storage;
        let pair_task = tokio::spawn(async move {
            StateBackupManager::create_pair(pair_memory, pair_graph, limits, pair_limiter).await
        });
        tokio::time::timeout(Duration::from_secs(15), pause.reached.notified())
            .await
            .unwrap();
        for path in [&config.memory.path, &graph_path] {
            let mut writer = open_snapshot_connection(path, false).await.unwrap();
            let error = sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut writer)
                .await
                .unwrap_err();
            let code = error
                .as_database_error()
                .and_then(|error| error.code())
                .and_then(|code| code.parse::<i32>().ok());
            assert!(
                code.is_some_and(|code| code & 0xff == 5),
                "expected SQLite BUSY, got {error}"
            );
            writer.close().await.unwrap();
        }
        let baseline = services.storage_status().await.unwrap().reservations;
        let request_facade = Arc::clone(&facade);
        let request = acceptance_request(&facade, "interleaved");
        let request_task = tokio::spawn(async move { request_facade.start(request).await });
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if services.storage_status().await.unwrap().reservations > baseline {
                    break;
                }
                assert!(
                    !request_task.is_finished(),
                    "request ended before its reservation was observed"
                );
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("real request did not reach a storage reservation while snapshots were paused");
        assert!(!request_task.is_finished());
        pause.release.notify_one();
        let pair = tokio::time::timeout(Duration::from_secs(15), pair_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .expect("pair published");
        let interleaved = tokio::time::timeout(Duration::from_secs(15), request_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        wait_for_acceptance_state(
            &facade,
            &services,
            &interleaved.run_id,
            claw_api::RunLifecycleState::CompletedPendingAck,
        )
        .await;
        facade.acknowledge(&interleaved.run_id).await.unwrap();

        let confirmed_state =
            snapshot_business_state(&pair.memory.database, &pair.graph.database, "confirmed").await;
        let uncertain_state =
            snapshot_business_state(&pair.memory.database, &pair.graph.database, "uncertain").await;
        assert_eq!(confirmed_state.run_id, accepted.run_id);
        assert_eq!(confirmed_state.trace_id, accepted.trace_id);
        assert_eq!(
            confirmed_state
                .checkpoint
                .owner
                .as_ref()
                .unwrap()
                .request_id,
            "confirmed"
        );
        assert_eq!(uncertain_state.run_id, uncertain_accepted.run_id);
        assert_eq!(uncertain_state.trace_id, uncertain_accepted.trace_id);
        assert_eq!(
            uncertain_state
                .checkpoint
                .owner
                .as_ref()
                .unwrap()
                .request_id,
            "uncertain"
        );
        assert_eq!(uncertain_state.checkpoint.run_id, pending.run_id);
        assert_eq!(uncertain_state.action.action_id, pending.action_id);
        assert_eq!(confirmed_state.lifecycle, "completed");
        assert_eq!(
            confirmed_state.action.phase,
            crate::ToolActionPhase::Committed
        );
        assert_eq!(uncertain_state.lifecycle, "recovery_required");
        assert_eq!(
            uncertain_state.action.phase,
            crate::ToolActionPhase::Uncertain
        );
        assert!(
            uncertain_state
                .action
                .recovery
                .as_ref()
                .unwrap()
                .capabilities
                .query
                .is_none()
        );
        for state in [&confirmed_state, &uncertain_state] {
            let owner = state.checkpoint.owner.as_ref().unwrap();
            assert_eq!(owner.namespace, "runtime");
            assert_eq!(owner.thread_id, "acceptance-thread");
            assert_eq!(owner.trace_id, state.trace_id);
            assert_eq!(state.action.run_id, state.checkpoint.run_id);
            let gc: serde_json::Value = serde_json::from_str(&state.graph_gc).unwrap();
            assert_eq!(gc["stage"], "tracking");
            assert_eq!(
                gc["store_id"],
                fs::canonicalize(&graph_path).unwrap().to_str().unwrap()
            );
            assert!(state.dedupe_expires_at > 0);
        }
        let mut pair_memory = open_snapshot_connection(&pair.memory.database, true)
            .await
            .unwrap();
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM runtime_requests WHERE request_id = 'interleaved'",
        )
        .fetch_one(&mut pair_memory)
        .await
        .unwrap();
        assert_eq!(count, 0);
        pair_memory.close().await.unwrap();

        facade.shutdown().await.unwrap();
        drop(facade);
        drop(services);
        assert!(
            pair.manifest.exists(),
            "the tested pair must survive shutdown"
        );
        // Disable only later pair manifests in this fixture so restore selects
        // the snapshot made at the barrier, not the shutdown snapshot.
        for entry in fs::read_dir(&graph_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.to_string_lossy().ends_with(".pair.json")
                && path.file_name() > pair.manifest.file_name()
            {
                let destination = path.with_extension("disabled");
                preserve_fixture_file(root_path, &path, &destination);
            }
        }
        use std::process::Stdio;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let expected = serde_json::json!({
            "nonce":nonce,
            "root":root_path.canonicalize().unwrap(),
            "data_root":data_root,
            "ordinary_reservations":1,
            "boundary":"paired-backup-read",
            "manifest":pair.manifest.canonicalize().unwrap(),
            "manifest_sha256":hash_file(&pair.manifest).unwrap(),
            "run_id":accepted.run_id,
            "uncertain_run_id":uncertain_accepted.run_id,
            "action_id":pending.action_id,
        });
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "backup::tests::paired_backup_blocks_interleaved_request_and_preserves_business_state",
                "--nocapture",
            ])
            .env(CHILD_ROOT, root_path)
            .env(CHILD_NONCE, &nonce)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        kill_test_child_at_boundary(child, READY, &expected).await;
        assert!(!root_path.join(".claw-storage-ledger.json").exists());
        let ledger: serde_json::Value =
            serde_json::from_slice(&fs::read(data_root.join(".claw-storage-ledger.json")).unwrap())
                .unwrap();
        assert_eq!(ledger["reservations"].as_object().unwrap().len(), 1);
        assert_eq!(
            select_latest_pair(&memory, &graph)
                .unwrap()
                .unwrap()
                .pair_manifest_path,
            pair.manifest
        );
        assert_eq!(
            hash_file(&pair.manifest).unwrap(),
            expected["manifest_sha256"].as_str().unwrap()
        );
        println!("paired_backup_process_death={expected}");
        let preserved = root_path.join("preserved-live");
        fs::create_dir(&preserved).unwrap();
        for path in [&config.memory.path, &graph_path] {
            for suffix in ["", "-wal", "-shm"] {
                let mut name = path.file_name().unwrap().to_os_string();
                name.push(suffix);
                let source = path.with_file_name(&name);
                if source.exists() {
                    preserve_fixture_file(root_path, &source, &preserved.join(&name));
                }
            }
            assert!(!path.exists());
        }
        let restored = StateBackupManager::restore_latest_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .expect("the tested pair must restore");
        assert_eq!(restored.manifest, pair.manifest);
        let restored_confirmed =
            snapshot_business_state(&config.memory.path, &graph_path, "confirmed").await;
        let restored_uncertain =
            snapshot_business_state(&config.memory.path, &graph_path, "uncertain").await;
        for (before, after) in [
            (&confirmed_state, &restored_confirmed),
            (&uncertain_state, &restored_uncertain),
        ] {
            assert_eq!(
                (
                    &before.run_id,
                    &before.trace_id,
                    &before.lifecycle,
                    &before.graph_gc,
                    before.dedupe_expires_at
                ),
                (
                    &after.run_id,
                    &after.trace_id,
                    &after.lifecycle,
                    &after.graph_gc,
                    after.dedupe_expires_at
                )
            );
            assert_eq!(before.checkpoint.owner, after.checkpoint.owner);
            assert_eq!(before.checkpoint.run_id, after.checkpoint.run_id);
            assert_eq!(before.action.action_id, after.action.action_id);
            assert_eq!(before.action.phase, after.action.phase);
        }
        let calls_before_recovery = provider_calls.load(Ordering::SeqCst);
        // A replacement process cannot inherit the old writer's limiter lock.
        drop(limiter);
        let (recovered, recovered_facade) = acceptance_runtime(
            &config,
            Arc::clone(&provider_calls),
            Arc::clone(&confirmed),
            Arc::clone(&uncertain),
        )
        .await;
        assert!(recovered.reconciliation_required());
        // The managed claim's replay branch returns the original record before
        // any budget validation, so a throwaway task budget only needs its
        // admission permit attached for the call to be legal.
        let replay_budget =
            claw_api::budget::TaskBudget::new(config.runtime.resources.clone(), Instant::now())
                .unwrap();
        let replay_slots = crate::budget::AdmissionBudget::new(1, 0).unwrap();
        let replay_permit = Arc::new(replay_slots.try_enter().unwrap().start().await.unwrap());
        let replay_lifetime: Arc<dyn Send + Sync> = replay_permit.clone();
        replay_budget.attach_work_lifetime(replay_lifetime).unwrap();
        let replay = recovered
            .session_manager()
            .begin_request_with_task_budget(
                crate::RequestIdentity {
                    namespace: "runtime",
                    thread_id: "acceptance-thread",
                    request_id: "confirmed",
                    trace_id: &accepted.trace_id,
                    snapshot_fingerprint: &accepted.snapshot_fingerprint,
                },
                "execute confirmed",
                &accepted.agent_id,
                &accepted.run_id,
                &crate::AgentToolProfile::all(),
                &[],
                None,
                None,
                None,
                &replay_budget.checkpoint().unwrap(),
                replay_budget.clone(),
                replay_budget
                    .try_begin_work(claw_api::budget::BudgetPhase::Ordinary)
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            matches!(replay, crate::RequestStart::Existing(ref record) if record.run_id == accepted.run_id)
        );
        let outcome = recovered_facade
            .resume(&uncertain_accepted.run_id, true)
            .await;
        assert!(
            outcome.is_err(),
            "uncertain recovery must be refused: {outcome:?}"
        );
        let diagnostics = recovered_facade
            .run_diagnostics(&uncertain_accepted.run_id, None)
            .await
            .unwrap();
        let action = diagnostics
            .actions
            .iter()
            .find(|action| action.run_id == pending.run_id)
            .unwrap();
        assert_eq!(action.action_id, pending.action_id);
        assert_eq!(action.action_phase, Some(crate::ToolActionPhase::Uncertain));
        assert_eq!(uncertain_calls.load(Ordering::SeqCst), 1);
        assert_eq!(confirmed_calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider_calls.load(Ordering::SeqCst), calls_before_recovery);
        recovered_facade.shutdown().await.unwrap();
        let first_storage = recovered.storage_status().await.unwrap();
        drop(recovered_facade);
        drop(recovered);
        let (second, second_facade) = acceptance_runtime(
            &config,
            Arc::clone(&provider_calls),
            Arc::clone(&confirmed),
            Arc::clone(&uncertain),
        )
        .await;
        assert!(second.reconciliation_required());
        second_facade.shutdown().await.unwrap();
        let second_storage = second.storage_status().await.unwrap();
        println!(
            "paired_backup_storage_recovery={}",
            serde_json::json!({"first":first_storage,"second":second_storage})
        );
        assert_eq!(provider_calls.load(Ordering::SeqCst), calls_before_recovery);
        assert_eq!(confirmed_calls.load(Ordering::SeqCst), 1);
        assert_eq!(uncertain_calls.load(Ordering::SeqCst), 1);
        for storage in [first_storage, second_storage] {
            assert_eq!(
                storage.reservation_records.unwrap().ordinary_reservations,
                0,
                "abandoned local backup work must settle after exclusive recovery"
            );
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_retains_worker_locks_and_preserves_a_published_pair() {
        let root = tempfile::tempdir().unwrap();
        let memory_path = root.path().join("memory.db");
        let graph_path = root.path().join("graph.db");
        let memory_dir = root.path().join("memory-backups");
        let graph_dir = root.path().join("graph-backups");
        let logs = root.path().join("logs");
        for directory in [&memory_dir, &graph_dir, &logs] {
            fs::create_dir(directory).unwrap();
        }
        for path in [&memory_path, &graph_path] {
            let mut database = SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
            sqlx::query("PRAGMA journal_mode=WAL")
                .execute(&mut database)
                .await
                .unwrap();
            sqlx::query("CREATE TABLE records (value TEXT NOT NULL)")
                .execute(&mut database)
                .await
                .unwrap();
            sqlx::query("INSERT INTO records VALUES ('retained')")
                .execute(&mut database)
                .await
                .unwrap();
            database.close().await.unwrap();
        }
        let memory = Arc::new(StateBackupManager::new(
            memory_path.clone(),
            memory_dir.clone(),
            3,
        ));
        let graph = Arc::new(StateBackupManager::new(
            graph_path.clone(),
            graph_dir.clone(),
            3,
        ));
        let storage = crate::storage_budget::StorageBudget::new(
            root.path(),
            &memory_path,
            &graph_path,
            &memory_dir,
            &graph_dir,
            &logs,
            Default::default(),
        )
        .unwrap();
        let limiter: Arc<dyn StorageLimiter> = storage.clone();
        let old = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Default::default(),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .expect("previous pair must exist");
        let pause = crate::sqlite_backup::TestIoPause::new();
        *memory.pair_io_pause.lock().unwrap() = Some(Arc::clone(&pause));
        let task = tokio::spawn(StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Default::default(),
            Arc::clone(&limiter),
        ));
        tokio::time::timeout(Duration::from_secs(15), pause.reached.notified())
            .await
            .unwrap();
        let operation = crate::file_lock::FileLock::for_database(
            &graph_path,
            crate::file_lock::LockKind::Operations,
        )
        .unwrap();
        assert_eq!(storage.status().await.unwrap().reservations, 1);
        assert!(operation.try_exclusive().await.unwrap().is_none());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(storage.status().await.unwrap().reservations, 1);
        assert!(operation.try_exclusive().await.unwrap().is_none());
        pause.release();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if storage.status().await.unwrap().reservations == 0
                    && let Some(guard) = operation.try_exclusive().await.unwrap()
                {
                    drop(guard);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker must release only after the callback returns");
        assert!(old.manifest.exists());
        let pairs = fs::read_dir(&graph_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".pair.json"))
            .count();
        assert_eq!(pairs, 1, "cancelled backup must not publish a new pair");

        async fn write_record(paths: &[&Path], value: &str) {
            for path in paths {
                let mut database =
                    SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                        .await
                        .unwrap();
                sqlx::query("UPDATE records SET value = ?")
                    .bind(value)
                    .execute(&mut database)
                    .await
                    .unwrap();
                database.close().await.unwrap();
            }
        }

        *memory.pair_io_pause.lock().unwrap() = None;
        memory
            .pair_cancel_after_publish
            .store(true, Ordering::Release);
        write_record(&[&memory_path, &graph_path], "published").await;
        let commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recording_limiter: Arc<dyn StorageLimiter> = Arc::new(RecordingLimiter {
            inner: Arc::clone(&limiter),
            commits: Arc::clone(&commits),
            releases: Arc::clone(&releases),
        });
        let error = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Default::default(),
            recording_limiter,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            ClawError::Execution(ref message)
                if message.contains("was published") && message.contains("cancelled")
        ));
        assert!(!claw_api::RuntimeErrorInfo::from_error(&error).retryable);
        assert_eq!(commits.load(Ordering::SeqCst), 1);
        assert_eq!(releases.load(Ordering::SeqCst), 0);
        assert_eq!(storage.status().await.unwrap().reservations, 0);
        let selected = select_latest_pair(&memory, &graph).unwrap().unwrap();
        assert_ne!(selected.pair_manifest_path, old.manifest);
        assert!(old.manifest.exists());
        write_record(&[&memory_path, &graph_path], "later live value").await;
        let restored = StateBackupManager::restore_latest_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(restored.manifest, selected.pair_manifest_path);
        for path in [&memory_path, &graph_path] {
            let mut database =
                SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                    .await
                    .unwrap();
            let (value,): (String,) = sqlx::query_as("SELECT value FROM records")
                .fetch_one(&mut database)
                .await
                .unwrap();
            assert_eq!(value, "published");
            database.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn existing_pair_can_prevent_next_reservation_and_remains_restorable() {
        let root = tempfile::tempdir().unwrap();
        let memory_path = root.path().join("memory.db");
        let graph_path = root.path().join("graph.db");
        let memory_dir = root.path().join("memory-backups");
        let graph_dir = root.path().join("graph-backups");
        let logs = root.path().join("logs");
        for directory in [&memory_dir, &graph_dir, &logs] {
            fs::create_dir(directory).unwrap();
        }
        for (path, value) in [(&memory_path, "memory first"), (&graph_path, "graph first")] {
            let mut database = SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
            for statement in [
                "PRAGMA page_size=4096",
                "PRAGMA journal_mode=WAL",
                "CREATE TABLE records(value TEXT NOT NULL)",
            ] {
                sqlx::query(statement).execute(&mut database).await.unwrap();
            }
            sqlx::query("INSERT INTO records VALUES (?)")
                .bind(value)
                .execute(&mut database)
                .await
                .unwrap();
            database.close().await.unwrap();
            assert!(fs::metadata(path).unwrap().len() <= 16 * 1024);
        }

        let limits = claw_api::budget::StorageLimits {
            memory_db_bytes: 16 * 1024,
            graph_db_bytes: 16 * 1024,
            backup_temp_bytes: 2 * 16 * 1024 + 3 * 256 * 1024 + 8 * 1024,
            ..Default::default()
        };
        limits.validate().unwrap();
        let memory = Arc::new(StateBackupManager::new(
            memory_path.clone(),
            memory_dir.clone(),
            3,
        ));
        let graph = Arc::new(StateBackupManager::new(
            graph_path.clone(),
            graph_dir.clone(),
            3,
        ));
        let storage = crate::storage_budget::StorageBudget::new(
            root.path(),
            &memory_path,
            &graph_path,
            &memory_dir,
            &graph_dir,
            &logs,
            limits,
        )
        .unwrap();
        let limiter: Arc<dyn StorageLimiter> = storage.clone();
        let first = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            limits,
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .expect("first pair must fit");
        let marker = fs::read(&first.manifest).unwrap();
        assert!(first.memory.size_bytes + first.graph.size_bytes > 8 * 1024);
        let before = storage.status().await.unwrap();
        assert!(before.backup_temp_bytes > 8 * 1024);
        assert_eq!(before.reservations, 0);

        for path in [&memory_path, &graph_path] {
            let mut database =
                SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                    .await
                    .unwrap();
            sqlx::query("UPDATE records SET value='later live value'")
                .execute(&mut database)
                .await
                .unwrap();
            database.close().await.unwrap();
        }
        let error = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            limits,
            Arc::clone(&limiter),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ClawError::ResourceLimit(ref message)
            if message.contains("dimension=backups_and_temporary")
                && message.contains("requested_bytes=819200")
                && message.contains("limit_bytes=827392")));
        assert_eq!(storage.status().await.unwrap().reservations, 0);
        assert_eq!(fs::read(&first.manifest).unwrap(), marker);
        assert_eq!(
            hash_file(&first.memory.database).unwrap(),
            first.memory.sha256
        );
        assert_eq!(
            hash_file(&first.graph.database).unwrap(),
            first.graph.sha256
        );
        let selected = select_latest_pair(&memory, &graph).unwrap().unwrap();
        assert_eq!(selected.pair_manifest_path, first.manifest);

        let restored = StateBackupManager::restore_latest_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .expect("first pair must remain restorable");
        assert_eq!(restored.manifest, first.manifest);
        for (path, expected) in [(&memory_path, "memory first"), (&graph_path, "graph first")] {
            let mut database =
                SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                    .await
                    .unwrap();
            let (value,): (String,) = sqlx::query_as("SELECT value FROM records")
                .fetch_one(&mut database)
                .await
                .unwrap();
            assert_eq!(value, expected);
            database.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn readonly_snapshots_work_while_both_databases_hold_write_reservations() {
        let directory = tempfile::tempdir().unwrap();
        let paths = [
            directory.path().join("memory.db"),
            directory.path().join("graph.db"),
        ];
        let mut writers = Vec::new();
        let mut readers = Vec::new();
        let mut competitors = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            let options = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .busy_timeout(Duration::ZERO);
            let mut writer = SqliteConnection::connect_with(&options).await.unwrap();
            let (version,): (String,) = sqlx::query_as("SELECT sqlite_version()")
                .fetch_one(&mut writer)
                .await
                .unwrap();
            assert_eq!(version, "3.51.3");
            sqlx::query("PRAGMA journal_mode=WAL")
                .execute(&mut writer)
                .await
                .unwrap();
            sqlx::query("CREATE TABLE records (value TEXT NOT NULL)")
                .execute(&mut writer)
                .await
                .unwrap();
            sqlx::query("INSERT INTO records (value) VALUES (?)")
                .bind(format!("before-{index}"))
                .execute(&mut writer)
                .await
                .unwrap();
            let reader_options = SqliteConnectOptions::new()
                .filename(path)
                .read_only(true)
                .busy_timeout(Duration::ZERO);
            readers.push(
                SqliteConnection::connect_with(&reader_options)
                    .await
                    .unwrap(),
            );
            competitors.push(SqliteConnection::connect_with(&options).await.unwrap());
            writers.push(writer);
        }
        let (first, second) = writers.split_at_mut(1);
        let first_tx = first[0].begin_with("BEGIN IMMEDIATE").await.unwrap();
        let second_tx = second[0].begin_with("BEGIN IMMEDIATE").await.unwrap();
        for competitor in &mut competitors {
            let result = sqlx::query("INSERT INTO records (value) VALUES ('after')")
                .execute(competitor)
                .await;
            assert!(
                result.is_err(),
                "a competing writer must not enter either snapshot"
            );
        }
        for (index, reader) in readers.iter_mut().enumerate() {
            let output = directory.path().join(format!("copy-{index}.db"));
            sqlx::query("VACUUM INTO ?")
                .bind(output.to_str().unwrap())
                .execute(reader)
                .await
                .unwrap();
            let options = SqliteConnectOptions::new()
                .filename(&output)
                .read_only(true);
            let mut copy = SqliteConnection::connect_with(&options).await.unwrap();
            let (integrity,): (String,) = sqlx::query_as("PRAGMA quick_check")
                .fetch_one(&mut copy)
                .await
                .unwrap();
            let (value,): (String,) = sqlx::query_as("SELECT value FROM records")
                .fetch_one(&mut copy)
                .await
                .unwrap();
            assert_eq!(integrity, "ok");
            assert_eq!(value, format!("before-{index}"));
            copy.close().await.unwrap();
        }
        first_tx.rollback().await.unwrap();
        second_tx.rollback().await.unwrap();
        for connection in competitors.into_iter().chain(readers).chain(writers) {
            connection.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn paired_backup_restores_both_databases_and_requires_reconciliation() {
        let root = tempfile::tempdir().unwrap();
        let memory_path = root.path().join("memory.db");
        let graph_path = root.path().join("graph.db");
        let memory_dir = root.path().join("memory-backups");
        let graph_dir = root.path().join("graph-backups");
        fs::create_dir_all(&memory_dir).unwrap();
        fs::create_dir_all(&graph_dir).unwrap();
        let memory_dir = fs::canonicalize(memory_dir).unwrap();
        let graph_dir = fs::canonicalize(graph_dir).unwrap();
        let media_id = "0123456789abcdef0123456789abcdef";
        let media_bytes = vec![42_u8; 80 * 1024];
        let media_sha256 = format!("{:x}", Sha256::digest(&media_bytes));
        fs::create_dir(root.path().join("media")).unwrap();
        let media_path = root.path().join("media").join(format!("{media_id}.bin"));
        fs::write(&media_path, &media_bytes).unwrap();
        for path in [&memory_path, &graph_path] {
            let mut connection = SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
            sqlx::query("PRAGMA journal_mode=WAL")
                .execute(&mut connection)
                .await
                .unwrap();
            sqlx::query("CREATE TABLE records (value TEXT NOT NULL)")
                .execute(&mut connection)
                .await
                .unwrap();
            sqlx::query("INSERT INTO records VALUES ('before')")
                .execute(&mut connection)
                .await
                .unwrap();
            if path == &graph_path {
                sqlx::query("CREATE TABLE media_objects (id TEXT PRIMARY KEY, mime_type TEXT, length INTEGER, sha256 TEXT, inline_data BLOB)")
                    .execute(&mut connection).await.unwrap();
                sqlx::query("INSERT INTO media_objects VALUES (?, 'image/png', ?, ?, NULL)")
                    .bind(media_id)
                    .bind(media_bytes.len() as i64)
                    .bind(&media_sha256)
                    .execute(&mut connection)
                    .await
                    .unwrap();
            }
            connection.close().await.unwrap();
        }
        let memory = Arc::new(StateBackupManager::new(memory_path.clone(), memory_dir, 3));
        let graph = Arc::new(StateBackupManager::new(graph_path.clone(), graph_dir, 3));
        let logs = root.path().join("logs");
        fs::create_dir(&logs).unwrap();
        let limiter: Arc<dyn StorageLimiter> = crate::storage_budget::StorageBudget::new(
            root.path(),
            &memory_path,
            &graph_path,
            &memory.backup_dir,
            &graph.backup_dir,
            &logs,
            Default::default(),
        )
        .unwrap();
        let operation = crate::file_lock::FileLock::for_database(
            &graph_path,
            crate::file_lock::LockKind::Operations,
        )
        .unwrap();
        let shared = operation.shared().await.unwrap();
        assert!(
            StateBackupManager::create_pair(
                Arc::clone(&memory),
                Arc::clone(&graph),
                Default::default(),
                Arc::clone(&limiter)
            )
            .await
            .unwrap()
            .is_none()
        );
        drop(shared);
        let pair = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Default::default(),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .expect("pair is published");
        assert!(pair.manifest.exists());
        assert!(pair.memory.database.exists());
        assert!(pair.graph.database.exists());
        let pair_manifest: PairedBackupManifest = read_backup_json(&pair.manifest).unwrap();
        assert_eq!(pair_manifest.schema_version, 2);
        assert_eq!(pair_manifest.media.len(), 1);
        let media_copy = pair
            .manifest
            .parent()
            .unwrap()
            .join(format!("state-{}.media/{media_id}.bin", pair_manifest.id));
        assert_eq!(fs::read(&media_copy).unwrap(), media_bytes);
        fs::write(&media_path, b"damaged live media").unwrap();
        assert_eq!(
            fs::read(&media_copy).unwrap(),
            media_bytes,
            "backup must be an independent copy"
        );
        for path in [&memory_path, &graph_path] {
            let mut connection = open_snapshot_connection(path, false).await.unwrap();
            sqlx::query("UPDATE records SET value = 'after'")
                .execute(&mut connection)
                .await
                .unwrap();
            connection.close().await.unwrap();
        }
        let live_hashes = [
            hash_file(&memory_path).unwrap(),
            hash_file(&graph_path).unwrap(),
        ];
        let live_media = fs::read(&media_path).unwrap();
        let assert_unchanged = || {
            assert_eq!(
                [
                    hash_file(&memory_path).unwrap(),
                    hash_file(&graph_path).unwrap()
                ],
                live_hashes,
                "failed restore changed a live database"
            );
            assert_eq!(
                fs::read(&media_path).unwrap(),
                live_media,
                "failed restore changed live media"
            );
            memory.check_recovery_reviews().unwrap();
            graph.check_recovery_reviews().unwrap();
        };
        let mut changed_media = media_bytes.clone();
        changed_media[0] ^= 1;
        for (damaged, expected) in [
            (
                b"damaged backup media".as_slice(),
                "invalid snapshot media file",
            ),
            (changed_media.as_slice(), "snapshot media checksum differs"),
        ] {
            fs::write(&media_copy, damaged).unwrap();
            let error = StateBackupManager::restore_latest_pair(
                memory.clone(),
                graph.clone(),
                limiter.clone(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(error, ClawError::Serialization(ref reason) if reason == expected),
                "{error}"
            );
            assert_unchanged();
        }
        fs::remove_file(&media_copy).unwrap();
        let error =
            StateBackupManager::restore_latest_pair(memory.clone(), graph.clone(), limiter.clone())
                .await
                .unwrap_err();
        assert!(
            matches!(error, ClawError::Io(ref reason) if reason.starts_with("inspect snapshot media:")),
            "{error}"
        );
        assert_unchanged();
        fs::write(&media_copy, &media_bytes).unwrap();
        let manifest_bytes = fs::read(&pair.manifest).unwrap();
        for scenario in [
            "omitted media",
            "changed MIME",
            "changed checksum",
            "legacy omitted media",
        ] {
            let mut invalid = pair_manifest.clone();
            match scenario {
                "omitted media" => invalid.media.clear(),
                "changed MIME" => invalid.media[0].mime_type = "image/jpeg".into(),
                "changed checksum" => {
                    invalid.media[0].sha256 = format!("{:x}", Sha256::digest(&changed_media));
                    fs::write(&media_copy, &changed_media).unwrap();
                }
                "legacy omitted media" => {
                    invalid.schema_version = 1;
                    invalid.media.clear();
                }
                _ => unreachable!(),
            }
            fs::write(&pair.manifest, serde_json::to_vec(&invalid).unwrap()).unwrap();
            let error = StateBackupManager::restore_latest_pair(
                memory.clone(),
                graph.clone(),
                limiter.clone(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(error, ClawError::Serialization(ref reason) if reason == "graph snapshot and media manifest differ"),
                "{scenario}: {error}"
            );
            assert_unchanged();
            fs::write(&media_copy, &media_bytes).unwrap();
        }
        fs::write(&pair.manifest, manifest_bytes).unwrap();
        let restored = StateBackupManager::restore_latest_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .expect("pair restored");
        assert_eq!(restored.manifest, pair.manifest);
        assert_eq!(restored.memory.restored_from, pair.memory.database);
        assert_eq!(restored.graph.restored_from, pair.graph.database);
        assert_eq!(fs::read(&media_path).unwrap(), media_bytes);
        assert!(
            fs::read_dir(media_path.parent().unwrap())
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".preimage"))
        );
        assert!(memory.check_recovery_reviews().is_err());
        assert!(graph.check_recovery_reviews().is_err());
        for path in [&memory_path, &graph_path] {
            let mut connection = open_snapshot_connection(path, true).await.unwrap();
            let (value,): (String,) = sqlx::query_as("SELECT value FROM records")
                .fetch_one(&mut connection)
                .await
                .unwrap();
            assert_eq!(value, "before");
            connection.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn paired_restore_rejects_a_manifest_from_another_generation() {
        let root = tempfile::tempdir().unwrap();
        let memory_path = root.path().join("memory.db");
        let graph_path = root.path().join("graph.db");
        for path in [&memory_path, &graph_path] {
            let mut connection = SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
            sqlx::query("CREATE TABLE records (value TEXT NOT NULL)")
                .execute(&mut connection)
                .await
                .unwrap();
            sqlx::query("INSERT INTO records VALUES ('unchanged')")
                .execute(&mut connection)
                .await
                .unwrap();
            connection.close().await.unwrap();
        }
        let memory = Arc::new(StateBackupManager::new(
            memory_path.clone(),
            root.path().join("memory-backups"),
            3,
        ));
        let graph = Arc::new(StateBackupManager::new(
            graph_path.clone(),
            root.path().join("graph-backups"),
            3,
        ));
        fs::create_dir_all(&memory.backup_dir).unwrap();
        fs::create_dir_all(&graph.backup_dir).unwrap();
        let logs = root.path().join("logs");
        fs::create_dir(&logs).unwrap();
        let limiter: Arc<dyn StorageLimiter> = crate::storage_budget::StorageBudget::new(
            root.path(),
            &memory_path,
            &graph_path,
            &memory.backup_dir,
            &graph.backup_dir,
            &logs,
            Default::default(),
        )
        .unwrap();
        let first = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Default::default(),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .unwrap();
        let second = StateBackupManager::create_pair(
            Arc::clone(&memory),
            Arc::clone(&graph),
            Default::default(),
            Arc::clone(&limiter),
        )
        .await
        .unwrap()
        .unwrap();
        let mut pair: PairedBackupManifest = read_backup_json(&second.manifest).unwrap();
        pair.graph_manifest = first.graph.manifest;
        fs::write(&second.manifest, serde_json::to_vec(&pair).unwrap()).unwrap();
        assert!(
            StateBackupManager::restore_latest_pair(
                Arc::clone(&memory),
                Arc::clone(&graph),
                Arc::clone(&limiter)
            )
            .await
            .is_err()
        );
        memory.check_recovery_reviews().unwrap();
        graph.check_recovery_reviews().unwrap();
        for path in [&memory_path, &graph_path] {
            let mut connection = open_snapshot_connection(path, true).await.unwrap();
            let (value,): (String,) = sqlx::query_as("SELECT value FROM records")
                .fetch_one(&mut connection)
                .await
                .unwrap();
            assert_eq!(value, "unchanged");
            connection.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn valid_backup_restores_corrupt_live_database() {
        let root = std::env::temp_dir().join(format!("claw-backup-test-{}", backup_id()));
        fs::create_dir_all(&root).unwrap();
        let database = root.join("state.db");
        File::create(&database).unwrap();
        let url = format!("sqlite://{}", database.to_string_lossy().replace('\\', "/"));
        let checkpoint = CheckpointManager::new(&url).await.unwrap();
        checkpoint
            .save(&AgentCheckpoint {
                tool_call: None,
                skill_invocations: None,
                version: AGENT_CHECKPOINT_VERSION,
                trace_id: "recover-me".to_string(),
                user_message: "hello".to_string(),
                input_parts: Vec::new(),
                messages: vec![Message {
                    role: Role::User,
                    content: "hello".to_string().into(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                }],
                iteration: 0,
                tool_calls_received: 0,
                phase: AgentCheckpointPhase::BeforeProvider,
                pending_tool_calls: Vec::new(),
                final_response: None,
                saved_at: chrono::Utc::now().to_rfc3339(),
                estimated_tokens: 2,
            })
            .await
            .unwrap();
        let backups = StateBackupManager::new(database.clone(), root.join("backups"), 2);
        let report = backups.create(&checkpoint).await.unwrap();
        assert_eq!(report.sha256.len(), 64);
        let status = backups.status().unwrap();
        assert_eq!(status.available_manifests, 1);
        assert!(status.latest_verified);
        assert_eq!(
            status.latest_sha256.as_deref(),
            Some(report.sha256.as_str())
        );
        checkpoint.close().await;
        drop(checkpoint);

        fs::write(&database, b"not a sqlite database").unwrap();
        let restored = backups.restore_latest().unwrap().unwrap();
        assert_eq!(restored.restored_from, report.database);
        assert!(restored.quarantined_database.unwrap().is_file());
        assert!(backups.check_recovery_reviews().is_err());

        let checkpoint = CheckpointManager::new(&url).await.unwrap();
        checkpoint.quick_check().await.unwrap();
        assert!(checkpoint.load("recover-me").await.unwrap().is_some());
        checkpoint.close().await;
        drop(checkpoint);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn recovery_review_requires_valid_explicit_reconciliation() {
        let root = tempfile::tempdir().unwrap();
        let backup_dir = root.path().join("backups");
        fs::create_dir_all(&backup_dir).unwrap();
        let manager = StateBackupManager::new(root.path().join("state.db"), backup_dir.clone(), 2);
        let manifest = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            created_at: chrono::Utc::now().to_rfc3339(),
            database_file: "state-old.sqlite3".into(),
            size_bytes: 1,
            sha256: "a".repeat(64),
            pair_manifest: None,
        };
        manager
            .write_recovery_review(&backup_dir.join("state-old.manifest.json"), &manifest)
            .unwrap();
        let marker = fs::read_dir(&backup_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("recovery-required-")
            })
            .unwrap();
        let mut review: serde_json::Value =
            serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert!(manager.check_recovery_reviews().is_err());
        fs::write(&marker, b"not json").unwrap();
        assert!(manager.check_recovery_reviews().is_err());
        review["schema_version"] = 2.into();
        fs::write(&marker, serde_json::to_vec(&review).unwrap()).unwrap();
        assert!(manager.check_recovery_reviews().is_err());
        review["schema_version"] = 1.into();
        review["status"] = "reconciled".into();
        review["reconciled_by"] = "operator".into();
        review["reconciliation_note"] = "  ".into();
        fs::write(&marker, serde_json::to_vec(&review).unwrap()).unwrap();
        assert!(manager.check_recovery_reviews().is_err());
        review["reconciliation_note"] = "effects checked against the external system".into();
        fs::write(&marker, serde_json::to_vec(&review).unwrap()).unwrap();
        manager.check_recovery_reviews().unwrap();
        assert!(marker.exists());
    }

    #[test]
    fn retention_never_deletes_manifest_paths_outside_backup_directory() {
        let root = std::env::temp_dir().join(format!("claw-backup-path-test-{}", backup_id()));
        let backup_dir = root.join("backups");
        fs::create_dir_all(&backup_dir).unwrap();
        let victim = root.join("victim.txt");
        fs::write(&victim, b"preserve me").unwrap();

        let manager = StateBackupManager::new(root.join("state.db"), backup_dir.clone(), 1);
        let valid_name = BackupManifest {
            version: BACKUP_MANIFEST_VERSION,
            created_at: String::new(),
            database_file: "state-z.sqlite3".to_string(),
            size_bytes: 0,
            sha256: String::new(),
            pair_manifest: None,
        };
        let traversal = BackupManifest {
            database_file: "../victim.txt".to_string(),
            ..valid_name.clone()
        };
        fs::write(
            backup_dir.join("state-z.manifest.json"),
            serde_json::to_vec(&valid_name).unwrap(),
        )
        .unwrap();
        fs::write(
            backup_dir.join("state-a.manifest.json"),
            serde_json::to_vec(&traversal).unwrap(),
        )
        .unwrap();

        manager.enforce_retention().unwrap();

        assert_eq!(fs::read(&victim).unwrap(), b"preserve me");
        fs::remove_dir_all(root).ok();
    }
}
