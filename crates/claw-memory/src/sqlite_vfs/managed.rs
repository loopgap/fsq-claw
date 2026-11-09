//! Non-default VFS for framework-managed SQLite WAL files.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_int, c_void};
use std::mem::{align_of, size_of};
use std::path::Path;
use std::ptr;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use claw_api::ClawError;
use claw_api::storage_budget::WalDatabase;
use libsqlite3_sys as ffi;
use sqlx::SqliteConnection;
use sqlx::sqlite::SqliteConnectOptions;

use super::wal::WalGrant;
use super::{self as forwarding, FilePrefix, VfsPrefix};

const HARD_MAX: u64 = 32 * 1024 * 1024;
const MAX_DATABASES: usize = 64;
const MAX_BOOTSTRAPS: usize = 64;
const CONTROL: c_int = 0x434c_4157;
const WRITE_LOCK: c_int = 0;
const VFS_NAME: &CStr = c"claw-managed-wal-v1";

type DatabaseRegistry = Mutex<HashMap<Vec<u8>, Weak<DatabaseState>>>;

static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
static DATABASES: OnceLock<DatabaseRegistry> = OnceLock::new();
static BOOTSTRAPS: OnceLock<Mutex<HashMap<String, BootstrapEntry>>> = OnceLock::new();
static NEXT_BOOTSTRAP: AtomicUsize = AtomicUsize::new(1);

fn databases() -> &'static DatabaseRegistry {
    DATABASES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bootstraps() -> &'static Mutex<HashMap<String, BootstrapEntry>> {
    BOOTSTRAPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn failure(message: &str) -> ClawError {
    ClawError::Execution(format!("managed WAL VFS: {message}"))
}

struct DatabaseState {
    key: Vec<u8>,
    database: WalDatabase,
    hard_limit: u64,
    #[cfg(test)]
    fail_sync: AtomicBool,
    #[cfg(test)]
    fail_unlock: AtomicBool,
    #[cfg(test)]
    write_pause: Mutex<Option<Arc<TestWritePause>>>,
}

#[cfg(test)]
pub(super) struct TestWritePause {
    reached: tokio::sync::Notify,
    released: Mutex<bool>,
    wake: std::sync::Condvar,
}

#[cfg(test)]
impl TestWritePause {
    fn wait(&self) -> bool {
        let Ok(released) = self.released.lock() else {
            return false;
        };
        self.reached.notify_one();
        self.wake
            .wait_timeout_while(released, std::time::Duration::from_secs(20), |released| {
                !*released
            })
            .map(|(released, _)| *released)
            .unwrap_or(false)
    }

    pub(super) async fn reached(&self) {
        self.reached.notified().await;
    }

    pub(super) fn release(&self) {
        if let Ok(mut released) = self.released.lock() {
            *released = true;
            self.wake.notify_all();
        }
    }
}

impl Drop for DatabaseState {
    fn drop(&mut self) {
        if let Ok(mut entries) = databases().try_lock()
            && entries
                .get(&self.key)
                .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self as *const DatabaseState))
        {
            entries.remove(&self.key);
        }
    }
}

struct ConnectionState {
    database: Arc<DatabaseState>,
    grant: Mutex<Option<Arc<WalGrant>>>,
    // SQLite owns this object until its WAL xClose. SQLx's connection worker
    // serializes xOpen, xShmLock and xClose for this connection; xClose clears
    // the pointer before forwarding the close and SQLite freeing the object.
    // AtomicPtr is only storage: serialization, not atomicity, makes dereference safe.
    wal_file: AtomicPtr<ffi::sqlite3_file>,
}

struct BootstrapEntry {
    database: Weak<DatabaseState>,
    grant: Arc<WalGrant>,
    claimed: bool,
}

/// Owns one process-local database registration until its connections close.
#[doc(hidden)]
#[derive(Clone)]
pub struct WalVfsDatabase {
    inner: Arc<DatabaseState>,
}

/// Keeps one bootstrap grant available only to its named SQLx worker.
#[doc(hidden)]
pub struct WalBootstrap {
    name: String,
}

impl Drop for WalBootstrap {
    fn drop(&mut self) {
        if let Ok(mut entries) = bootstraps().lock() {
            entries.remove(&self.name);
        }
    }
}

impl WalBootstrap {
    /// Detach an unclaimed bootstrap after its opener has stopped.
    pub fn release_unopened(self) -> Result<(), ClawError> {
        {
            let mut entries = bootstraps()
                .lock()
                .map_err(|_| failure("bootstrap registry poisoned"))?;
            let entry = entries
                .get(&self.name)
                .ok_or_else(|| failure("bootstrap missing"))?;
            if entry.claimed {
                return Err(failure("bootstrap was already claimed"));
            }
            entry.grant.prepare_unbind()?;
            entries.remove(&self.name);
        }
        Ok(())
    }
}

impl WalVfsDatabase {
    /// Register a normalized database path and its validated WAL hard limit.
    pub fn register(
        path: &Path,
        database: WalDatabase,
        hard_limit: u64,
    ) -> Result<Self, ClawError> {
        if hard_limit == 0 || hard_limit > HARD_MAX {
            return Err(failure("invalid WAL hard limit"));
        }
        ensure_registered()?;
        let key = full_path(path)?;
        let mut entries = databases()
            .lock()
            .map_err(|_| failure("database registry poisoned"))?;
        entries.retain(|_, entry| entry.strong_count() != 0);
        if let Some(existing) = entries.get(&key).and_then(Weak::upgrade) {
            if existing.database != database || existing.hard_limit != hard_limit {
                return Err(failure("database already registered with different limits"));
            }
            return Ok(Self { inner: existing });
        }
        if entries.len() >= MAX_DATABASES {
            return Err(failure("too many registered databases"));
        }
        let inner = Arc::new(DatabaseState {
            key: key.clone(),
            database,
            hard_limit,
            #[cfg(test)]
            fail_sync: AtomicBool::new(false),
            #[cfg(test)]
            fail_unlock: AtomicBool::new(false),
            #[cfg(test)]
            write_pause: Mutex::new(None),
        });
        entries.insert(key, Arc::downgrade(&inner));
        Ok(Self { inner })
    }

    #[cfg(test)]
    pub(super) fn fail_next_sync(&self) {
        self.inner.fail_sync.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn sync_failure_pending(&self) -> bool {
        self.inner.fail_sync.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn fail_next_unlock(&self) {
        self.inner.fail_unlock.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn unlock_failure_pending(&self) -> bool {
        self.inner.fail_unlock.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn pause_next_write(&self) -> Arc<TestWritePause> {
        let pause = Arc::new(TestWritePause {
            reached: tokio::sync::Notify::new(),
            released: Mutex::new(false),
            wake: std::sync::Condvar::new(),
        });
        *self.inner.write_pause.lock().unwrap() = Some(Arc::clone(&pause));
        pause
    }

    /// Select the managed VFS; keep the path registration alive with the pool.
    #[must_use]
    pub fn options(&self, options: SqliteConnectOptions) -> SqliteConnectOptions {
        let options = options.vfs("claw-managed-wal-v1");
        crate::sqlite::with_sqlite_lifetime_guard(
            options,
            "__claw_managed_wal_lifetime",
            Arc::clone(&self.inner),
        )
    }

    /// Install a bootstrap grant before the designated SQLx worker opens SQLite.
    pub fn bootstrap_options(
        &self,
        options: SqliteConnectOptions,
        grant: Arc<WalGrant>,
    ) -> Result<(SqliteConnectOptions, WalBootstrap), ClawError> {
        if grant.database() != self.inner.database {
            return Err(failure("bootstrap grant belongs to another database"));
        }
        let id = NEXT_BOOTSTRAP
            .try_update(Ordering::AcqRel, Ordering::Acquire, |id| id.checked_add(1))
            .map_err(|_| failure("bootstrap identifiers exhausted"))?;
        let name = format!("claw-wal-bootstrap-{id}");
        let mut entries = bootstraps()
            .lock()
            .map_err(|_| failure("bootstrap registry poisoned"))?;
        if entries.len() >= MAX_BOOTSTRAPS {
            return Err(failure("too many SQLite bootstraps"));
        }
        grant.claim_binding()?;
        entries.insert(
            name.clone(),
            BootstrapEntry {
                database: Arc::downgrade(&self.inner),
                grant,
                claimed: false,
            },
        );
        drop(entries);
        let worker_name = name.clone();
        let options = self
            .options(options)
            .thread_name(move |_| worker_name.clone());
        Ok((options, WalBootstrap { name }))
    }

    /// Bind a persisted grant to this SQLx connection before its write begins.
    pub async fn bind(
        &self,
        connection: &mut SqliteConnection,
        grant: Arc<WalGrant>,
    ) -> Result<(), ClawError> {
        self.control(connection, grant, ControlKind::Bind).await
    }

    /// Drain the SQLx worker and detach a stopped, known grant before settlement.
    pub async fn unbind(
        &self,
        connection: &mut SqliteConnection,
        grant: Arc<WalGrant>,
    ) -> Result<(), ClawError> {
        self.control(connection, grant, ControlKind::Unbind).await
    }

    async fn control(
        &self,
        connection: &mut SqliteConnection,
        grant: Arc<WalGrant>,
        kind: ControlKind,
    ) -> Result<(), ClawError> {
        if grant.database() != self.inner.database {
            return Err(failure("grant belongs to another database"));
        }
        let mut locked = connection
            .lock_handle()
            .await
            .map_err(|error| ClawError::Database(error.to_string()))?;
        // SAFETY: SQLx keeps this connection's worker locked for the call, so
        // no statement can start or finish between this check and file control.
        if matches!(kind, ControlKind::Bind)
            && unsafe { ffi::sqlite3_get_autocommit(locked.as_raw_handle().as_ptr()) } == 0
        {
            return Err(failure("cannot bind an active SQLite transaction"));
        }
        let mut control = Control {
            database: Arc::clone(&self.inner),
            grant,
            kind,
            result: None,
        };
        // SAFETY: SQLx holds its worker mutex for this synchronous call. SQLite
        // invokes our file-control callback before the stack argument expires;
        // no raw handle or argument survives this block or crosses an await.
        let status = unsafe {
            ffi::sqlite3_file_control(
                locked.as_raw_handle().as_ptr(),
                ptr::null(),
                CONTROL,
                (&mut control as *mut Control).cast::<c_void>(),
            )
        };
        drop(locked);
        if status != ffi::SQLITE_OK {
            return Err(failure("SQLite rejected managed file control"));
        }
        control
            .result
            .ok_or_else(|| failure("file control was not dispatched"))?
    }
}

#[derive(Clone, Copy)]
enum ControlKind {
    Bind,
    Unbind,
}
struct Control {
    database: Arc<DatabaseState>,
    grant: Arc<WalGrant>,
    kind: ControlKind,
    result: Option<Result<(), ClawError>>,
}

#[repr(C)]
struct ManagedContext {
    prefix: VfsPrefix,
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Main,
    Wal,
    Other,
}

#[repr(C)]
struct ManagedFile {
    prefix: FilePrefix,
    connection: Option<Arc<ConnectionState>>,
    kind: FileKind,
}

const FILE_OFFSET: usize = (size_of::<ManagedFile>() + 7) & !7;

fn ensure_registered() -> Result<(), ClawError> {
    match REGISTERED.get_or_init(|| register_vfs().map_err(|error| error.to_string())) {
        Ok(()) => Ok(()),
        Err(message) => Err(failure(message)),
    }
}

fn register_vfs() -> Result<(), ClawError> {
    // SAFETY: a registered VFS name is process-global and immutable.
    if !unsafe { ffi::sqlite3_vfs_find(VFS_NAME.as_ptr()) }.is_null() {
        return Err(failure("managed VFS name is already registered"));
    }
    // SAFETY: SQLite owns its default VFS for the process lifetime; only
    // immutable fields are projected, never the mutable registry link.
    let parent = unsafe { ffi::sqlite3_vfs_find(ptr::null()) };
    if parent.is_null() {
        return Err(failure("default VFS is unavailable"));
    }
    // SAFETY: version is the first field in every SQLite VFS version.
    if unsafe { parent.cast::<c_int>().read() } < 3 {
        return Err(failure("VFS version 3 required"));
    }
    if !FILE_OFFSET.is_multiple_of(align_of::<ffi::sqlite3_file>()) || align_of::<ManagedFile>() > 8
    {
        return Err(failure("SQLite file alignment unavailable"));
    }
    // SAFETY: these fields are immutable for the lifetime of the parent VFS.
    let (parent_size, parent_open, max_path) = unsafe {
        (
            ptr::addr_of!((*parent).szOsFile).read(),
            ptr::addr_of!((*parent).xOpen).read(),
            ptr::addr_of!((*parent).mxPathname).read(),
        )
    };
    if parent_size <= 0 || parent_open.is_none() || max_path <= 0 {
        return Err(failure("default VFS cannot open files"));
    }
    let size = usize::try_from(parent_size)
        .ok()
        .and_then(|value| value.checked_add(FILE_OFFSET))
        .and_then(|value| c_int::try_from(value).ok())
        .ok_or_else(|| failure("SQLite file size overflow"))?;
    // SAFETY: read only immutable callback fields. Registered Context and name
    // deliberately live until process exit; makeDflt=0 preserves the default.
    let vfs = unsafe {
        ffi::sqlite3_vfs {
            iVersion: 3,
            szOsFile: size,
            mxPathname: max_path,
            pNext: ptr::null_mut(),
            zName: VFS_NAME.as_ptr(),
            pAppData: ptr::null_mut(),
            xOpen: Some(open),
            xDelete: ptr::addr_of!((*parent).xDelete)
                .read()
                .map(|_| forwarding::delete as _),
            xAccess: ptr::addr_of!((*parent).xAccess)
                .read()
                .map(|_| forwarding::access as _),
            xFullPathname: ptr::addr_of!((*parent).xFullPathname)
                .read()
                .map(|_| forwarding::full_pathname as _),
            xDlOpen: ptr::addr_of!((*parent).xDlOpen)
                .read()
                .map(|_| forwarding::dl_open as _),
            xDlError: ptr::addr_of!((*parent).xDlError)
                .read()
                .map(|_| forwarding::dl_error as _),
            xDlSym: ptr::addr_of!((*parent).xDlSym)
                .read()
                .map(|_| forwarding::dl_sym as _),
            xDlClose: ptr::addr_of!((*parent).xDlClose)
                .read()
                .map(|_| forwarding::dl_close as _),
            xRandomness: ptr::addr_of!((*parent).xRandomness)
                .read()
                .map(|_| forwarding::randomness as _),
            xSleep: ptr::addr_of!((*parent).xSleep)
                .read()
                .map(|_| forwarding::sleep as _),
            xCurrentTime: ptr::addr_of!((*parent).xCurrentTime)
                .read()
                .map(|_| forwarding::current_time as _),
            xGetLastError: ptr::addr_of!((*parent).xGetLastError)
                .read()
                .map(|_| forwarding::last_error as _),
            xCurrentTimeInt64: ptr::addr_of!((*parent).xCurrentTimeInt64)
                .read()
                .map(|_| forwarding::current_time_int64 as _),
            xSetSystemCall: ptr::addr_of!((*parent).xSetSystemCall)
                .read()
                .map(|_| forwarding::set_system_call as _),
            xGetSystemCall: ptr::addr_of!((*parent).xGetSystemCall)
                .read()
                .map(|_| forwarding::get_system_call as _),
            xNextSystemCall: ptr::addr_of!((*parent).xNextSystemCall)
                .read()
                .map(|_| forwarding::next_system_call as _),
        }
    };
    let context = Box::into_raw(Box::new(ManagedContext {
        prefix: VfsPrefix {
            vfs: std::cell::UnsafeCell::new(vfs),
            parent,
        },
    }));
    // SAFETY: VfsPrefix and its transparent UnsafeCell are the first fields of
    // this stable allocation; registration is thread-safe and does not take ownership.
    let registered = unsafe { ptr::addr_of_mut!((*context).prefix.vfs).cast::<ffi::sqlite3_vfs>() };
    let status = unsafe { ffi::sqlite3_vfs_register(registered, 0) };
    if status != ffi::SQLITE_OK {
        // SAFETY: a failed registration leaves the allocation unregistered.
        unsafe { drop(Box::from_raw(context)) };
        return Err(failure("could not register managed VFS"));
    }
    Ok(())
}

fn full_path(path: &Path) -> Result<Vec<u8>, ClawError> {
    let path = path
        .to_str()
        .ok_or_else(|| failure("database path is not UTF-8"))?;
    let path = CString::new(path).map_err(|_| failure("database path contains NUL"))?;
    // SAFETY: default VFS remains live and its immutable fields can be read.
    let parent = unsafe { ffi::sqlite3_vfs_find(ptr::null()) };
    if parent.is_null() {
        return Err(failure("default VFS is unavailable"));
    }
    let (size, callback) = unsafe {
        (
            ptr::addr_of!((*parent).mxPathname).read(),
            ptr::addr_of!((*parent).xFullPathname).read(),
        )
    };
    let size = usize::try_from(size)
        .ok()
        .and_then(|value| value.checked_add(1))
        .filter(|value| *value <= 1024 * 1024)
        .ok_or_else(|| failure("invalid VFS path limit"))?;
    let callback = callback.ok_or_else(|| failure("VFS cannot normalize paths"))?;
    let mut output = vec![0_u8; size];
    // SAFETY: output has `size` writable bytes and the C filename is terminated.
    let status = unsafe {
        callback(
            parent,
            path.as_ptr(),
            size as c_int,
            output.as_mut_ptr().cast(),
        )
    };
    if status != ffi::SQLITE_OK {
        return Err(failure("could not normalize database path"));
    }
    let end = output
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| failure("unterminated VFS path"))?;
    output.truncate(end);
    Ok(output)
}

fn bootstrap_for(database: &Arc<DatabaseState>) -> Result<Option<Arc<WalGrant>>, ClawError> {
    let thread = std::thread::current();
    let Some(name) = thread.name() else {
        return Ok(None);
    };
    let mut entries = bootstraps()
        .lock()
        .map_err(|_| failure("bootstrap registry poisoned"))?;
    let Some(entry) = entries.get_mut(name) else {
        return Ok(None);
    };
    let registered = entry
        .database
        .upgrade()
        .ok_or_else(|| failure("bootstrap database closed"))?;
    if !Arc::ptr_eq(&registered, database) || entry.claimed {
        return Err(failure(
            "bootstrap may open exactly one matching database connection",
        ));
    }
    entry.claimed = true;
    Ok(Some(Arc::clone(&entry.grant)))
}

// All SQLite callbacks below are invoked with the stable allocations created
// by xOpen; Rust panics must never unwind through SQLite's C ABI.
unsafe extern "C" fn open(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    output: *mut c_int,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: SQLite provides live VFS/file arguments for xOpen.
        unsafe { open_inner(vfs, name, file, flags, output) }
    }))
    .unwrap_or(ffi::SQLITE_CANTOPEN)
}

unsafe fn open_inner(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    output: *mut c_int,
) -> c_int {
    // SAFETY: SQLite calls this with our registered VfsPrefix and owns
    // szOsFile aligned bytes for the complete wrapper and delegated file.
    unsafe {
        let parent = ptr::addr_of!((*vfs.cast::<VfsPrefix>()).parent).read();
        let kind = if flags & ffi::SQLITE_OPEN_WAL != 0 {
            FileKind::Wal
        } else if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 {
            FileKind::Main
        } else {
            FileKind::Other
        };
        let connection = match kind {
            FileKind::Main => {
                if name.is_null() {
                    return ffi::SQLITE_CANTOPEN;
                }
                let database_name = ffi::sqlite3_filename_database(name);
                if database_name.is_null() {
                    return ffi::SQLITE_CANTOPEN;
                }
                let key = CStr::from_ptr(database_name).to_bytes();
                let Ok(entries) = databases().lock() else {
                    return ffi::SQLITE_CANTOPEN;
                };
                let Some(database) = entries.get(key).and_then(Weak::upgrade) else {
                    return ffi::SQLITE_CANTOPEN;
                };
                drop(entries);
                let Ok(grant) = bootstrap_for(&database) else {
                    return ffi::SQLITE_CANTOPEN;
                };
                Some(Arc::new(ConnectionState {
                    database,
                    grant: Mutex::new(grant),
                    wal_file: AtomicPtr::new(ptr::null_mut()),
                }))
            }
            FileKind::Wal => {
                if name.is_null() {
                    return ffi::SQLITE_CANTOPEN;
                }
                // SQLite permits this call only for the WAL filename passed to
                // xOpen and returns the corresponding live main file object.
                let main = ffi::sqlite3_database_file_object(name);
                if main.is_null() || !ptr::eq((*main).pMethods, &METHODS) {
                    return ffi::SQLITE_CANTOPEN;
                }
                let Some(connection) =
                    (&*ptr::addr_of!((*main.cast::<ManagedFile>()).connection)).clone()
                else {
                    return ffi::SQLITE_CANTOPEN;
                };
                Some(connection)
            }
            FileKind::Other => None,
        };
        let delegated = file
            .cast::<u8>()
            .add(FILE_OFFSET)
            .cast::<ffi::sqlite3_file>();
        let parent_size = ptr::addr_of!((*parent).szOsFile).read();
        if parent_size <= 0 {
            return ffi::SQLITE_CANTOPEN;
        }
        ptr::write_bytes(delegated.cast::<u8>(), 0, parent_size as usize);
        ptr::write(
            file.cast::<ManagedFile>(),
            ManagedFile {
                prefix: FilePrefix {
                    file: ffi::sqlite3_file {
                        pMethods: ptr::null(),
                    },
                    delegated,
                },
                connection,
                kind,
            },
        );
        let Some(callback) = ptr::addr_of!((*parent).xOpen).read() else {
            ptr::drop_in_place(ptr::addr_of_mut!((*file.cast::<ManagedFile>()).connection));
            return ffi::SQLITE_CANTOPEN;
        };
        let status = callback(parent, name, delegated, flags, output);
        if status != ffi::SQLITE_OK
            || (kind == FileKind::Main && !forwarding::supports_v3(delegated))
            || (kind != FileKind::Main && !forwarding::supports_v1(delegated))
        {
            if !(*delegated).pMethods.is_null()
                && let Some(close) = (*(*delegated).pMethods).xClose
            {
                close(delegated);
            }
            ptr::drop_in_place(ptr::addr_of_mut!((*file.cast::<ManagedFile>()).connection));
            return if status == ffi::SQLITE_OK {
                ffi::SQLITE_CANTOPEN
            } else {
                status
            };
        }
        if kind == FileKind::Wal {
            let Some(connection) = &*ptr::addr_of!((*file.cast::<ManagedFile>()).connection) else {
                forwarding::close(file);
                ptr::drop_in_place(ptr::addr_of_mut!((*file.cast::<ManagedFile>()).connection));
                return ffi::SQLITE_CANTOPEN;
            };
            if connection
                .wal_file
                .compare_exchange(ptr::null_mut(), file, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                forwarding::close(file);
                ptr::drop_in_place(ptr::addr_of_mut!((*file.cast::<ManagedFile>()).connection));
                return ffi::SQLITE_CANTOPEN;
            }
        }
        (*file).pMethods = if kind == FileKind::Main {
            &METHODS
        } else {
            &NON_MAIN_METHODS
        };
        ffi::SQLITE_OK
    }
}

// SAFETY: SQLite calls this only while the managed file is open.
unsafe fn connection(file: *mut ffi::sqlite3_file) -> Option<Arc<ConnectionState>> {
    unsafe { (&*ptr::addr_of!((*file.cast::<ManagedFile>()).connection)).clone() }
}

fn current_grant(connection: &ConnectionState) -> Result<Option<Arc<WalGrant>>, ClawError> {
    Ok(connection
        .grant
        .lock()
        .map_err(|_| failure("connection grant poisoned"))?
        .clone())
}

// SAFETY: SQLite owns the live WAL wrapper while the same connection holds
// the writer lock; its delegated file and xFileSize remain valid for this call.
unsafe fn wal_size(file: *mut ffi::sqlite3_file) -> Result<u64, c_int> {
    if file.is_null() {
        return Err(ffi::SQLITE_IOERR_FSTAT);
    }
    let mut size = 0_i64;
    let status = unsafe { forwarding::file_size(file, &mut size) };
    if status != ffi::SQLITE_OK {
        return Err(status);
    }
    u64::try_from(size).map_err(|_| ffi::SQLITE_IOERR_FSTAT)
}

unsafe extern "C" fn close(file: *mut ffi::sqlite3_file) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: xClose receives a live ManagedFile exactly once.
        unsafe {
            let wrapper = file.cast::<ManagedFile>();
            let kind = ptr::addr_of!((*wrapper).kind).read();
            let connection = (&*ptr::addr_of!((*wrapper).connection)).clone();
            if kind == FileKind::Wal
                && let Some(state) = &connection
            {
                if let Ok(Some(grant)) = current_grant(state)
                    && grant.is_writing().unwrap_or(true)
                {
                    grant.mark_unknown();
                }
                if state
                    .wal_file
                    .compare_exchange(file, ptr::null_mut(), Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                    && let Ok(Some(grant)) = current_grant(state)
                {
                    grant.mark_unknown();
                }
            }
            let status = forwarding::close(file);
            if status != ffi::SQLITE_OK
                && let Some(state) = &connection
                && let Ok(Some(grant)) = current_grant(state)
            {
                grant.mark_unknown();
            }
            ptr::drop_in_place(ptr::addr_of_mut!((*wrapper).connection));
            status
        }
    }))
    .unwrap_or(ffi::SQLITE_IOERR_CLOSE)
}

unsafe extern "C" fn file_control(
    file: *mut ffi::sqlite3_file,
    operation: c_int,
    argument: *mut c_void,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: SQLite supplies the live wrapper and operation argument.
        unsafe {
            let wrapper = file.cast::<ManagedFile>();
            let kind = ptr::addr_of!((*wrapper).kind).read();
            if operation == CONTROL {
                if kind != FileKind::Main || argument.is_null() {
                    return ffi::SQLITE_NOTFOUND;
                }
                let Some(state) = connection(file) else {
                    return ffi::SQLITE_NOTFOUND;
                };
                let control = &mut *argument.cast::<Control>();
                let result = if !Arc::ptr_eq(&state.database, &control.database) {
                    Err(failure("connection belongs to another database"))
                } else {
                    match state.grant.lock() {
                        Err(_) => Err(failure("connection grant poisoned")),
                        Ok(mut slot) => match control.kind {
                            ControlKind::Bind => {
                                if slot.is_some() {
                                    Err(failure("connection already has a grant"))
                                } else {
                                    control.grant.claim_binding().map(|()| {
                                        *slot = Some(Arc::clone(&control.grant));
                                    })
                                }
                            }
                            ControlKind::Unbind => {
                                if !slot
                                    .as_ref()
                                    .is_some_and(|grant| Arc::ptr_eq(grant, &control.grant))
                                {
                                    Err(failure("connection grant mismatch"))
                                } else {
                                    control.grant.prepare_unbind().map(|()| {
                                        *slot = None;
                                    })
                                }
                            }
                        },
                    }
                };
                control.result = Some(result);
                return ffi::SQLITE_OK;
            }
            if operation == ffi::SQLITE_FCNTL_MMAP_SIZE && !argument.is_null() {
                *argument.cast::<ffi::sqlite3_int64>() = 0;
                return ffi::SQLITE_OK;
            }
            if kind == FileKind::Wal && operation == ffi::SQLITE_FCNTL_SIZE_HINT {
                // Parent preallocation could extend the WAL outside xWrite.
                return ffi::SQLITE_OK;
            }
            forwarding::file_control(file, operation, argument)
        }
    }))
    .unwrap_or(ffi::SQLITE_IOERR)
}

unsafe extern "C" fn shm_lock(
    file: *mut ffi::sqlite3_file,
    offset: c_int,
    count: c_int,
    flags: c_int,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: SQLite calls xShmLock with a live main database file.
        unsafe { shm_lock_inner(file, offset, count, flags) }
    }))
    .unwrap_or(ffi::SQLITE_IOERR_SHMLOCK)
}

unsafe fn shm_lock_inner(
    file: *mut ffi::sqlite3_file,
    offset: c_int,
    count: c_int,
    flags: c_int,
) -> c_int {
    // SAFETY: file and its delegated methods stay live throughout the callback.
    unsafe {
        let touches_writer = offset <= WRITE_LOCK
            && count > 0
            && offset
                .checked_add(count)
                .is_some_and(|end| end > WRITE_LOCK)
            && flags & ffi::SQLITE_SHM_EXCLUSIVE != 0;
        if !touches_writer {
            return forwarding::shm_lock(file, offset, count, flags);
        }
        let Some(state) = connection(file) else {
            return forwarding::shm_lock(file, offset, count, flags);
        };
        let grant = match current_grant(&state) {
            Ok(grant) => grant,
            Err(_) if flags & ffi::SQLITE_SHM_UNLOCK != 0 => {
                return forwarding::shm_lock(file, offset, count, flags);
            }
            Err(_) => return ffi::SQLITE_IOERR_SHMLOCK,
        };
        if flags & ffi::SQLITE_SHM_LOCK != 0 {
            let result = forwarding::shm_lock(file, offset, count, flags);
            if result != ffi::SQLITE_OK {
                return result;
            }
            if let Some(grant) = grant {
                let wal = state.wal_file.load(Ordering::Acquire);
                let size = wal_size(wal);
                let started = size
                    .ok()
                    .and_then(|size| grant.begin_locked(size, state.database.hard_limit).ok());
                if started.is_none() {
                    grant.mark_unknown();
                    let _ = forwarding::shm_lock(
                        file,
                        offset,
                        count,
                        ffi::SQLITE_SHM_UNLOCK | ffi::SQLITE_SHM_EXCLUSIVE,
                    );
                    return ffi::SQLITE_IOERR_SHMLOCK;
                }
            }
            return result;
        }
        if flags & ffi::SQLITE_SHM_UNLOCK != 0
            && let Some(grant) = grant
        {
            match grant.is_writing() {
                Ok(true) => {
                    let frozen = wal_size(state.wal_file.load(Ordering::Acquire))
                        .ok()
                        .is_some_and(|size| grant.freeze_locked(size).is_ok());
                    if !frozen {
                        grant.mark_unknown();
                    }
                    let result = forwarding::shm_lock(file, offset, count, flags);
                    #[cfg(test)]
                    let result = if state.database.fail_unlock.swap(false, Ordering::AcqRel) {
                        ffi::SQLITE_IOERR_SHMLOCK
                    } else {
                        result
                    };
                    grant.unlock_finished(frozen && result == ffi::SQLITE_OK);
                    return result;
                }
                Ok(false) => {}
                Err(_) => grant.mark_unknown(),
            }
        }
        forwarding::shm_lock(file, offset, count, flags)
    }
}

unsafe extern "C" fn write(
    file: *mut ffi::sqlite3_file,
    buffer: *const c_void,
    amount: c_int,
    offset: ffi::sqlite3_int64,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: SQLite provides a live wrapper and the requested input buffer.
        unsafe {
            if ptr::addr_of!((*file.cast::<ManagedFile>()).kind).read() != FileKind::Wal {
                return forwarding::write(file, buffer, amount, offset);
            }
            let Some(state) = connection(file) else {
                return ffi::SQLITE_IOERR_WRITE;
            };
            let grant = match current_grant(&state) {
                Ok(Some(grant)) => grant,
                _ => return ffi::SQLITE_FULL,
            };
            let (Ok(offset), Ok(amount)) = (u64::try_from(offset), u64::try_from(amount)) else {
                grant.mark_unknown();
                return ffi::SQLITE_IOERR_WRITE;
            };
            let Some(end) = offset.checked_add(amount) else {
                return ffi::SQLITE_FULL;
            };
            let before = match wal_size(file) {
                Ok(size) => size,
                Err(status) => {
                    grant.mark_unknown();
                    return status;
                }
            };
            let after = if amount == 0 { before } else { before.max(end) };
            if end > state.database.hard_limit {
                return ffi::SQLITE_FULL;
            }
            match grant.before_resize(before, after) {
                Ok(()) => {}
                Err(ClawError::ResourceLimit(_)) => return ffi::SQLITE_FULL,
                Err(_) => {
                    grant.mark_unknown();
                    return ffi::SQLITE_IOERR_WRITE;
                }
            }
            #[cfg(test)]
            {
                let pause = match state.database.write_pause.lock() {
                    Ok(mut slot) => slot.take(),
                    Err(_) => {
                        grant.mark_unknown();
                        return ffi::SQLITE_IOERR_WRITE;
                    }
                };
                if let Some(pause) = pause
                    && !pause.wait()
                {
                    grant.mark_unknown();
                    return ffi::SQLITE_IOERR_WRITE;
                }
            }
            let status = forwarding::write(file, buffer, amount as c_int, offset as i64);
            if status != ffi::SQLITE_OK {
                grant.mark_unknown();
                return status;
            }
            let actual = match wal_size(file) {
                Ok(size) => size,
                Err(status) => {
                    grant.mark_unknown();
                    return status;
                }
            };
            if grant.after_resize(actual).is_err() {
                grant.mark_unknown();
                return ffi::SQLITE_IOERR_WRITE;
            }
            ffi::SQLITE_OK
        }
    }))
    .unwrap_or(ffi::SQLITE_IOERR_WRITE)
}

unsafe extern "C" fn sync(file: *mut ffi::sqlite3_file, flags: c_int) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: SQLite provides a live wrapper for the synchronous call.
        unsafe {
            let status = forwarding::sync(file, flags);
            if ptr::addr_of!((*file.cast::<ManagedFile>()).kind).read() == FileKind::Wal
                && let Some(state) = connection(file)
            {
                #[cfg(test)]
                let status = if state.database.fail_sync.swap(false, Ordering::AcqRel) {
                    ffi::SQLITE_IOERR_FSYNC
                } else {
                    status
                };
                if status == ffi::SQLITE_OK {
                    return status;
                }
                if let Ok(Some(grant)) = current_grant(&state) {
                    grant.mark_unknown();
                }
                return status;
            }
            status
        }
    }))
    .unwrap_or(ffi::SQLITE_IOERR_FSYNC)
}

unsafe extern "C" fn truncate(file: *mut ffi::sqlite3_file, size: ffi::sqlite3_int64) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: SQLite provides a live wrapper for xTruncate.
        unsafe {
            if ptr::addr_of!((*file.cast::<ManagedFile>()).kind).read() != FileKind::Wal {
                return forwarding::truncate(file, size);
            }
            let Ok(target) = u64::try_from(size) else {
                return ffi::SQLITE_IOERR_TRUNCATE;
            };
            let Some(state) = connection(file) else {
                return ffi::SQLITE_IOERR_TRUNCATE;
            };
            let grant = match current_grant(&state) {
                Ok(grant) => grant,
                Err(_) => return ffi::SQLITE_IOERR_TRUNCATE,
            };
            let before = match wal_size(file) {
                Ok(value) => value,
                Err(status) => {
                    if let Some(grant) = &grant {
                        grant.mark_unknown();
                    }
                    return status;
                }
            };
            if target <= before {
                let writing = grant
                    .as_ref()
                    .and_then(|value| value.is_writing().ok())
                    .unwrap_or(false);
                if !writing {
                    return forwarding::truncate(file, size);
                }
            }
            let Some(grant) = grant else {
                return ffi::SQLITE_FULL;
            };
            match grant.before_resize(before, target) {
                Ok(()) => {}
                Err(ClawError::ResourceLimit(_)) => return ffi::SQLITE_FULL,
                Err(_) => {
                    grant.mark_unknown();
                    return ffi::SQLITE_IOERR_TRUNCATE;
                }
            }
            let status = forwarding::truncate(file, size);
            if status != ffi::SQLITE_OK {
                grant.mark_unknown();
                return status;
            }
            let actual = match wal_size(file) {
                Ok(value) => value,
                Err(status) => {
                    grant.mark_unknown();
                    return status;
                }
            };
            if grant.after_resize(actual).is_err() {
                grant.mark_unknown();
                return ffi::SQLITE_IOERR_TRUNCATE;
            }
            ffi::SQLITE_OK
        }
    }))
    .unwrap_or(ffi::SQLITE_IOERR_TRUNCATE)
}

static METHODS: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 3,
    xClose: Some(close),
    xRead: Some(forwarding::read),
    xWrite: Some(write),
    xTruncate: Some(truncate),
    xSync: Some(sync),
    xFileSize: Some(forwarding::file_size),
    xLock: Some(forwarding::lock),
    xUnlock: Some(forwarding::unlock),
    xCheckReservedLock: Some(forwarding::check_reserved),
    xFileControl: Some(file_control),
    xSectorSize: Some(forwarding::sector_size),
    xDeviceCharacteristics: Some(forwarding::device_characteristics),
    xShmMap: Some(forwarding::shm_map),
    xShmLock: Some(shm_lock),
    xShmBarrier: Some(forwarding::shm_barrier),
    xShmUnmap: Some(forwarding::shm_unmap),
    xFetch: Some(forwarding::no_mmap_fetch),
    xUnfetch: Some(forwarding::no_mmap_unfetch),
};

// Journals and WAL files do not provide the main database's shared-memory
// methods on every platform. Do not advertise callbacks the parent lacks.
static NON_MAIN_METHODS: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 1,
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
    ..METHODS
};

#[cfg(test)]
mod method_tests {
    use super::*;

    #[test]
    fn main_requires_shared_memory_and_all_files_require_base_io() {
        let complete = METHODS;
        let missing_shm = ffi::sqlite3_io_methods {
            xShmMap: None,
            ..complete
        };
        let missing_io = ffi::sqlite3_io_methods {
            xWrite: None,
            ..missing_shm
        };
        let mut file = ffi::sqlite3_file {
            pMethods: ptr::addr_of!(complete),
        };
        // SAFETY: the local file and its method table stay live for each check.
        unsafe {
            assert!(forwarding::supports_v1(&mut file));
            assert!(forwarding::supports_v3(&mut file));
            file.pMethods = ptr::addr_of!(missing_shm);
            assert!(forwarding::supports_v1(&mut file));
            assert!(!forwarding::supports_v3(&mut file));
            file.pMethods = ptr::addr_of!(missing_io);
            assert!(!forwarding::supports_v1(&mut file));
            assert!(!forwarding::supports_v3(&mut file));
        }
    }

    #[test]
    fn non_main_table_does_not_advertise_shared_memory_or_mmap() {
        assert_eq!(NON_MAIN_METHODS.iVersion, 1);
        assert!(NON_MAIN_METHODS.xWrite.is_some());
        assert!(NON_MAIN_METHODS.xTruncate.is_some());
        assert!(NON_MAIN_METHODS.xSync.is_some());
        assert!(NON_MAIN_METHODS.xShmMap.is_none());
        assert!(NON_MAIN_METHODS.xShmLock.is_none());
        assert!(NON_MAIN_METHODS.xShmBarrier.is_none());
        assert!(NON_MAIN_METHODS.xShmUnmap.is_none());
        assert!(NON_MAIN_METHODS.xFetch.is_none());
        assert!(NON_MAIN_METHODS.xUnfetch.is_none());
    }
}
