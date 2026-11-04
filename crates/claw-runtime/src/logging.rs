//! Bounded diagnostic logging for the shared runtime.
//!
//! Diagnostic logs are deliberately separate from the tamper-evident audit
//! chain and from checkpoint/recovery data.  A small bounded queue keeps
//! logging off request paths; a single writer thread owns the files and
//! performs retention cleanup only for files created by this module.

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use claw_api::{ClawError, Result};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FILE_PREFIX: &str = "claw-diagnostic-";
const FILE_SUFFIX: &str = ".jsonl";
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const WORKER_TICK: Duration = Duration::from_millis(250);

/// One structured, non-audit diagnostic record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeLogEntry {
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
    pub file: String,
}

/// Runtime logging health and retention projection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeLogStatus {
    pub directory: String,
    pub retention_days: u32,
    pub cleanup_interval_hours: u32,
    pub queue_capacity: usize,
    pub dropped_records: u64,
    pub last_cleanup: Option<String>,
    pub last_error: Option<String>,
}

enum LogCommand {
    Record {
        timestamp: DateTime<Utc>,
        level: String,
        target: String,
        message: String,
    },
    Flush(SyncSender<std::result::Result<(), String>>),
    Cleanup(SyncSender<std::result::Result<usize, String>>),
    Shutdown(SyncSender<std::result::Result<(), String>>),
}

struct LogState {
    dropped_records: AtomicU64,
    closed: AtomicBool,
    last_cleanup: Mutex<Option<String>>,
    last_error: Mutex<Option<String>>,
}

/// Lightweight runtime log manager.
pub struct RuntimeLogManager {
    directory: PathBuf,
    retention_days: u32,
    cleanup_interval_hours: u32,
    queue_capacity: usize,
    sender: SyncSender<LogCommand>,
    state: Arc<LogState>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl RuntimeLogManager {
    /// Start a bounded writer and perform one safe retention pass.
    pub fn open(
        directory: PathBuf,
        retention_days: u32,
        cleanup_interval_hours: u32,
        queue_capacity: usize,
    ) -> Result<Arc<Self>> {
        if retention_days == 0 {
            return Err(ClawError::Config(
                "diagnostic log retention must be at least one day".to_string(),
            ));
        }
        if cleanup_interval_hours == 0 {
            return Err(ClawError::Config(
                "diagnostic log cleanup interval must be at least one hour".to_string(),
            ));
        }
        let queue_capacity = queue_capacity.max(64);
        fs::create_dir_all(&directory).map_err(|error| {
            ClawError::Io(format!(
                "create diagnostic log directory {}: {error}",
                directory.display()
            ))
        })?;

        let state = Arc::new(LogState {
            dropped_records: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            last_cleanup: Mutex::new(None),
            last_error: Mutex::new(None),
        });
        if let Err(error) = cleanup_files(&directory, retention_days) {
            set_last_error(&state, error.to_string());
        } else {
            set_last_cleanup(&state);
        }

        let (sender, receiver) = sync_channel(queue_capacity);
        let worker_state = Arc::clone(&state);
        let worker_directory = directory.clone();
        let worker = thread::Builder::new()
            .name("claw-diagnostic-log".to_string())
            .spawn(move || {
                run_writer(
                    worker_directory,
                    retention_days,
                    cleanup_interval_hours,
                    receiver,
                    worker_state,
                );
            })
            .map_err(|error| ClawError::Io(format!("start diagnostic log writer: {error}")))?;

        Ok(Arc::new(Self {
            directory,
            retention_days,
            cleanup_interval_hours,
            queue_capacity,
            sender,
            state,
            worker: Mutex::new(Some(worker)),
        }))
    }

    /// Queue a record without blocking the caller. Full queues are counted and
    /// dropped; request execution must never wait for diagnostic I/O.
    pub fn record(&self, level: &str, target: &str, message: &str) {
        if self.state.closed.load(Ordering::Acquire) {
            return;
        }
        let command = LogCommand::Record {
            timestamp: Utc::now(),
            level: bounded_string(level, 32),
            target: bounded_string(target, 128),
            message: bounded_string(message, MAX_MESSAGE_BYTES),
        };
        match self.sender.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.state.dropped_records.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Flush queued records without blocking the async executor.
    pub async fn flush(&self) -> Result<()> {
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || {
            let (reply, result) = sync_channel(1);
            sender
                .send(LogCommand::Flush(reply))
                .map_err(|_| ClawError::Io("diagnostic log writer stopped".to_string()))?;
            result
                .recv()
                .map_err(|_| {
                    ClawError::Io("diagnostic log flush acknowledgement lost".to_string())
                })?
                .map_err(ClawError::Io)
        })
        .await
        .map_err(|error| ClawError::Io(format!("diagnostic log flush task failed: {error}")))?
    }

    /// Run retention immediately. Only exact `claw-diagnostic-YYYY-MM-DD.jsonl`
    /// files are eligible; audit, backup, checkpoint and unknown files are not.
    pub async fn cleanup_now(&self) -> Result<usize> {
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || {
            let (reply, result) = sync_channel(1);
            sender
                .send(LogCommand::Cleanup(reply))
                .map_err(|_| ClawError::Io("diagnostic log writer stopped".to_string()))?;
            result
                .recv()
                .map_err(|_| {
                    ClawError::Io("diagnostic log cleanup acknowledgement lost".to_string())
                })?
                .map_err(ClawError::Io)
        })
        .await
        .map_err(|error| ClawError::Io(format!("diagnostic log cleanup task failed: {error}")))?
    }

    /// Stop the writer after flushing all accepted records. This is idempotent
    /// and keeps shutdown blocking work off the Tokio worker threads.
    pub async fn shutdown(&self) -> Result<()> {
        if self.state.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let worker = self
            .worker
            .lock()
            .map_err(|_| ClawError::Io("diagnostic log worker lock poisoned".to_string()))?
            .take();
        let sender = self.sender.clone();
        tokio::task::spawn_blocking(move || {
            let (reply, result) = sync_channel(1);
            let send_result = sender.send(LogCommand::Shutdown(reply));
            let worker_result = worker.map(|handle| handle.join());
            if send_result.is_err() {
                return Err(ClawError::Io("diagnostic log writer stopped".to_string()));
            }
            result
                .recv()
                .map_err(|_| {
                    ClawError::Io("diagnostic log shutdown acknowledgement lost".to_string())
                })?
                .map_err(ClawError::Io)?;
            if worker_result.is_some_and(|result| result.is_err()) {
                return Err(ClawError::Io("diagnostic log writer panicked".to_string()));
            }
            Ok(())
        })
        .await
        .map_err(|error| ClawError::Io(format!("diagnostic log shutdown task failed: {error}")))?
    }

    /// Read recent structured diagnostics after flushing the writer.
    pub async fn read(&self, level: Option<String>, limit: usize) -> Result<Vec<RuntimeLogEntry>> {
        self.flush().await?;
        let directory = self.directory.clone();
        let level = level.map(|value| value.to_ascii_lowercase());
        let limit = limit.clamp(1, 1_000);
        tokio::task::spawn_blocking(move || read_entries(&directory, level.as_deref(), limit))
            .await
            .map_err(|error| ClawError::Io(format!("read diagnostic logs task failed: {error}")))?
    }

    #[must_use]
    pub fn status(&self) -> RuntimeLogStatus {
        RuntimeLogStatus {
            directory: self.directory.display().to_string(),
            retention_days: self.retention_days,
            cleanup_interval_hours: self.cleanup_interval_hours,
            queue_capacity: self.queue_capacity,
            dropped_records: self.state.dropped_records.load(Ordering::Relaxed),
            last_cleanup: self
                .state
                .last_cleanup
                .lock()
                .ok()
                .and_then(|value| value.clone()),
            last_error: self
                .state
                .last_error
                .lock()
                .ok()
                .and_then(|value| value.clone()),
        }
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }
}

impl Drop for RuntimeLogManager {
    fn drop(&mut self) {
        if self.state.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let worker = self.worker.get_mut().ok().and_then(Option::take);
        let Some(worker) = worker else {
            return;
        };
        let (reply, result) = sync_channel(1);
        let _ = self.sender.send(LogCommand::Shutdown(reply));
        let _ = result.recv_timeout(Duration::from_secs(2));
        let _ = worker.join();
    }
}

fn run_writer(
    directory: PathBuf,
    retention_days: u32,
    cleanup_interval_hours: u32,
    receiver: Receiver<LogCommand>,
    state: Arc<LogState>,
) {
    let cleanup_interval = Duration::from_secs(u64::from(cleanup_interval_hours) * 3_600);
    let mut next_cleanup = Instant::now() + cleanup_interval;
    let mut current_date = None;
    let mut writer: Option<BufWriter<File>> = None;
    let mut dirty = false;

    loop {
        match receiver.recv_timeout(WORKER_TICK) {
            Ok(LogCommand::Record {
                timestamp,
                level,
                target,
                message,
            }) => {
                let date = timestamp.date_naive();
                if current_date != Some(date) {
                    if let Some(mut current) = writer.take() {
                        let _ = current.flush();
                    }
                    match open_daily_file(&directory, date) {
                        Ok(file) => {
                            writer = Some(BufWriter::new(file));
                            current_date = Some(date);
                        }
                        Err(error) => {
                            set_last_error(&state, error.to_string());
                            current_date = None;
                        }
                    }
                }
                if let Some(current) = writer.as_mut() {
                    let entry = RuntimeLogEntry {
                        timestamp: timestamp.to_rfc3339(),
                        level,
                        target,
                        message,
                        file: file_name(date),
                    };
                    match serde_json::to_vec(&entry)
                        .map_err(|error| std::io::Error::other(error.to_string()))
                        .and_then(|bytes| {
                            current.write_all(&bytes)?;
                            current.write_all(b"\n")
                        }) {
                        Ok(()) => dirty = true,
                        Err(error) => set_last_error(&state, error.to_string()),
                    }
                }
            }
            Ok(LogCommand::Flush(reply)) => {
                let result = flush_writer(&mut writer, dirty);
                dirty = false;
                let _ = reply.send(result.map_err(|error| error.to_string()));
            }
            Ok(LogCommand::Cleanup(reply)) => {
                let result = flush_writer(&mut writer, dirty).and_then(|()| {
                    dirty = false;
                    cleanup_files(&directory, retention_days)
                });
                if result.is_ok() {
                    set_last_cleanup(&state);
                } else if let Err(error) = &result {
                    set_last_error(&state, error.to_string());
                }
                let _ = reply.send(result.map_err(|error| error.to_string()));
                next_cleanup = Instant::now() + cleanup_interval;
            }
            Ok(LogCommand::Shutdown(reply)) => {
                let result = flush_writer(&mut writer, dirty).map_err(|error| error.to_string());
                let _ = reply.send(result);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if dirty {
                    if let Err(error) = flush_writer(&mut writer, true) {
                        set_last_error(&state, error.to_string());
                    } else {
                        dirty = false;
                    }
                }
                if Instant::now() >= next_cleanup {
                    match cleanup_files(&directory, retention_days) {
                        Ok(_) => set_last_cleanup(&state),
                        Err(error) => set_last_error(&state, error.to_string()),
                    }
                    next_cleanup = Instant::now() + cleanup_interval;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn flush_writer(writer: &mut Option<BufWriter<File>>, dirty: bool) -> std::io::Result<()> {
    if dirty && let Some(writer) = writer.as_mut() {
        writer.flush()?;
    }
    Ok(())
}

fn open_daily_file(directory: &Path, date: NaiveDate) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(directory.join(file_name(date)))
}

fn file_name(date: NaiveDate) -> String {
    format!("{FILE_PREFIX}{date}{FILE_SUFFIX}")
}

fn cleanup_files(directory: &Path, retention_days: u32) -> std::io::Result<usize> {
    let cutoff = Utc::now().date_naive() - ChronoDuration::days(i64::from(retention_days));
    let mut removed = 0;
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some(date) = name
            .strip_prefix(FILE_PREFIX)
            .and_then(|value| value.strip_suffix(FILE_SUFFIX))
            .and_then(|value| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        else {
            continue;
        };
        if date < cutoff {
            fs::remove_file(path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn read_entries(
    directory: &Path,
    level: Option<&str>,
    limit: usize,
) -> Result<Vec<RuntimeLogEntry>> {
    let mut files = fs::read_dir(directory)
        .map_err(|error| ClawError::Io(format!("list diagnostic logs: {error}")))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|value| value.to_str())
                .and_then(|name| {
                    name.strip_prefix(FILE_PREFIX)
                        .and_then(|value| value.strip_suffix(FILE_SUFFIX))
                })
                .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
                .is_some()
        })
        .collect::<Vec<_>>();
    files.sort_by(|left, right| right.file_name().cmp(&left.file_name()));

    let mut entries = Vec::with_capacity(limit.min(128));
    for path in files {
        let file = File::open(&path)
            .map_err(|error| ClawError::Io(format!("open diagnostic log: {error}")))?;
        let mut recent = VecDeque::with_capacity(limit.min(128));
        for line in BufReader::new(file).lines() {
            let line =
                line.map_err(|error| ClawError::Io(format!("read diagnostic log: {error}")))?;
            let Ok(entry) = serde_json::from_str::<RuntimeLogEntry>(&line) else {
                continue;
            };
            if level.is_some_and(|wanted| entry.level.to_ascii_lowercase() != wanted) {
                continue;
            }
            if recent.len() == limit {
                recent.pop_front();
            }
            recent.push_back(entry);
        }
        for entry in recent.into_iter().rev() {
            entries.push(entry);
            if entries.len() >= limit {
                return Ok(entries);
            }
        }
    }
    Ok(entries)
}

fn bounded_string(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut result = value
        .char_indices()
        .take_while(|(index, _)| *index < max_bytes.saturating_sub(3))
        .map(|(_, character)| character)
        .collect::<String>();
    result.push_str("...");
    result
}

fn set_last_cleanup(state: &LogState) {
    if let Ok(mut value) = state.last_cleanup.lock() {
        *value = Some(Utc::now().to_rfc3339());
    }
}

fn set_last_error(state: &LogState, error: String) {
    if let Ok(mut value) = state.last_error.lock() {
        *value = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_writer_reads_recent_records_and_excludes_unknown_files() {
        let directory = tempfile::tempdir().expect("temp log directory");
        let manager = RuntimeLogManager::open(directory.path().to_path_buf(), 30, 24, 64)
            .expect("log manager");
        manager.record("info", "test", "hello");
        manager.record("warn", "test", "world");
        let entries = manager
            .read(Some("warn".to_string()), 10)
            .await
            .expect("read logs");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "world");
        std::fs::write(directory.path().join("audit.jsonl"), "must remain").expect("audit");
        manager.cleanup_now().await.expect("cleanup");
        assert!(directory.path().join("audit.jsonl").exists());
    }

    #[test]
    fn cleanup_only_removes_expired_diagnostic_files() {
        let directory = tempfile::tempdir().expect("temp log directory");
        let expired = directory.path().join("claw-diagnostic-2020-01-01.jsonl");
        std::fs::write(&expired, "{}").expect("expired log");
        std::fs::write(directory.path().join("audit.jsonl"), "{}").expect("audit");
        assert_eq!(cleanup_files(directory.path(), 30).expect("cleanup"), 1);
        assert!(!expired.exists());
        assert!(directory.path().join("audit.jsonl").exists());
    }

    #[test]
    fn invalid_retention_is_rejected() {
        let directory = tempfile::tempdir().expect("temp log directory");
        let error = match RuntimeLogManager::open(directory.path().to_path_buf(), 0, 24, 64) {
            Ok(_) => panic!("zero retention must fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("retention"));
    }
}
