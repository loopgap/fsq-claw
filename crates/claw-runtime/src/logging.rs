//! Bounded diagnostic logging for the shared runtime.
//!
//! Diagnostic logs are deliberately separate from the tamper-evident audit
//! chain and from checkpoint/recovery data.  A small bounded queue keeps
//! logging off request paths; a single writer thread owns the files and
//! performs retention cleanup only for files created by this module.

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use claw_api::storage_budget::{StorageClass, StorageDemand, StorageLimiter, StorageReservation};
use claw_api::{ClawError, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FILE_PREFIX: &str = "claw-diagnostic-";
const FILE_SUFFIX: &str = ".jsonl";
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const LOG_READ_CHUNK_BYTES: usize = 8 * 1024;
// Includes worst-case JSON escaping of the bounded message and identity fields.
const MAX_LOG_LINE_BYTES: usize = 128 * 1024;
const LOG_BATCH_RECORDS: usize = 16;
const WORKER_TICK: Duration = Duration::from_millis(250);

/// One structured, non-audit diagnostic record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeLogEntry {
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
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
        run_id: Option<String>,
        trace_id: Option<String>,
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
        Self::open_inner(
            directory,
            retention_days,
            cleanup_interval_hours,
            queue_capacity,
            None,
        )
    }

    /// Start the writer with the shared logs and audit storage limit.
    pub fn open_with_limiter(
        directory: PathBuf,
        retention_days: u32,
        cleanup_interval_hours: u32,
        queue_capacity: usize,
        limiter: Arc<dyn StorageLimiter>,
    ) -> Result<Arc<Self>> {
        Self::open_inner(
            directory,
            retention_days,
            cleanup_interval_hours,
            queue_capacity,
            Some(limiter),
        )
    }

    fn open_inner(
        directory: PathBuf,
        retention_days: u32,
        cleanup_interval_hours: u32,
        queue_capacity: usize,
        limiter: Option<Arc<dyn StorageLimiter>>,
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
                    limiter,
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
        self.record_for_run(level, target, message, None, None);
    }

    /// Queue a bounded diagnostic record associated with its original run.
    pub fn record_for_run(
        &self,
        level: &str,
        target: &str,
        message: &str,
        run_id: Option<&str>,
        trace_id: Option<&str>,
    ) {
        if self.state.closed.load(Ordering::Acquire) {
            return;
        }
        let command = LogCommand::Record {
            timestamp: Utc::now(),
            level: bounded_string(level, 32),
            target: bounded_string(target, 128),
            message: bounded_string(message, MAX_MESSAGE_BYTES),
            run_id: run_id.map(|value| bounded_string(value, 128)),
            trace_id: trace_id.map(|value| bounded_string(value, 128)),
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
    limiter: Option<Arc<dyn StorageLimiter>>,
) {
    let cleanup_interval = Duration::from_secs(u64::from(cleanup_interval_hours) * 3_600);
    let mut next_cleanup = Instant::now() + cleanup_interval;
    let mut current_date = None;
    let mut writer: Option<BufWriter<File>> = None;
    let mut dirty = false;
    let mut pending_commits: Vec<Box<dyn StorageReservation>> = Vec::new();
    let mut pending_releases: Vec<Box<dyn StorageReservation>> = Vec::new();
    let mut pending_command = None;

    loop {
        retry_log_commits(&mut pending_commits, &state);
        retry_log_releases(&mut pending_releases, &state);
        let command = pending_command
            .take()
            .map(Ok)
            .unwrap_or_else(|| receiver.recv_timeout(WORKER_TICK));
        match command {
            Ok(command @ LogCommand::Record { timestamp, .. }) => {
                let date = timestamp.date_naive();
                let mut command = command;
                let deadline = Instant::now()
                    + if limiter.is_some() {
                        WORKER_TICK
                    } else {
                        Duration::ZERO
                    };
                let mut bytes = Vec::new();
                let mut record_count = 0;
                for index in 0..LOG_BATCH_RECORDS {
                    let LogCommand::Record {
                        timestamp,
                        level,
                        target,
                        message,
                        run_id,
                        trace_id,
                    } = command
                    else {
                        pending_command = Some(command);
                        break;
                    };
                    let entry = RuntimeLogEntry {
                        timestamp: timestamp.to_rfc3339(),
                        level,
                        target,
                        message,
                        file: file_name(date),
                        run_id,
                        trace_id,
                    };
                    match serde_json::to_vec(&entry) {
                        Ok(record) => {
                            bytes.extend_from_slice(&record);
                            bytes.push(b'\n');
                            record_count += 1;
                        }
                        Err(error) => {
                            state.dropped_records.fetch_add(1, Ordering::Relaxed);
                            set_last_error(&state, error.to_string());
                        }
                    }
                    if index + 1 == LOG_BATCH_RECORDS || bytes.len() >= MAX_LOG_LINE_BYTES {
                        break;
                    }
                    // Bound batching by one tick; control commands and dates stay ordered.
                    match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(next @ LogCommand::Record { timestamp, .. })
                            if timestamp.date_naive() == date =>
                        {
                            command = next;
                        }
                        Ok(next) => {
                            pending_command = Some(next);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if record_count == 0 {
                    continue;
                }
                let mut reservation = match &limiter {
                    Some(limiter) => {
                        let bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                        match limiter.reserve_blocking(&[StorageDemand {
                            class: StorageClass::LogsAndAudit,
                            bytes,
                        }]) {
                            Ok(reservation) => Some(reservation),
                            Err(error) => {
                                state
                                    .dropped_records
                                    .fetch_add(record_count, Ordering::Relaxed);
                                set_last_error(&state, error.to_string());
                                continue;
                            }
                        }
                    }
                    None => None,
                };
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
                            state
                                .dropped_records
                                .fetch_add(record_count, Ordering::Relaxed);
                            if let Some(mut reservation) = reservation.take()
                                && let Err(error) = reservation.release_blocking()
                            {
                                set_last_error(&state, error.to_string());
                                pending_releases.push(reservation);
                            }
                            continue;
                        }
                    }
                }
                if let Some(current) = writer.as_mut() {
                    let result = current.write_all(&bytes).and_then(|()| {
                        if reservation.is_some() {
                            current.flush()
                        } else {
                            Ok(())
                        }
                    });
                    match result {
                        Ok(()) => {
                            dirty = reservation.is_none();
                            if let Some(mut reservation) = reservation
                                && let Err(error) = reservation.commit_blocking()
                            {
                                set_last_error(&state, error.to_string());
                                pending_commits.push(reservation);
                            }
                        }
                        Err(error) => {
                            set_last_error(&state, error.to_string());
                            state
                                .dropped_records
                                .fetch_add(record_count, Ordering::Relaxed);
                            // Closing the buffer may attempt a final flush. The
                            // reservation remains held through that attempt;
                            // an unknown partial write is never released.
                            drop(writer.take());
                            current_date = None;
                            dirty = false;
                        }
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
                retry_log_commits(&mut pending_commits, &state);
                retry_log_releases(&mut pending_releases, &state);
                let result = flush_writer(&mut writer, dirty)
                    .map_err(|error| error.to_string())
                    .and_then(|()| {
                        if pending_commits.is_empty() && pending_releases.is_empty() {
                            Ok(())
                        } else {
                            Err("diagnostic log storage settlement remains pending".to_string())
                        }
                    });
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

fn retry_log_commits(pending: &mut Vec<Box<dyn StorageReservation>>, state: &LogState) {
    let mut index = 0;
    while index < pending.len() {
        match pending[index].commit_blocking() {
            Ok(()) => {
                drop(pending.swap_remove(index));
            }
            Err(error) => {
                set_last_error(state, error.to_string());
                index += 1;
            }
        }
    }
}

fn retry_log_releases(pending: &mut Vec<Box<dyn StorageReservation>>, state: &LogState) {
    let mut index = 0;
    while index < pending.len() {
        match pending[index].release_blocking() {
            Ok(()) => {
                drop(pending.swap_remove(index));
            }
            Err(error) => {
                set_last_error(state, error.to_string());
                index += 1;
            }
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
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| ClawError::Io(format!("list diagnostic log entry: {error}")))?
        .into_iter()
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
        let mut file = File::open(&path)
            .map_err(|error| ClawError::Io(format!("open diagnostic log: {error}")))?;
        entries.extend(read_recent_entries(
            &mut file,
            level,
            limit - entries.len(),
        )?);
        if entries.len() >= limit {
            return Ok(entries);
        }
    }
    Ok(entries)
}

fn read_recent_entries(
    reader: &mut (impl Read + Seek),
    level: Option<&str>,
    limit: usize,
) -> Result<Vec<RuntimeLogEntry>> {
    let mut entries = Vec::with_capacity(limit.min(128));
    if limit == 0 {
        return Ok(entries);
    }
    let mut offset = reader
        .seek(SeekFrom::End(0))
        .map_err(|error| ClawError::Io(format!("seek diagnostic log: {error}")))?;
    let mut chunk = [0_u8; LOG_READ_CHUNK_BYTES];
    let mut line = Vec::new();
    while offset > 0 {
        let count = usize::try_from(offset.min(LOG_READ_CHUNK_BYTES as u64))
            .map_err(|error| ClawError::Io(format!("diagnostic log offset: {error}")))?;
        offset -= count as u64;
        reader
            .seek(SeekFrom::Start(offset))
            .and_then(|_| reader.read_exact(&mut chunk[..count]))
            .map_err(|error| ClawError::Io(format!("read diagnostic log tail: {error}")))?;
        for byte in chunk[..count].iter().rev() {
            if *byte == b'\n' {
                append_recent_entry(&mut line, level, &mut entries)?;
                if entries.len() >= limit {
                    return Ok(entries);
                }
            } else {
                if line.len() >= MAX_LOG_LINE_BYTES {
                    return Err(ClawError::Io(
                        "diagnostic log record exceeds the byte limit".into(),
                    ));
                }
                line.push(*byte);
            }
        }
    }
    append_recent_entry(&mut line, level, &mut entries)?;
    Ok(entries)
}

fn append_recent_entry(
    reversed_line: &mut Vec<u8>,
    level: Option<&str>,
    entries: &mut Vec<RuntimeLogEntry>,
) -> Result<()> {
    reversed_line.reverse();
    let text = std::str::from_utf8(reversed_line)
        .map_err(|error| ClawError::Io(format!("diagnostic log is not UTF-8: {error}")))?;
    if let Ok(entry) = serde_json::from_str::<RuntimeLogEntry>(text)
        && level.is_none_or(|wanted| entry.level.eq_ignore_ascii_case(wanted))
    {
        entries.push(entry);
    }
    reversed_line.clear();
    Ok(())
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
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct CommitState {
        fail_next: AtomicBool,
        fail_reservation: AtomicBool,
        demands: Mutex<Vec<u64>>,
        unfinished_drops: AtomicUsize,
        successful_commits: AtomicUsize,
    }

    #[derive(Default)]
    struct CommitLimiter(Arc<CommitState>);

    struct CommitReservation {
        state: Arc<CommitState>,
        finished: bool,
    }

    impl Drop for CommitReservation {
        fn drop(&mut self) {
            if !self.finished {
                self.state.unfinished_drops.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    #[async_trait::async_trait]
    impl StorageReservation for CommitReservation {
        async fn commit(&mut self) -> Result<()> {
            self.commit_blocking()
        }
        async fn release(&mut self) -> Result<()> {
            self.release_blocking()
        }
        fn commit_blocking(&mut self) -> Result<()> {
            if self.state.fail_next.swap(false, Ordering::SeqCst) {
                return Err(ClawError::Busy {
                    scope: "test_storage".to_string(),
                    limit: 1,
                    active: 1,
                });
            }
            self.finished = true;
            self.state.successful_commits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn release_blocking(&mut self) -> Result<()> {
            self.finished = true;
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl StorageLimiter for CommitLimiter {
        async fn reserve(&self, demands: &[StorageDemand]) -> Result<Box<dyn StorageReservation>> {
            self.reserve_blocking(demands)
        }
        fn reserve_blocking(
            &self,
            demands: &[StorageDemand],
        ) -> Result<Box<dyn StorageReservation>> {
            assert_eq!(demands.len(), 1);
            assert_eq!(demands[0].class, StorageClass::LogsAndAudit);
            self.0.demands.lock().unwrap().push(demands[0].bytes);
            if self.0.fail_reservation.swap(false, Ordering::SeqCst) {
                return Err(ClawError::ResourceLimit(
                    "diagnostic fixture is full".into(),
                ));
            }
            Ok(Box::new(CommitReservation {
                state: Arc::clone(&self.0),
                finished: false,
            }))
        }
    }

    fn test_log_state() -> Arc<LogState> {
        Arc::new(LogState {
            dropped_records: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            last_cleanup: Mutex::new(None),
            last_error: Mutex::new(None),
        })
    }

    #[test]
    fn queued_logs_share_reservation_and_keep_flush_and_date_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let limiter = Arc::new(CommitLimiter::default());
        let state = test_log_state();
        let (sender, receiver) = sync_channel(16);
        let timestamp = Utc::now();
        let tomorrow = timestamp + ChronoDuration::days(1);
        let record = |timestamp, message: &str| LogCommand::Record {
            timestamp,
            level: "info".into(),
            target: "fixture".into(),
            message: message.into(),
            run_id: Some("original-run".into()),
            trace_id: Some("original-trace".into()),
        };
        for index in 0..4 {
            sender
                .send(record(timestamp, &format!("queued-{index}")))
                .unwrap();
        }
        let (flush, flushed) = sync_channel(1);
        sender.send(LogCommand::Flush(flush)).unwrap();
        sender.send(record(timestamp, "after-flush")).unwrap();
        sender.send(record(tomorrow, "next-day")).unwrap();
        let (shutdown, stopped) = sync_channel(1);
        sender.send(LogCommand::Shutdown(shutdown)).unwrap();
        run_writer(
            directory.path().to_path_buf(),
            30,
            24,
            receiver,
            state.clone(),
            Some(limiter.clone()),
        );
        assert_eq!(flushed.recv().unwrap(), Ok(()));
        assert_eq!(stopped.recv().unwrap(), Ok(()));
        let today_bytes =
            fs::read(directory.path().join(file_name(timestamp.date_naive()))).unwrap();
        let tomorrow_bytes =
            fs::read(directory.path().join(file_name(tomorrow.date_naive()))).unwrap();
        let lines = today_bytes
            .split_inclusive(|byte| *byte == b'\n')
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 5);
        let expected_demands = vec![
            lines[..4].iter().map(|line| line.len() as u64).sum(),
            lines[4].len() as u64,
            tomorrow_bytes.len() as u64,
        ];
        assert_eq!(*limiter.0.demands.lock().unwrap(), expected_demands);
        let entries = lines
            .iter()
            .map(|line| serde_json::from_slice::<RuntimeLogEntry>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.message.as_str())
                .collect::<Vec<_>>(),
            [
                "queued-0",
                "queued-1",
                "queued-2",
                "queued-3",
                "after-flush"
            ]
        );
        assert!(
            entries
                .iter()
                .all(|entry| entry.run_id.as_deref() == Some("original-run")
                    && entry.trace_id.as_deref() == Some("original-trace"))
        );
        assert_eq!(limiter.0.successful_commits.load(Ordering::SeqCst), 3);
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        assert_eq!(state.dropped_records.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn spaced_logs_share_reservation_and_flush_without_a_control_command() {
        let directory = tempfile::tempdir().unwrap();
        let limiter = Arc::new(CommitLimiter::default());
        let state = test_log_state();
        let (sender, receiver) = sync_channel(0);
        let worker = {
            let directory = directory.path().to_path_buf();
            let limiter = limiter.clone();
            let state = state.clone();
            thread::spawn(move || run_writer(directory, 30, 24, receiver, state, Some(limiter)))
        };
        let timestamp = Utc::now();
        let record = |message: &str| LogCommand::Record {
            timestamp,
            level: "info".into(),
            target: "fixture".into(),
            message: message.into(),
            run_id: None,
            trace_id: None,
        };
        // The rendezvous channel ensures the writer has received the first record.
        sender.send(record("first")).unwrap();
        thread::sleep(Duration::from_millis(20));
        sender.send(record("second")).unwrap();
        let (flush, flushed) = sync_channel(1);
        sender.send(LogCommand::Flush(flush)).unwrap();
        let flush_result = flushed.recv().unwrap();
        sender.send(record("automatic")).unwrap();
        let deadline = Instant::now() + WORKER_TICK * 4;
        while limiter.0.successful_commits.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let automatic_commits = limiter.0.successful_commits.load(Ordering::SeqCst);
        let (shutdown, stopped) = sync_channel(1);
        sender.send(LogCommand::Shutdown(shutdown)).unwrap();
        let shutdown_result = stopped.recv().unwrap();
        worker.join().unwrap();

        assert_eq!(flush_result, Ok(()));
        assert_eq!(shutdown_result, Ok(()));
        assert_eq!(automatic_commits, 2);
        let written = fs::read(directory.path().join(file_name(timestamp.date_naive()))).unwrap();
        let lines = written
            .split_inclusive(|byte| *byte == b'\n')
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            *limiter.0.demands.lock().unwrap(),
            [
                lines[..2].iter().map(|line| line.len() as u64).sum(),
                lines[2].len() as u64,
            ]
        );
        let records = lines
            .iter()
            .map(|line| serde_json::from_slice::<RuntimeLogEntry>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            records
                .iter()
                .map(|entry| entry.message.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "automatic"]
        );
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        assert_eq!(state.dropped_records.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rejected_log_batch_counts_all_records_and_keeps_next_flush_group() {
        let directory = tempfile::tempdir().unwrap();
        let limiter = Arc::new(CommitLimiter::default());
        limiter.0.fail_reservation.store(true, Ordering::SeqCst);
        let state = test_log_state();
        let (sender, receiver) = sync_channel(16);
        let timestamp = Utc::now();
        for index in 0..4 {
            sender
                .send(LogCommand::Record {
                    timestamp,
                    level: "info".into(),
                    target: "fixture".into(),
                    message: format!("rejected-{index}"),
                    run_id: None,
                    trace_id: None,
                })
                .unwrap();
        }
        let (flush, flushed) = sync_channel(1);
        sender.send(LogCommand::Flush(flush)).unwrap();
        sender
            .send(LogCommand::Record {
                timestamp,
                level: "info".into(),
                target: "fixture".into(),
                message: "next-group".into(),
                run_id: None,
                trace_id: None,
            })
            .unwrap();
        let (shutdown, stopped) = sync_channel(1);
        sender.send(LogCommand::Shutdown(shutdown)).unwrap();
        run_writer(
            directory.path().to_path_buf(),
            30,
            24,
            receiver,
            state.clone(),
            Some(limiter.clone()),
        );
        assert_eq!(flushed.recv().unwrap(), Ok(()));
        assert_eq!(stopped.recv().unwrap(), Ok(()));
        assert_eq!(state.dropped_records.load(Ordering::SeqCst), 4);
        assert_eq!(
            read_entries(directory.path(), None, 10)
                .unwrap()
                .iter()
                .map(|entry| entry.message.as_str())
                .collect::<Vec<_>>(),
            ["next-group"]
        );
        assert_eq!(limiter.0.successful_commits.load(Ordering::SeqCst), 1);
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        assert!(
            state
                .last_error
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|message| message.contains("fixture is full"))
        );
    }

    #[test]
    fn escaped_log_batch_reserves_exact_bytes_with_a_bounded_buffer() {
        let directory = tempfile::tempdir().unwrap();
        let limiter = Arc::new(CommitLimiter::default());
        let state = test_log_state();
        let (sender, receiver) = sync_channel(16);
        let timestamp = Utc::now();
        let message = "\0".repeat(MAX_MESSAGE_BYTES);
        for _ in 0..8 {
            sender
                .send(LogCommand::Record {
                    timestamp,
                    level: "info".into(),
                    target: "fixture".into(),
                    message: message.clone(),
                    run_id: None,
                    trace_id: None,
                })
                .unwrap();
        }
        let (shutdown, stopped) = sync_channel(1);
        sender.send(LogCommand::Shutdown(shutdown)).unwrap();
        run_writer(
            directory.path().to_path_buf(),
            30,
            24,
            receiver,
            state.clone(),
            Some(limiter.clone()),
        );
        assert_eq!(stopped.recv().unwrap(), Ok(()));
        let written = fs::read(directory.path().join(file_name(timestamp.date_naive()))).unwrap();
        let demands = limiter.0.demands.lock().unwrap();
        assert!(demands.iter().all(|bytes| *bytes <= 256 * 1024));
        assert_eq!(demands.iter().sum::<u64>(), written.len() as u64);
        let records = read_entries(directory.path(), None, 8).unwrap();
        assert_eq!(records.len(), 8);
        assert!(records.iter().all(|entry| entry.message == message));
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        assert_eq!(state.dropped_records.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn log_writer_retries_settlement_without_losing_or_rewriting_record() {
        let directory = tempfile::tempdir().unwrap();
        let limiter = Arc::new(CommitLimiter::default());
        limiter.0.fail_next.store(true, Ordering::SeqCst);
        let manager = RuntimeLogManager::open_with_limiter(
            directory.path().to_path_buf(),
            30,
            24,
            64,
            limiter.clone(),
        )
        .unwrap();
        manager.record("info", "test", "one record");
        manager.flush().await.unwrap();
        assert_eq!(limiter.0.unfinished_drops.load(Ordering::SeqCst), 0);
        assert_eq!(limiter.0.successful_commits.load(Ordering::SeqCst), 1);
        let records = manager.read(None, 10).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].message, "one record");
        manager.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn audit_and_diagnostics_share_the_limit_and_report_rejection() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let memory = root.join("memory.db");
        let graph = root.join("graph.db");
        fs::write(&memory, []).unwrap();
        fs::write(&graph, []).unwrap();
        for name in ["memory-backups", "graph-backups", "logs"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let mib = 1024 * 1024;
        let limits = claw_api::StorageLimits {
            volume_bytes: 16 * mib,
            memory_db_bytes: mib,
            graph_db_bytes: mib,
            wal_soft_bytes: mib,
            wal_reserve_bytes: mib,
            wal_per_database_soft_bytes: mib,
            wal_per_database_hard_bytes: 2 * mib,
            backup_temp_bytes: 4 * mib,
            logs_bytes: 16 * 1024,
            reserve_bytes: 2 * mib,
            max_dedup_entries: 32,
            ..claw_api::StorageLimits::default()
        };
        let limiter = crate::storage_budget::StorageBudget::new(
            root,
            &memory,
            &graph,
            &root.join("memory-backups"),
            &root.join("graph-backups"),
            &root.join("logs"),
            limits,
        )
        .unwrap();
        let audit = claw_tools::AuditLogger::new_with_limiter(
            root.join("logs/audit.jsonl"),
            limiter.clone(),
        )
        .unwrap();
        let audit_entry = || claw_tools::AuditEntry {
            timestamp: Utc::now(),
            tool: "fixture".to_string(),
            action: "check".to_string(),
            input_hash: claw_tools::hash_input("fixture"),
            success: true,
            duration_ms: 0,
            error: None,
        };
        audit.log(&audit_entry()).unwrap();
        let logs =
            RuntimeLogManager::open_with_limiter(root.join("logs"), 30, 24, 64, limiter).unwrap();
        logs.record("info", "test", &"x".repeat(10_000));
        logs.flush().await.unwrap();
        assert_eq!(logs.status().dropped_records, 0);
        logs.record("info", "test", &"y".repeat(8_000));
        logs.flush().await.unwrap();
        let status = logs.status();
        assert_eq!(status.dropped_records, 1);
        assert!(status.last_error.is_some());
        assert!(matches!(
            audit.log(&audit_entry()),
            Err(ClawError::ResourceLimit(_))
        ));
        logs.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn bounded_writer_reads_recent_records_and_excludes_unknown_files() {
        let directory = tempfile::tempdir().expect("temp log directory");
        let manager = RuntimeLogManager::open(directory.path().to_path_buf(), 30, 24, 64)
            .expect("log manager");
        manager.record("info", "test", "hello");
        manager.record_for_run(
            "warn",
            "test",
            "world",
            Some("run-original"),
            Some("trace-original"),
        );
        let entries = manager
            .read(Some("warn".to_string()), 10)
            .await
            .expect("read logs");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "world");
        assert_eq!(entries[0].run_id.as_deref(), Some("run-original"));
        assert_eq!(entries[0].trace_id.as_deref(), Some("trace-original"));
        std::fs::write(directory.path().join("audit.jsonl"), "must remain").expect("audit");
        manager.cleanup_now().await.expect("cleanup");
        assert!(directory.path().join("audit.jsonl").exists());
    }

    #[test]
    fn latest_log_page_does_not_read_the_whole_file() {
        struct CountedReader {
            cursor: std::io::Cursor<Vec<u8>>,
            bytes_read: usize,
        }
        impl Read for CountedReader {
            fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
                let count = self.cursor.read(output)?;
                self.bytes_read += count;
                Ok(count)
            }
        }
        impl Seek for CountedReader {
            fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
                self.cursor.seek(position)
            }
        }
        let mut bytes = Vec::new();
        for index in 0..20_000 {
            let entry = serde_json::json!({
                "timestamp": "2026-11-18T00:00:00Z", "level": "info", "target": "test",
                "message": format!("record-{index}"), "file": "claw-diagnostic-2026-11-18.jsonl"
            });
            bytes.extend(serde_json::to_vec(&entry).unwrap());
            bytes.push(b'\n');
        }
        let mut reader = CountedReader {
            cursor: std::io::Cursor::new(bytes),
            bytes_read: 0,
        };
        let entries = read_recent_entries(&mut reader, None, 1).unwrap();
        assert_eq!(entries[0].message, "record-19999");
        assert!(reader.bytes_read <= LOG_READ_CHUNK_BYTES);
        assert!(entries[0].run_id.is_none());
    }

    #[test]
    fn log_tail_preserves_utf8_and_filters_across_chunks() {
        let mut bytes = Vec::new();
        for (level, message) in [
            ("warn", "first".to_string()),
            ("info", "中".repeat(LOG_READ_CHUNK_BYTES / 2)),
            ("WARN", "last".to_string()),
        ] {
            bytes.extend(
                serde_json::to_vec(&serde_json::json!({
                    "timestamp": "2026-11-18T00:00:00Z", "level": level, "target": "test",
                    "message": message, "file": "claw-diagnostic-2026-11-18.jsonl"
                }))
                .unwrap(),
            );
            bytes.extend_from_slice(b"\r\n");
        }
        let entries =
            read_recent_entries(&mut std::io::Cursor::new(bytes), Some("warn"), 2).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.message.as_str())
                .collect::<Vec<_>>(),
            ["last", "first"]
        );
    }

    #[test]
    fn oversized_log_line_returns_an_explicit_error() {
        let bytes = vec![b'x'; MAX_LOG_LINE_BYTES + 1];
        let result = read_recent_entries(&mut std::io::Cursor::new(bytes), None, 1);
        assert!(matches!(result, Err(ClawError::Io(message)) if message.contains("byte limit")));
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
