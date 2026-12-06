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
    Execution,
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
            LockKind::Execution => ".claw-execution.lock",
        });
        Ok(Self {
            path: database.with_file_name(lock_name),
        })
    }

    pub(crate) async fn shared(&self) -> Result<File, ClawError> {
        let path = self.path.clone();
        let result = tokio::task::spawn_blocking(move || {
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
        .map_err(|error| ClawError::Io(format!("shared lock task failed: {error}")))?;
        if matches!(&result, Err(ClawError::Busy { .. })) {
            tracing::debug!(lock_file = %self.path.display(), "shared database lock is busy");
        }
        result
    }

    /// Lock an existing file without creating or changing its contents.
    pub(crate) async fn try_exclusive_existing(&self) -> Result<Option<File>, ClawError> {
        #[cfg(not(any(unix, windows)))]
        return Err(ClawError::Io(
            "offline lifecycle locks are unavailable on this platform".into(),
        ));
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let mut options = OpenOptions::new();
            options.read(true);
            // Preserve the existing Windows lock-handle access mode only;
            // no create, truncate or write is performed.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.write(true).share_mode(3); // Read/write sharing, no delete sharing.
            }
            let file = options.open(&path).map_err(|error| {
                ClawError::Io(format!(
                    "open existing lock file {}: {error}",
                    path.display()
                ))
            })?;
            match file.try_lock() {
                Ok(()) => Ok(Some(file)),
                Err(TryLockError::WouldBlock) => Ok(None),
                Err(TryLockError::Error(error)) => Err(ClawError::Io(format!(
                    "acquire existing exclusive lock {}: {error}",
                    path.display()
                ))),
            }
        })
        .await
        .map_err(|error| ClawError::Io(format!("existing lock task failed: {error}")))?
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

    #[cfg(unix)]
    fn isolate_lock_test(test_name: &str) -> bool {
        const CHILD_TEST: &str = "CLAW_ISOLATED_FILE_LOCK_TEST";
        if std::env::var_os(CHILD_TEST).as_deref() == Some(std::ffi::OsStr::new(test_name)) {
            return false;
        }
        // Open test locks after exec, so unrelated test forks cannot inherit them.
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env(CHILD_TEST, test_name)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated lock test failed: {output:?}"
        );
        let expected_test = format!("test {test_name} ... ok");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.lines().any(|line| line == expected_test),
            "isolated lock test did not execute: {stdout:?}"
        );
        true
    }

    #[tokio::test]
    async fn busy_shared_lock_reports_its_path_in_the_original_task_context() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tracing::instrument::{Instrument, WithSubscriber};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Metadata, Subscriber};

        #[derive(Default)]
        struct LockDiagnostics {
            entered: AtomicBool,
            paths: Mutex<Vec<(bool, String)>>,
        }
        impl Subscriber for LockDiagnostics {
            fn enabled(&self, _: &Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, attributes: &Attributes<'_>) -> Id {
                assert_eq!(attributes.metadata().name(), "original_task");
                attributes.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        if field.name() == "run_id" {
                            assert_eq!(format!("{value:?}"), "\"lock-owner\"");
                        }
                    },
                );
                Id::from_u64(1)
            }
            fn record(&self, span: &Id, _: &Record<'_>) {
                assert_eq!(span, &Id::from_u64(1));
            }
            fn record_follows_from(&self, span: &Id, follows: &Id) {
                assert_eq!(span, &Id::from_u64(1));
                assert_eq!(follows, &Id::from_u64(1));
            }
            fn event(&self, event: &Event<'_>) {
                event.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        if field.name() == "lock_file" {
                            self.paths
                                .lock()
                                .unwrap()
                                .push((self.entered.load(Ordering::SeqCst), format!("{value:?}")));
                        }
                    },
                );
            }
            fn enter(&self, _: &Id) {
                self.entered.store(true, Ordering::SeqCst);
            }
            fn exit(&self, _: &Id) {
                self.entered.store(false, Ordering::SeqCst);
            }
        }

        #[cfg(unix)]
        if isolate_lock_test(
            "file_lock::tests::busy_shared_lock_reports_its_path_in_the_original_task_context",
        ) {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let lock = FileLock::for_database(
            &directory.path().join("state.sqlite3"),
            LockKind::Operations,
        )
        .unwrap();
        let diagnostics = Arc::new(LockDiagnostics::default());
        let dispatch = tracing::Dispatch::new(diagnostics.clone());
        let span = tracing::dispatcher::with_default(&dispatch, || {
            tracing::info_span!("original_task", run_id = "lock-owner")
        });
        let exclusive = lock.try_exclusive().await.unwrap().unwrap();
        let result = lock
            .shared()
            .instrument(span.clone())
            .with_subscriber(dispatch.clone())
            .await;
        assert!(matches!(
            result,
            Err(ClawError::Busy { ref scope, limit: 1, active: 1 }) if scope == "database_lock"
        ));
        assert!(lock.try_exclusive().await.unwrap().is_none());
        drop(exclusive);
        let shared = lock
            .shared()
            .instrument(span)
            .with_subscriber(dispatch)
            .await
            .unwrap();
        drop(shared);
        assert_eq!(
            *diagnostics.paths.lock().unwrap(),
            [(true, lock.path.display().to_string())]
        );
    }

    #[tokio::test]
    async fn existing_exclusive_lock_never_creates_and_respects_shared_owner() {
        #[cfg(unix)]
        if isolate_lock_test(
            "file_lock::tests::existing_exclusive_lock_never_creates_and_respects_shared_owner",
        ) {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let lock =
            FileLock::for_database(&root.path().join("memory.db"), LockKind::Lifecycle).unwrap();
        assert!(lock.try_exclusive_existing().await.is_err());
        assert!(!lock.path.exists());
        let shared = lock.shared().await.unwrap();
        let before = std::fs::metadata(&lock.path).unwrap();
        assert!(lock.try_exclusive_existing().await.unwrap().is_none());
        drop(shared);
        let exclusive = lock.try_exclusive_existing().await.unwrap().unwrap();
        assert!(lock.try_exclusive().await.unwrap().is_none());
        drop(exclusive);
        let after = std::fs::metadata(&lock.path).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    }

    #[tokio::test]
    async fn shared_locks_block_exclusive_until_all_handles_close() {
        #[cfg(unix)]
        if isolate_lock_test(
            "file_lock::tests::shared_locks_block_exclusive_until_all_handles_close",
        ) {
            return;
        }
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
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "file_lock::tests::shared_lock_excludes_another_process",
            ])
            .env(TEST_PATH, &lock.path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
