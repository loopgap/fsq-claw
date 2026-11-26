//! Private, rate-limited SQLite backup operations.

use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claw_api::ClawError;
use claw_api::budget::StorageLimits;
use libsqlite3_sys as ffi;
use sha2::{Digest, Sha256};

mod vfs;

const SCALE: u128 = 1_000_000_000;
const POLL_INTERVAL: Duration = Duration::from_millis(20);

struct Bucket {
    updated: Instant,
    credit: u128,
    requested: u64,
}

/// One deadline and two token buckets shared by SQLite and publication IO.
pub(crate) struct IoBudget {
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    read_rate: u64,
    write_rate: u64,
    burst: u64,
    source_limits: [u64; 2],
    read: Mutex<Bucket>,
    write: Mutex<Bucket>,
    fault: Mutex<Option<String>>,
    lifetime: Mutex<Option<Arc<dyn Send + Sync>>>,
    unclosed: AtomicBool,
    #[cfg(test)]
    io_pause: Mutex<Option<Arc<TestIoPause>>>,
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TestIoPause {
    pub(crate) reached: tokio::sync::Notify,
    released: Mutex<bool>,
    wake: std::sync::Condvar,
    armed: AtomicBool,
}

#[cfg(test)]
impl TestIoPause {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            reached: tokio::sync::Notify::new(),
            released: Mutex::new(false),
            wake: std::sync::Condvar::new(),
            armed: AtomicBool::new(false),
        })
    }

    pub(crate) fn release(&self) {
        if let Ok(mut released) = self.released.lock() {
            *released = true;
            self.wake.notify_one();
        }
    }
}

impl IoBudget {
    pub(crate) fn new(
        received: Instant,
        deadline: Instant,
        cancel: Arc<AtomicBool>,
        limits: StorageLimits,
    ) -> Result<Arc<Self>, ClawError> {
        if limits.backup_read_bytes_per_second == 0
            || limits.backup_write_bytes_per_second == 0
            || limits.backup_burst_bytes == 0
        {
            return Err(ClawError::Config("invalid backup IO limits".to_string()));
        }
        Ok(Arc::new(Self {
            deadline,
            cancel,
            read_rate: limits.backup_read_bytes_per_second,
            write_rate: limits.backup_write_bytes_per_second,
            burst: limits.backup_burst_bytes,
            source_limits: [limits.memory_db_bytes, limits.graph_db_bytes],
            read: Mutex::new(Bucket {
                updated: received,
                credit: 0,
                requested: 0,
            }),
            write: Mutex::new(Bucket {
                updated: received,
                credit: 0,
                requested: 0,
            }),
            fault: Mutex::new(None),
            lifetime: Mutex::new(None),
            unclosed: AtomicBool::new(false),
            #[cfg(test)]
            io_pause: Mutex::new(None),
        }))
    }

    pub(crate) fn check(&self) -> Result<(), ClawError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(ClawError::Execution("paired backup cancelled".to_string()));
        }
        if Instant::now() >= self.deadline {
            return Err(ClawError::Timeout(
                "paired backup deadline expired".to_string(),
            ));
        }
        let fault = self.fault.lock().map_err(|_| {
            ClawError::Execution("paired backup IO fault state is poisoned".to_string())
        })?;
        if let Some(message) = fault.as_ref() {
            return Err(ClawError::ResourceLimit(message.clone()));
        }
        Ok(())
    }

    fn record_fault(&self, error: &ClawError) {
        if let Ok(mut fault) = self.fault.lock() {
            *fault = Some(format!("paired backup IO stopped: {error}"));
        }
    }

    pub(crate) fn retain_lifetime(&self, lifetime: Arc<dyn Send + Sync>) -> Result<(), ClawError> {
        let mut current = self
            .lifetime
            .lock()
            .map_err(|_| ClawError::Execution("paired backup lifetime is poisoned".to_string()))?;
        if current.is_some() {
            return Err(ClawError::Execution(
                "paired backup lifetime is already set".to_string(),
            ));
        }
        *current = Some(lifetime);
        Ok(())
    }

    pub(crate) fn has_unclosed_connection(&self) -> bool {
        self.unclosed.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn cancel_for_test(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn set_test_io_pause(&self, pause: Arc<TestIoPause>) -> Result<(), ClawError> {
        *self
            .io_pause
            .lock()
            .map_err(|_| ClawError::Execution("backup test IO pause poisoned".to_string()))? =
            Some(pause);
        Ok(())
    }

    #[cfg(test)]
    fn arm_test_io_pause(&self) -> Result<(), ClawError> {
        if let Some(pause) = self
            .io_pause
            .lock()
            .map_err(|_| ClawError::Execution("backup test IO pause poisoned".to_string()))?
            .as_ref()
        {
            pause.armed.store(true, Ordering::Release);
        }
        Ok(())
    }

    #[cfg(test)]
    fn test_pause_in_read(&self) -> Result<(), ClawError> {
        let pause = self
            .io_pause
            .lock()
            .map_err(|_| ClawError::Execution("backup test IO pause poisoned".to_string()))?
            .clone();
        if let Some(pause) = pause
            && pause.armed.swap(false, Ordering::AcqRel)
        {
            pause.reached.notify_one();
            let released = pause
                .released
                .lock()
                .map_err(|_| ClawError::Execution("backup test IO release poisoned".to_string()))?;
            let (released, _) = pause
                .wake
                .wait_timeout_while(released, Duration::from_secs(15), |released| !*released)
                .map_err(|_| ClawError::Execution("backup test IO release poisoned".to_string()))?;
            if !*released {
                return Err(ClawError::Timeout(
                    "backup test IO pause expired".to_string(),
                ));
            }
        }
        self.check()
    }

    fn charge(&self, bytes: u64, read: bool) -> Result<(), ClawError> {
        self.check()?;
        if bytes > self.burst {
            return Err(ClawError::ResourceLimit(
                "paired backup IO request exceeds its burst".to_string(),
            ));
        }
        if bytes == 0 {
            return Ok(());
        }
        let rate = if read {
            self.read_rate
        } else {
            self.write_rate
        };
        let bucket = if read { &self.read } else { &self.write };
        let required = u128::from(bytes) * SCALE;
        let capacity = u128::from(self.burst) * SCALE;
        loop {
            self.check()?;
            let wait = {
                let mut state = bucket.lock().map_err(|_| {
                    ClawError::Execution("paired backup IO budget is poisoned".to_string())
                })?;
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(state.updated).as_nanos();
                state.credit = state
                    .credit
                    .saturating_add(elapsed.saturating_mul(u128::from(rate)))
                    .min(capacity);
                state.updated = now;
                if state.credit >= required {
                    state.credit -= required;
                    state.requested = state.requested.checked_add(bytes).ok_or_else(|| {
                        ClawError::ResourceLimit("paired backup IO counter overflow".to_string())
                    })?;
                    return Ok(());
                }
                let missing = required - state.credit;
                let nanos = missing.div_ceil(u128::from(rate));
                Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
                    .min(POLL_INTERVAL)
                    .min(self.deadline.saturating_duration_since(now))
            };
            std::thread::sleep(wait);
        }
    }

    pub(crate) fn read(&self, bytes: u64) -> Result<(), ClawError> {
        self.charge(bytes, true)
    }

    pub(crate) fn write(&self, bytes: u64) -> Result<(), ClawError> {
        self.charge(bytes, false)
    }

    /// Necessary minimum only: source reads and a complete hash read, plus
    /// destination writes. Already consumed IO and elapsed time stay charged.
    pub(crate) fn require_feasible(&self, source_bytes: u64) -> Result<(), ClawError> {
        self.check()?;
        let read = source_bytes.checked_mul(2).ok_or_else(|| {
            ClawError::ResourceLimit("paired backup minimum IO overflow".to_string())
        })?;
        let write = source_bytes;
        let now = Instant::now();
        let remaining = self.deadline.saturating_duration_since(now).as_nanos();
        let available = |bucket: &Mutex<Bucket>, rate: u64| -> Result<u128, ClawError> {
            let state = bucket.lock().map_err(|_| {
                ClawError::Execution("paired backup IO budget is poisoned".to_string())
            })?;
            let credit = state
                .credit
                .saturating_add(
                    now.saturating_duration_since(state.updated)
                        .as_nanos()
                        .saturating_mul(u128::from(rate)),
                )
                .min(u128::from(self.burst) * SCALE);
            Ok(remaining
                .saturating_mul(u128::from(rate))
                .saturating_add(credit))
        };
        if u128::from(read) * SCALE > available(&self.read, self.read_rate)?
            || u128::from(write) * SCALE > available(&self.write, self.write_rate)?
        {
            return Err(ClawError::ResourceLimit(
                "paired backup infeasible within IO deadline".to_string(),
            ));
        }
        Ok(())
    }

    pub(crate) fn hash_file(&self, path: &Path) -> Result<String, ClawError> {
        self.check()?;
        let mut file = File::open(path)
            .map_err(|error| ClawError::Io(format!("open backup for checksum: {error}")))?;
        let length = file
            .metadata()
            .map_err(|error| ClawError::Io(format!("inspect backup for checksum: {error}")))?
            .len();
        let mut remaining = length;
        let mut digest = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        while remaining != 0 {
            let amount = remaining.min(self.burst).min(buffer.len() as u64) as usize;
            self.read(amount as u64)?;
            let read = file
                .read(&mut buffer[..amount])
                .map_err(|error| ClawError::Io(format!("read backup for checksum: {error}")))?;
            if read == 0 {
                return Err(ClawError::Io("backup ended during checksum".to_string()));
            }
            digest.update(&buffer[..read]);
            remaining -= read as u64;
        }
        self.check()?;
        if file
            .metadata()
            .map_err(|error| ClawError::Io(error.to_string()))?
            .len()
            != length
        {
            return Err(ClawError::Execution(
                "backup changed during checksum".to_string(),
            ));
        }
        Ok(format!("{:x}", digest.finalize()))
    }

    pub(crate) fn write_new_synced(&self, path: &Path, bytes: &[u8]) -> Result<(), ClawError> {
        self.check()?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| ClawError::Io(format!("create backup artifact: {error}")))?;
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let amount = remaining
                .len()
                .min(usize::try_from(self.burst).unwrap_or(usize::MAX));
            self.write(amount as u64)?;
            let written = file
                .write(&remaining[..amount])
                .map_err(|error| ClawError::Io(format!("write backup artifact: {error}")))?;
            if written == 0 {
                return Err(ClawError::Io("short backup artifact write".to_string()));
            }
            remaining = &remaining[written..];
        }
        self.check()?;
        file.sync_all()
            .map_err(|error| ClawError::Io(format!("sync backup artifact: {error}")))?;
        self.check()
    }
}

/// All raw handles stay inside the worker that owns this value. The count
/// allows the VFS to remain allocated if SQLite unexpectedly refuses close.
struct Database {
    handle: *mut ffi::sqlite3,
    connections: Rc<Cell<usize>>,
    budget: Arc<IoBudget>,
}

impl Database {
    fn open(
        path: &Path,
        flags: i32,
        vfs: &vfs::LimitedVfs,
        budget: &Arc<IoBudget>,
    ) -> Result<Self, ClawError> {
        budget.check()?;
        let name = path
            .to_str()
            .ok_or_else(|| ClawError::Io("backup database path is not UTF-8".to_string()))?;
        let name = CString::new(name)
            .map_err(|_| ClawError::Io("backup database path contains NUL".to_string()))?;
        let connections = vfs.connections()?;
        let next = connections.get().checked_add(1).ok_or_else(|| {
            ClawError::ResourceLimit("backup connection count overflow".to_string())
        })?;
        let vfs_name = vfs.name()?;
        let mut handle = ptr::null_mut();
        // SAFETY: name and VFS name are NUL-terminated and live for the call;
        // the resulting handle is owned exclusively by this blocking worker.
        let result = unsafe {
            ffi::sqlite3_open_v2(
                name.as_ptr(),
                &mut handle,
                flags | ffi::SQLITE_OPEN_NOMUTEX,
                vfs_name.as_ptr(),
            )
        };
        if handle.is_null() {
            return Err(ClawError::Database(format!(
                "open backup SQLite connection failed: {result}"
            )));
        }
        connections.set(next);
        let database = Self {
            handle,
            connections,
            budget: Arc::clone(budget),
        };
        if result != ffi::SQLITE_OK {
            return Err(database.error("open backup SQLite connection", result));
        }
        database.exec("PRAGMA mmap_size=0")?;
        Ok(database)
    }

    fn close(mut self) -> Result<(), ClawError> {
        // SAFETY: callers drop every statement and backup before consuming
        // this worker-owned connection. A failed close is retried by Drop.
        let result = unsafe { ffi::sqlite3_close(self.handle) };
        if result != ffi::SQLITE_OK {
            return Err(self.error("close backup SQLite connection", result));
        }
        self.handle = ptr::null_mut();
        self.connections
            .set(self.connections.get().saturating_sub(1));
        Ok(())
    }

    fn error(&self, operation: &str, code: i32) -> ClawError {
        if let Err(error) = self.budget.check() {
            return error;
        }
        // SAFETY: the owned connection is live and sqlite3_errmsg is copied
        // before any later call on that same connection.
        let message = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(self.handle)) }.to_string_lossy();
        ClawError::Database(format!("{operation} failed ({code}): {message}"))
    }

    fn exec(&self, sql: &str) -> Result<(), ClawError> {
        self.budget.check()?;
        let sql = CString::new(sql)
            .map_err(|_| ClawError::Config("backup SQL contains NUL".to_string()))?;
        // SAFETY: connection is worker-owned and SQL is NUL-terminated;
        // sqlite3_exec completes before either input is released.
        let result = unsafe {
            ffi::sqlite3_exec(
                self.handle,
                sql.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if result != ffi::SQLITE_OK {
            return Err(self.error("backup SQLite statement", result));
        }
        self.budget.check()
    }

    fn begin_immediate(&self) -> Result<bool, ClawError> {
        self.budget.check()?;
        // SAFETY: the static SQL has one trailing NUL and the connection is
        // exclusively owned by this worker. SQLite defaults to no busy wait.
        let result = unsafe {
            ffi::sqlite3_exec(
                self.handle,
                c"BEGIN IMMEDIATE".as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if result & 0xff == ffi::SQLITE_BUSY || result & 0xff == ffi::SQLITE_LOCKED {
            return Ok(false);
        }
        if result != ffi::SQLITE_OK {
            return Err(self.error("reserve database for paired backup", result));
        }
        self.budget.check()?;
        Ok(true)
    }

    fn statement<'a>(&'a self, sql: &str, parameters: &[&str]) -> Result<Statement<'a>, ClawError> {
        self.budget.check()?;
        let sql = CString::new(sql)
            .map_err(|_| ClawError::Config("backup SQL contains NUL".to_string()))?;
        let mut statement = ptr::null_mut();
        // SAFETY: SQLite prepares into the out-pointer, copying the SQL it
        // needs. The statement is finalized before its Database can drop.
        let result = unsafe {
            ffi::sqlite3_prepare_v2(
                self.handle,
                sql.as_ptr(),
                -1,
                &mut statement,
                ptr::null_mut(),
            )
        };
        if result != ffi::SQLITE_OK {
            if !statement.is_null() {
                // SAFETY: SQLite returned this statement to our sole owner.
                unsafe { ffi::sqlite3_finalize(statement) };
            }
            return Err(self.error("prepare backup validation", result));
        }
        if statement.is_null() {
            return Err(ClawError::Database(
                "backup validation produced no statement".to_string(),
            ));
        }
        let statement = Statement {
            database: self,
            handle: statement,
        };
        for (index, value) in parameters.iter().enumerate() {
            let length = i32::try_from(value.len()).map_err(|_| {
                ClawError::ResourceLimit("backup validation value too long".to_string())
            })?;
            let position = i32::try_from(index + 1).map_err(|_| {
                ClawError::Config("too many backup validation parameters".to_string())
            })?;
            // SAFETY: SQLITE_TRANSIENT makes SQLite copy the valid UTF-8 bytes
            // during this call; the statement remains owned by this worker.
            let result = unsafe {
                ffi::sqlite3_bind_text(
                    statement.handle,
                    position,
                    value.as_ptr().cast(),
                    length,
                    ffi::SQLITE_TRANSIENT(),
                )
            };
            if result != ffi::SQLITE_OK {
                return Err(self.error("bind backup validation", result));
            }
        }
        Ok(statement)
    }

    fn integer(&self, sql: &str, parameters: &[&str]) -> Result<i64, ClawError> {
        let statement = self.statement(sql, parameters)?;
        statement.one_row()?;
        // SAFETY: one_row established SQLITE_ROW and the column is available
        // until the next step/finalize on this worker-owned statement.
        let value = unsafe { ffi::sqlite3_column_int64(statement.handle, 0) };
        statement.done()?;
        Ok(value)
    }

    fn quick_check(&self) -> Result<(), ClawError> {
        let statement = self.statement("PRAGMA quick_check", &[])?;
        statement.one_row()?;
        // SAFETY: SQLite owns the returned string through the next step; copy
        // its bytes immediately before stepping or finalizing the statement.
        let value = unsafe {
            let text = ffi::sqlite3_column_text(statement.handle, 0);
            if text.is_null() {
                return Err(ClawError::Database(
                    "backup quick_check returned NULL".to_string(),
                ));
            }
            CStr::from_ptr(text.cast()).to_string_lossy().into_owned()
        };
        if value != "ok" {
            return Err(ClawError::Serialization(format!(
                "backup quick_check failed: {value}"
            )));
        }
        statement.done()
    }

    fn validate_layout(&self, graph: &Path, memory_dir: &Path) -> Result<(), ClawError> {
        let graph = graph
            .to_str()
            .ok_or_else(|| ClawError::Io("graph database path is not UTF-8".to_string()))?;
        let memory_dir = memory_dir.to_str().ok_or_else(|| {
            ClawError::Io("memory backup directory path is not UTF-8".to_string())
        })?;
        if self.integer("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='runtime_storage_layout'", &[])? != 0 {
            let conflicts = self.integer("SELECT COUNT(*) FROM runtime_storage_layout WHERE id=1 AND (graph_database IS NULL OR memory_backups IS NULL OR graph_database != ? OR memory_backups != ?)", &[graph, memory_dir])?;
            if conflicts != 0 {
                return Err(ClawError::Config("memory backup belongs to another graph database or backup directory".to_string()));
            }
        }
        if self.integer(
            "SELECT COUNT(*) FROM pragma_table_info('runtime_requests') WHERE name='graph_gc'",
            &[],
        )? != 0
        {
            let conflicts = self.integer("SELECT COUNT(*) FROM runtime_requests WHERE graph_gc IS NOT NULL AND CASE WHEN json_valid(graph_gc) THEN COALESCE(json_extract(graph_gc, '$.store_id'), '') != ? ELSE 1 END", &[graph])?;
            if conflicts != 0 {
                return Err(ClawError::Config(
                    "memory backup contains requests owned by another graph database".to_string(),
                ));
            }
        }
        Ok(())
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        // SAFETY: all statements and backup handles borrow this Database and
        // have been finalized before it drops; the connection is worker-local.
        let result = unsafe { ffi::sqlite3_close(self.handle) };
        if result == ffi::SQLITE_OK {
            self.connections
                .set(self.connections.get().saturating_sub(1));
        } else {
            self.budget.unclosed.store(true, Ordering::Release);
            tracing::error!(
                code = result,
                "backup SQLite connection could not close; VFS retained"
            );
        }
    }
}

struct Statement<'a> {
    database: &'a Database,
    handle: *mut ffi::sqlite3_stmt,
}

impl Statement<'_> {
    fn one_row(&self) -> Result<(), ClawError> {
        self.database.budget.check()?;
        // SAFETY: statement is live and only the owning worker steps it.
        let result = unsafe { ffi::sqlite3_step(self.handle) };
        if result != ffi::SQLITE_ROW {
            return Err(self.database.error("read backup validation", result));
        }
        self.database.budget.check()
    }

    fn done(&self) -> Result<(), ClawError> {
        self.database.budget.check()?;
        // SAFETY: statement is live and only the owning worker steps it.
        let result = unsafe { ffi::sqlite3_step(self.handle) };
        if result != ffi::SQLITE_DONE {
            return Err(self.database.error("finish backup validation", result));
        }
        self.database.budget.check()
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of the prepared statement.
        unsafe { ffi::sqlite3_finalize(self.handle) };
    }
}

struct Backup<'a> {
    handle: *mut ffi::sqlite3_backup,
    source: &'a Database,
    destination: &'a Database,
    done: bool,
}

impl<'a> Backup<'a> {
    fn new(source: &'a Database, destination: &'a Database) -> Result<Self, ClawError> {
        source.budget.check()?;
        // SAFETY: both handles are live on this worker. Destination is not
        // otherwise used between backup_init and backup_finish.
        let handle = unsafe {
            ffi::sqlite3_backup_init(
                destination.handle,
                c"main".as_ptr(),
                source.handle,
                c"main".as_ptr(),
            )
        };
        if handle.is_null() {
            return Err(destination.error("initialize SQLite backup", unsafe {
                ffi::sqlite3_errcode(destination.handle)
            }));
        }
        Ok(Self {
            handle,
            source,
            destination,
            done: false,
        })
    }

    fn run(mut self) -> Result<(), ClawError> {
        loop {
            self.source.budget.check()?;
            // SAFETY: the live backup handle and both DBs are worker-owned.
            let result = unsafe { ffi::sqlite3_backup_step(self.handle, 16) };
            // SAFETY: remaining/pagecount inspect the still-live backup handle.
            let remaining = unsafe { ffi::sqlite3_backup_remaining(self.handle) };
            let pages = unsafe { ffi::sqlite3_backup_pagecount(self.handle) };
            tracing::trace!(
                requested_pages = 16,
                remaining,
                pages,
                "bounded SQLite backup step"
            );
            if result == ffi::SQLITE_DONE {
                self.done = true;
                break;
            }
            if result != ffi::SQLITE_OK {
                return Err(self.destination.error("step SQLite backup", result));
            }
        }
        self.finish()
    }

    fn finish(mut self) -> Result<(), ClawError> {
        let handle = std::mem::replace(&mut self.handle, ptr::null_mut());
        // SAFETY: backup_finish is called exactly once; it consumes the handle.
        let result = unsafe { ffi::sqlite3_backup_finish(handle) };
        if !self.done {
            return Err(ClawError::Execution(
                "SQLite backup finished before SQLITE_DONE".to_string(),
            ));
        }
        if result != ffi::SQLITE_OK {
            return Err(self.destination.error("finish SQLite backup", result));
        }
        self.source.budget.check()
    }
}

impl Drop for Backup<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: an interrupted handle still needs exactly one finish;
            // its source and destination remain borrowed until this returns.
            unsafe { ffi::sqlite3_backup_finish(self.handle) };
        }
    }
}

/// Copy and validate a pair while both source writer reservations stay held.
#[allow(clippy::too_many_arguments)]
pub(crate) fn with_pair<T>(
    memory: &Path,
    graph: &Path,
    memory_temp: &Path,
    graph_temp: &Path,
    memory_dir: &Path,
    budget: &Arc<IoBudget>,
    between: impl FnOnce() -> Result<(), ClawError>,
    publish: impl FnOnce(&IoBudget) -> Result<T, ClawError>,
) -> Result<Option<T>, ClawError> {
    let vfs = vfs::LimitedVfs::new(Arc::clone(budget))?;
    let memory_writer = Database::open(memory, ffi::SQLITE_OPEN_READWRITE, &vfs, budget)?;
    if !memory_writer.begin_immediate()? {
        return Ok(None);
    }
    let graph_writer = Database::open(graph, ffi::SQLITE_OPEN_READWRITE, &vfs, budget)?;
    if !graph_writer.begin_immediate()? {
        return Ok(None);
    }
    #[cfg(test)]
    budget.arm_test_io_pause()?;
    let mut source_bytes = 0_u64;
    for (database, limit) in [&memory_writer, &graph_writer]
        .into_iter()
        .zip(budget.source_limits)
    {
        let pages = u64::try_from(database.integer("PRAGMA page_count", &[])?)
            .map_err(|_| ClawError::Database("invalid SQLite page count".to_string()))?;
        let size = u64::try_from(database.integer("PRAGMA page_size", &[])?)
            .map_err(|_| ClawError::Database("invalid SQLite page size".to_string()))?;
        let bytes = pages.checked_mul(size).ok_or_else(|| {
            ClawError::ResourceLimit("paired backup page count overflow".to_string())
        })?;
        if bytes > limit {
            return Err(ClawError::ResourceLimit(
                "paired snapshot exceeds its database limit".to_string(),
            ));
        }
        source_bytes = source_bytes.checked_add(bytes).ok_or_else(|| {
            ClawError::ResourceLimit("paired backup page count overflow".to_string())
        })?;
    }
    budget.require_feasible(source_bytes)?;
    let copy = |source: &Path, destination: &Path| -> Result<(), ClawError> {
        budget.check()?;
        // create_new ensures this worker never opens a previous temp artifact.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)
            .map_err(|error| {
                ClawError::Io(format!("create paired backup temporary file: {error}"))
            })?;
        drop(file);
        let source = Database::open(source, ffi::SQLITE_OPEN_READONLY, &vfs, budget)?;
        let destination = Database::open(destination, ffi::SQLITE_OPEN_READWRITE, &vfs, budget)?;
        Backup::new(&source, &destination)?.run()?;
        destination.exec("PRAGMA journal_mode=DELETE")?;
        destination.close()?;
        source.close()
    };
    copy(memory, memory_temp)?;
    between()?;
    budget.check()?;
    copy(graph, graph_temp)?;
    let memory_snapshot = Database::open(memory_temp, ffi::SQLITE_OPEN_READONLY, &vfs, budget)?;
    let graph_snapshot = Database::open(graph_temp, ffi::SQLITE_OPEN_READONLY, &vfs, budget)?;
    memory_snapshot.quick_check()?;
    graph_snapshot.quick_check()?;
    memory_snapshot.validate_layout(graph, memory_dir)?;
    graph_snapshot.close()?;
    memory_snapshot.close()?;
    budget.check()?;
    let result = publish(budget)?;
    graph_writer.close()?;
    memory_writer.close()?;
    drop(vfs);
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_budget(limits: StorageLimits) -> Arc<IoBudget> {
        let received = Instant::now();
        IoBudget::new(
            received,
            received + Duration::from_millis(limits.backup_deadline_ms),
            Arc::new(AtomicBool::new(false)),
            limits,
        )
        .unwrap()
    }

    #[test]
    fn full_hash_read_is_included_in_feasibility() {
        let limits = StorageLimits::default();
        let budget = test_budget(limits);
        assert!(budget.require_feasible(128 * 1024 * 1024).is_err());
        assert!(budget.require_feasible(1024 * 1024).is_ok());
        let slow = test_budget(StorageLimits {
            backup_read_bytes_per_second: 1,
            ..limits
        });
        assert!(slow.require_feasible(4096).is_err());
    }

    #[test]
    fn short_deadline_does_not_charge_maximum_manifest_size_as_required_io() {
        let limits = StorageLimits {
            backup_deadline_ms: 1_000,
            backup_write_bytes_per_second: 256 * 1024,
            ..StorageLimits::default()
        };
        let budget = test_budget(limits);
        assert!(budget.require_feasible(4096).is_ok());
    }

    #[test]
    fn request_larger_than_burst_is_rejected_before_io() {
        let budget = test_budget(StorageLimits::default());
        assert!(budget.read(budget.burst + 1).is_err());
        assert_eq!(budget.read.lock().unwrap().requested, 0);
    }

    #[test]
    fn zero_initial_tokens_obey_the_configured_rate() {
        let limits = StorageLimits {
            backup_read_bytes_per_second: 64 * 1024,
            backup_burst_bytes: 8 * 1024,
            backup_deadline_ms: 3_000,
            ..StorageLimits::default()
        };
        let received = Instant::now();
        let budget = IoBudget::new(
            received,
            received + Duration::from_secs(3),
            Arc::new(AtomicBool::new(false)),
            limits,
        )
        .unwrap();
        budget.read(8 * 1024).unwrap();
        assert!(received.elapsed() >= Duration::from_millis(125));
        assert_eq!(budget.read.lock().unwrap().requested, 8 * 1024);
    }

    #[test]
    fn checksum_uses_the_same_read_budget() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("snapshot");
        std::fs::write(&path, b"abc").unwrap();
        let budget = test_budget(StorageLimits::default());
        assert_eq!(
            budget.hash_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(budget.read.lock().unwrap().requested, 3);
    }

    #[test]
    fn private_vfs_counts_real_sqlite_io_without_changing_default() {
        let root = tempfile::tempdir().unwrap();
        let budget = test_budget(StorageLimits::default());
        // SAFETY: this only compares SQLite's registered default pointer; it
        // is not dereferenced or retained beyond the test.
        let default = unsafe { ffi::sqlite3_vfs_find(ptr::null()) };
        let vfs = vfs::LimitedVfs::new(Arc::clone(&budget)).unwrap();
        let path = root.path().join("counted.sqlite3");
        let database = Database::open(
            &path,
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
            &vfs,
            &budget,
        )
        .unwrap();
        database.exec("CREATE TABLE data(value TEXT)").unwrap();
        database.exec("INSERT INTO data VALUES ('value')").unwrap();
        assert_eq!(database.integer("PRAGMA mmap_size", &[]).unwrap(), 0);
        assert_eq!(
            database.integer("SELECT COUNT(*) FROM data", &[]).unwrap(),
            1
        );
        database.close().unwrap();
        let sqlite_reads = budget.read.lock().unwrap().requested;
        assert!(sqlite_reads > 0);
        assert!(budget.write.lock().unwrap().requested > 0);
        let size = std::fs::metadata(&path).unwrap().len();
        budget.hash_file(&path).unwrap();
        budget.hash_file(&path).unwrap();
        assert_eq!(
            budget.read.lock().unwrap().requested,
            sqlite_reads + 2 * size
        );
        drop(vfs);
        // SAFETY: as above, no connection or pointer ownership is transferred.
        assert_eq!(unsafe { ffi::sqlite3_vfs_find(ptr::null()) }, default);
    }

    #[test]
    fn sqlite_finish_without_done_is_not_success() {
        let root = tempfile::tempdir().unwrap();
        let budget = test_budget(StorageLimits::default());
        let vfs = vfs::LimitedVfs::new(Arc::clone(&budget)).unwrap();
        let source = Database::open(
            &root.path().join("source.sqlite3"),
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
            &vfs,
            &budget,
        )
        .unwrap();
        source.exec("CREATE TABLE data(value TEXT)").unwrap();
        let destination = Database::open(
            &root.path().join("destination.sqlite3"),
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
            &vfs,
            &budget,
        )
        .unwrap();
        let result = Backup::new(&source, &destination).unwrap().finish();
        assert!(
            matches!(result, Err(ClawError::Execution(ref message)) if message.contains("before SQLITE_DONE"))
        );
        destination.close().unwrap();
        source.close().unwrap();
    }

    #[test]
    fn wal_pair_verification_keeps_snapshots_self_contained() {
        let root = tempfile::tempdir().unwrap();
        let memory = root.path().join("memory.sqlite3");
        let graph = root.path().join("graph.sqlite3");
        let seed_budget = test_budget(StorageLimits::default());
        let seed_vfs = vfs::LimitedVfs::new(Arc::clone(&seed_budget)).unwrap();
        let mut sources = Vec::new();
        for path in [&memory, &graph] {
            let database = Database::open(
                path,
                ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
                &seed_vfs,
                &seed_budget,
            )
            .unwrap();
            database.exec("PRAGMA journal_mode=WAL").unwrap();
            database.exec("CREATE TABLE data(value TEXT)").unwrap();
            database.exec("INSERT INTO data VALUES ('latest')").unwrap();
            // Keep the source WAL live while the real backup worker copies it.
            sources.push(database);
        }
        let published_memory = root.path().join("published-memory.sqlite3");
        let published_graph = root.path().join("published-graph.sqlite3");
        let mut published_hashes = Vec::new();
        for fail_publish in [false, true] {
            let memory_temp = root.path().join(".memory.sqlite3.tmp");
            let graph_temp = root.path().join(".graph.sqlite3.tmp");
            let budget = test_budget(StorageLimits::default());
            let result = with_pair(
                &memory,
                &graph,
                &memory_temp,
                &graph_temp,
                root.path(),
                &budget,
                || Ok(()),
                |_| {
                    for snapshot in [&memory_temp, &graph_temp] {
                        let check = Database::open(
                            snapshot,
                            ffi::SQLITE_OPEN_READONLY,
                            &seed_vfs,
                            &seed_budget,
                        )
                        .unwrap();
                        assert_eq!(
                            check
                                .integer("SELECT COUNT(*) FROM data WHERE value='latest'", &[])
                                .unwrap(),
                            1
                        );
                        check.close().unwrap();
                        for suffix in ["-wal", "-shm"] {
                            let mut sidecar = snapshot.as_os_str().to_os_string();
                            sidecar.push(suffix);
                            assert!(
                                !Path::new(&sidecar).exists(),
                                "snapshot verification left {sidecar:?}"
                            );
                        }
                    }
                    if fail_publish {
                        return Err(ClawError::Io(
                            "injected failure before paired publication".into(),
                        ));
                    }
                    std::fs::rename(&memory_temp, &published_memory).unwrap();
                    std::fs::rename(&graph_temp, &published_graph).unwrap();
                    Ok(())
                },
            );
            if fail_publish {
                assert!(
                    matches!(result, Err(ClawError::Io(ref message)) if message.contains("injected failure"))
                );
                assert_eq!(
                    published_hashes,
                    [&published_memory, &published_graph]
                        .map(|path| budget.hash_file(path).unwrap())
                        .to_vec()
                );
            } else {
                assert!(matches!(result, Ok(Some(()))));
                published_hashes = [&published_memory, &published_graph]
                    .map(|path| budget.hash_file(path).unwrap())
                    .to_vec();
            }
            for source in &sources {
                // Both success and publication failure release the writer reservations.
                source.exec("BEGIN IMMEDIATE; ROLLBACK").unwrap();
                assert_eq!(source.integer("SELECT COUNT(*) FROM data", &[]).unwrap(), 1);
            }
        }
        for source in sources {
            source.close().unwrap();
        }
    }

    #[test]
    fn source_limit_and_cancellation_preserve_the_previous_pair() {
        let root = tempfile::tempdir().unwrap();
        let memory = root.path().join("memory.sqlite3");
        let graph = root.path().join("graph.sqlite3");
        let seed_budget = test_budget(StorageLimits::default());
        let seed_vfs = vfs::LimitedVfs::new(Arc::clone(&seed_budget)).unwrap();
        for path in [&memory, &graph] {
            let database = Database::open(
                path,
                ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
                &seed_vfs,
                &seed_budget,
            )
            .unwrap();
            database.exec("PRAGMA journal_mode=WAL").unwrap();
            database.exec("CREATE TABLE data(value TEXT)").unwrap();
            database
                .exec("INSERT INTO data VALUES ('original')")
                .unwrap();
            database.close().unwrap();
        }
        drop(seed_vfs);
        let old = root.path().join("old-pair.json");
        std::fs::write(&old, b"previous pair").unwrap();
        let small = test_budget(StorageLimits {
            memory_db_bytes: 1,
            ..StorageLimits::default()
        });
        let attempted = AtomicBool::new(false);
        let memory_temp = root.path().join("memory.tmp");
        let graph_temp = root.path().join("graph.tmp");
        let result = with_pair(
            &memory,
            &graph,
            &memory_temp,
            &graph_temp,
            root.path(),
            &small,
            || Ok(()),
            |_| {
                attempted.store(true, Ordering::Release);
                Ok(())
            },
        );
        assert!(matches!(result, Err(ClawError::ResourceLimit(_))));
        assert!(!attempted.load(Ordering::Acquire));
        assert!(!memory_temp.exists());
        assert!(!graph_temp.exists());
        let cancel = Arc::new(AtomicBool::new(false));
        let received = Instant::now();
        let limits = StorageLimits::default();
        let budget = IoBudget::new(
            received,
            received + Duration::from_secs(60),
            Arc::clone(&cancel),
            limits,
        )
        .unwrap();
        let published = AtomicBool::new(false);
        let result = with_pair(
            &memory,
            &graph,
            &memory_temp,
            &graph_temp,
            root.path(),
            &budget,
            || {
                cancel.store(true, Ordering::Release);
                Ok(())
            },
            |_| {
                published.store(true, Ordering::Release);
                Ok(())
            },
        );
        assert!(
            matches!(result, Err(ClawError::Execution(ref message)) if message.contains("cancelled"))
        );
        assert!(!published.load(Ordering::Acquire));
        assert_eq!(std::fs::read(old).unwrap(), b"previous pair");
    }
}
