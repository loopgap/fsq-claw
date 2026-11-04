//! Versioned, checksummed snapshots for the runtime state database.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claw_api::ClawError;
use claw_memory::SqliteMemory;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::CheckpointManager;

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
}

impl StateBackupManager {
    #[must_use]
    pub fn new(database_path: PathBuf, backup_dir: PathBuf, retention: usize) -> Self {
        Self {
            database_path,
            backup_dir,
            retention: retention.max(1),
            status_cache: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn database_path(&self) -> &Path {
        &self.database_path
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

        self.enforce_retention()?;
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

    /// Restore the newest valid snapshot. Invalid or partial snapshots are
    /// skipped; the damaged live database is quarantined rather than deleted.
    pub fn restore_latest(&self) -> Result<Option<RestoreReport>, ClawError> {
        let Some((manifest_path, manifest, backup_path)) = self.latest_valid()? else {
            return Ok(None);
        };
        let _ = manifest_path;
        let parent = self.database_path.parent().ok_or_else(|| {
            ClawError::Io("state database must have a parent directory".to_string())
        })?;
        fs::create_dir_all(parent)
            .map_err(|error| ClawError::Io(format!("create state directory: {error}")))?;
        let id = backup_id();
        let restore_temp = parent.join(format!(".state-restore-{id}.tmp"));
        copy_synced(&backup_path, &restore_temp)?;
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

        // Old WAL/SHM files belong to the quarantined database. Move them out
        // before publishing the restored image so SQLite can never replay an
        // incompatible WAL against the clean snapshot.
        let mut quarantined_sidecars = Vec::new();
        for suffix in ["wal", "shm"] {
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

        if let Err(error) = rename_with_retry(&restore_temp, &self.database_path) {
            if let Some(quarantine) = &quarantined_database {
                let _ = rename_with_retry(quarantine, &self.database_path);
            }
            restore_sidecars(&quarantined_sidecars);
            let _ = fs::remove_file(&restore_temp);
            return Err(ClawError::Io(format!(
                "activate restored database: {error}"
            )));
        }
        Ok(Some(RestoreReport {
            restored_from: backup_path,
            quarantined_database,
        }))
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
                .and_then(|manifest| self.manifest_database_path(&manifest));
            if let Some(database) = database {
                let _ = fs::remove_file(database);
            }
            let _ = fs::remove_file(manifest_path);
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

fn restore_sidecars(paths: &[(PathBuf, PathBuf)]) {
    for (original, quarantine) in paths.iter().rev() {
        let _ = rename_with_retry(quarantine, original);
    }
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
                version: AGENT_CHECKPOINT_VERSION,
                trace_id: "recover-me".to_string(),
                user_message: "hello".to_string(),
                input_parts: Vec::new(),
                messages: vec![Message {
                    role: Role::User,
                    content: "hello".to_string(),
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

        let checkpoint = CheckpointManager::new(&url).await.unwrap();
        checkpoint.quick_check().await.unwrap();
        assert!(checkpoint.load("recover-me").await.unwrap().is_some());
        checkpoint.close().await;
        drop(checkpoint);
        fs::remove_dir_all(root).ok();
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
