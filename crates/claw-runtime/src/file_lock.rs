//! Cross-process locks for runtime database operations and file replacement.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use claw_api::ClawError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone, Copy)]
pub(crate) enum LockKind {
    Operations,
    Lifecycle,
    Maintenance,
}

#[derive(Clone, Debug)]
pub(crate) struct FileLock {
    path: PathBuf,
}

impl FileLock {
    pub(crate) fn for_database(database: &Path, kind: LockKind) -> Result<Self, ClawError> {
        let database = match std::fs::canonicalize(database) {
            Ok(path) => path,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let parent = database.parent().ok_or_else(|| {
                    ClawError::Io(format!(
                        "database path has no parent: {}",
                        database.display()
                    ))
                })?;
                let parent = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
                let name = database.file_name().ok_or_else(|| {
                    ClawError::Io(format!(
                        "database path has no filename: {}",
                        database.display()
                    ))
                })?;
                let parent = std::fs::canonicalize(parent).map_err(|error| {
                    ClawError::Io(format!(
                        "resolve database directory {}: {error}",
                        parent.display()
                    ))
                })?;
                parent.join(name)
            }
            Err(error) => {
                return Err(ClawError::Io(format!(
                    "resolve database path {}: {error}",
                    database.display()
                )));
            }
        };
        let name = database.file_name().ok_or_else(|| {
            ClawError::Io(format!(
                "database path has no filename: {}",
                database.display()
            ))
        })?;
        let mut lock_name = OsString::from(name);
        lock_name.push(match kind {
            LockKind::Operations => ".claw-operations.lock",
            LockKind::Lifecycle => ".claw-lifecycle.lock",
            LockKind::Maintenance => ".claw-maintenance.lock",
        });
        Ok(Self {
            path: database.with_file_name(lock_name),
        })
    }

    pub(crate) async fn shared(&self) -> Result<File, ClawError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let file = open_lock_file(&path)?;
            match file.try_lock_shared() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    return Err(ClawError::Busy {
                        scope: "database_lock".to_string(),
                        limit: 1,
                        active: 1,
                    });
                }
                Err(TryLockError::Error(error)) => {
                    return Err(ClawError::Io(format!(
                        "acquire shared lock {}: {error}",
                        path.display()
                    )));
                }
            }
            Ok(file)
        })
        .await
        .map_err(|error| ClawError::Io(format!("shared lock task failed: {error}")))?
    }

    pub(crate) async fn try_exclusive(&self) -> Result<Option<File>, ClawError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let file = open_lock_file(&path)?;
            match file.try_lock() {
                Ok(()) => Ok(Some(file)),
                Err(TryLockError::WouldBlock) => Ok(None),
                Err(TryLockError::Error(error)) => Err(ClawError::Io(format!(
                    "acquire exclusive lock {}: {error}",
                    path.display()
                ))),
            }
        })
        .await
        .map_err(|error| ClawError::Io(format!("exclusive lock task failed: {error}")))?
    }
}

/// One in-process and cross-process maintenance operation per data root.
#[derive(Clone)]
pub(crate) struct MaintenanceGate {
    semaphore: Arc<Semaphore>,
    lock: FileLock,
}

/// The lock and permit remain held until the final worker holding this guard
/// actually returns, even if its caller stops waiting.
pub(crate) struct MaintenanceGuard {
    _file: File,
    _permit: OwnedSemaphorePermit,
}

impl MaintenanceGate {
    pub(crate) fn for_database(database: &Path) -> Result<Self, ClawError> {
        Ok(Self {
            semaphore: Arc::new(Semaphore::new(1)),
            lock: FileLock::for_database(database, LockKind::Maintenance)?,
        })
    }

    pub(crate) async fn try_start(&self) -> Result<Option<Arc<MaintenanceGuard>>, ClawError> {
        let Ok(permit) = Arc::clone(&self.semaphore).try_acquire_owned() else {
            return Ok(None);
        };
        let path = self.lock.path.clone();
        tokio::task::spawn_blocking(move || {
            let file = open_lock_file(&path)?;
            match file.try_lock() {
                Ok(()) => Ok(Some(Arc::new(MaintenanceGuard {
                    _file: file,
                    _permit: permit,
                }))),
                Err(TryLockError::WouldBlock) => Ok(None),
                Err(TryLockError::Error(error)) => Err(ClawError::Io(format!(
                    "acquire maintenance lock {}: {error}",
                    path.display()
                ))),
            }
        })
        .await
        .map_err(|error| ClawError::Io(format!("maintenance lock task failed: {error}")))?
    }
}

fn open_lock_file(path: &Path) -> Result<File, ClawError> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| ClawError::Io(format!("open lock file {}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[tokio::test]
    async fn shared_locks_block_exclusive_until_all_handles_close() {
        let directory = tempfile::tempdir().unwrap();
        let lock = FileLock::for_database(
            &directory.path().join("state.sqlite3"),
            LockKind::Operations,
        )
        .unwrap();
        let first = lock.shared().await.unwrap();
        let second = lock.shared().await.unwrap();
        assert!(lock.try_exclusive().await.unwrap().is_none());
        drop(first);
        assert!(lock.try_exclusive().await.unwrap().is_none());
        drop(second);
        assert!(lock.try_exclusive().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn lock_path_uses_canonical_database_directory() {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let direct =
            FileLock::for_database(&directory.path().join("state.sqlite3"), LockKind::Lifecycle)
                .unwrap();
        let aliased = FileLock::for_database(
            &nested.join("..").join("state.sqlite3"),
            LockKind::Lifecycle,
        )
        .unwrap();
        let _guard = direct.shared().await.unwrap();
        assert!(aliased.try_exclusive().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn shared_lock_excludes_another_process() {
        const TEST_PATH: &str = "CLAW_FILE_LOCK_TEST_PATH";
        if let Some(path) = std::env::var_os(TEST_PATH) {
            let lock = FileLock {
                path: PathBuf::from(path),
            };
            assert!(lock.try_exclusive().await.unwrap().is_none());
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        let lock = FileLock::for_database(
            &directory.path().join("state.sqlite3"),
            LockKind::Operations,
        )
        .unwrap();
        let _guard = lock.shared().await.unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "file_lock::tests::shared_lock_excludes_another_process",
            ])
            .env(TEST_PATH, &lock.path)
            .status()
            .unwrap();
        assert!(status.success());
    }
}
