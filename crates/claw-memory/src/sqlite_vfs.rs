//! Internal SQLite VFS forwarding shared by managed writes and backup.
//!
//! Policy stays in the two callers: this module only delegates SQLite's ABI.

use std::cell::UnsafeCell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr;

use libsqlite3_sys as ffi;

mod managed;
mod wal;

#[cfg(test)]
mod managed_tests;

pub use managed::{WalBootstrap, WalVfsDatabase};
pub use wal::{WalGrant, WalReceipts};

/// Prefix of a registered VFS wrapper. SQLite may mutate the registry link.
#[doc(hidden)]
#[repr(C)]
pub struct VfsPrefix {
    pub vfs: UnsafeCell<ffi::sqlite3_vfs>,
    pub parent: *mut ffi::sqlite3_vfs,
}

/// Prefix of a file wrapper whose delegated file stays live until close.
#[doc(hidden)]
#[repr(C)]
pub struct FilePrefix {
    pub file: ffi::sqlite3_file,
    pub delegated: *mut ffi::sqlite3_file,
}

// SQLite calls these only with a live prefix and its registered parent.
// Read individual parent fields: SQLite may mutate the VFS registry link.
macro_rules! forward_vfs {
    ($function:ident, $method:ident, ($($arg:ident: $ty:ty),*) -> $ret:ty, $fallback:expr) => {
        #[doc(hidden)]
        #[doc = "# Safety\nSQLite must provide a live VfsPrefix and valid callback arguments."]
        pub unsafe extern "C" fn $function(vfs: *mut ffi::sqlite3_vfs, $($arg: $ty),*) -> $ret {
            // SAFETY: the registered VFS begins with VfsPrefix; its parent and
            // the original arguments remain live for the delegated call.
            unsafe {
                let prefix = vfs.cast::<VfsPrefix>();
                let parent = ptr::addr_of!((*prefix).parent).read();
                match ptr::addr_of!((*parent).$method).read() {
                    Some(callback) => callback(parent, $($arg),*),
                    None => $fallback,
                }
            }
        }
    };
}

forward_vfs!(delete, xDelete, (name: *const c_char, sync: c_int) -> c_int, ffi::SQLITE_IOERR_DELETE);
forward_vfs!(access, xAccess, (name: *const c_char, flags: c_int, result: *mut c_int) -> c_int, ffi::SQLITE_IOERR_ACCESS);
forward_vfs!(full_pathname, xFullPathname, (name: *const c_char, size: c_int, output: *mut c_char) -> c_int, ffi::SQLITE_CANTOPEN);
forward_vfs!(dl_open, xDlOpen, (name: *const c_char) -> *mut c_void, ptr::null_mut());
forward_vfs!(dl_error, xDlError, (size: c_int, output: *mut c_char) -> (), ());
#[doc(hidden)]
pub type DlSymbol = Option<unsafe extern "C" fn(*mut ffi::sqlite3_vfs, *mut c_void, *const c_char)>;
forward_vfs!(dl_sym, xDlSym, (handle: *mut c_void, symbol: *const c_char) -> DlSymbol, None);
forward_vfs!(dl_close, xDlClose, (handle: *mut c_void) -> (), ());
forward_vfs!(randomness, xRandomness, (size: c_int, output: *mut c_char) -> c_int, 0);
forward_vfs!(sleep, xSleep, (microseconds: c_int) -> c_int, 0);
forward_vfs!(current_time, xCurrentTime, (time: *mut f64) -> c_int, ffi::SQLITE_ERROR);
forward_vfs!(last_error, xGetLastError, (size: c_int, output: *mut c_char) -> c_int, 0);
forward_vfs!(current_time_int64, xCurrentTimeInt64, (time: *mut ffi::sqlite3_int64) -> c_int, ffi::SQLITE_ERROR);
forward_vfs!(set_system_call, xSetSystemCall, (name: *const c_char, call: ffi::sqlite3_syscall_ptr) -> c_int, ffi::SQLITE_NOTFOUND);
forward_vfs!(get_system_call, xGetSystemCall, (name: *const c_char) -> ffi::sqlite3_syscall_ptr, None);
forward_vfs!(next_system_call, xNextSystemCall, (name: *const c_char) -> *const c_char, ptr::null());

// The prefix and delegated file are valid for the duration of each call.
macro_rules! forward_file {
    ($function:ident, $method:ident, ($($arg:ident: $ty:ty),*) -> $ret:ty, $fallback:expr) => {
        #[doc(hidden)]
        #[doc = "# Safety\nSQLite must provide a live FilePrefix and valid callback arguments."]
        pub unsafe extern "C" fn $function(file: *mut ffi::sqlite3_file, $($arg: $ty),*) -> $ret {
            // SAFETY: the file begins with FilePrefix; the delegated file and
            // its method table remain live until the wrapper closes.
            unsafe {
                let prefix = file.cast::<FilePrefix>();
                let delegated = ptr::addr_of!((*prefix).delegated).read();
                let methods = ptr::addr_of!((*delegated).pMethods).read();
                match ptr::addr_of!((*methods).$method).read() {
                    Some(callback) => callback(delegated, $($arg),*),
                    None => $fallback,
                }
            }
        }
    };
}

forward_file!(close, xClose, () -> c_int, ffi::SQLITE_IOERR_CLOSE);
forward_file!(read, xRead, (buffer: *mut c_void, amount: c_int, offset: ffi::sqlite3_int64) -> c_int, ffi::SQLITE_IOERR_READ);
forward_file!(write, xWrite, (buffer: *const c_void, amount: c_int, offset: ffi::sqlite3_int64) -> c_int, ffi::SQLITE_IOERR_WRITE);
forward_file!(truncate, xTruncate, (size: ffi::sqlite3_int64) -> c_int, ffi::SQLITE_IOERR_TRUNCATE);
forward_file!(sync, xSync, (flags: c_int) -> c_int, ffi::SQLITE_IOERR_FSYNC);
forward_file!(file_size, xFileSize, (size: *mut ffi::sqlite3_int64) -> c_int, ffi::SQLITE_IOERR_FSTAT);
forward_file!(lock, xLock, (kind: c_int) -> c_int, ffi::SQLITE_IOERR_LOCK);
forward_file!(unlock, xUnlock, (kind: c_int) -> c_int, ffi::SQLITE_IOERR_UNLOCK);
forward_file!(check_reserved, xCheckReservedLock, (result: *mut c_int) -> c_int, ffi::SQLITE_IOERR_CHECKRESERVEDLOCK);
forward_file!(file_control, xFileControl, (operation: c_int, argument: *mut c_void) -> c_int, ffi::SQLITE_NOTFOUND);
forward_file!(sector_size, xSectorSize, () -> c_int, 0);
forward_file!(device_characteristics, xDeviceCharacteristics, () -> c_int, 0);
forward_file!(shm_map, xShmMap, (page: c_int, size: c_int, extend: c_int, output: *mut *mut c_void) -> c_int, ffi::SQLITE_IOERR_SHMMAP);
/// Forward a shared-memory lock without racing Windows' native lock bookkeeping.
///
/// # Safety
/// SQLite must provide a live FilePrefix and valid lock arguments.
#[doc(hidden)]
pub unsafe extern "C" fn shm_lock(
    file: *mut ffi::sqlite3_file,
    offset: c_int,
    count: c_int,
    flags: c_int,
) -> c_int {
    // shortcut: serialize SQLite 3.51.3 Windows SHM bookkeeping; remove after a verified native fix.
    #[cfg(windows)]
    static SHM_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[cfg(windows)]
    let _guard = match SHM_LOCK.lock() {
        Ok(guard) => guard,
        Err(_) => return ffi::SQLITE_IOERR_SHMLOCK,
    };
    // SAFETY: the delegated file and its method table remain live until close.
    unsafe {
        let prefix = file.cast::<FilePrefix>();
        let delegated = ptr::addr_of!((*prefix).delegated).read();
        let methods = ptr::addr_of!((*delegated).pMethods).read();
        match ptr::addr_of!((*methods).xShmLock).read() {
            Some(callback) => callback(delegated, offset, count, flags),
            None => ffi::SQLITE_IOERR_SHMLOCK,
        }
    }
}
forward_file!(shm_barrier, xShmBarrier, () -> (), ());
forward_file!(shm_unmap, xShmUnmap, (delete: c_int) -> c_int, ffi::SQLITE_IOERR_SHMOPEN);

/// Check the delegated file's mandatory version-1 callbacks.
///
/// # Safety
/// `file` must be a live SQLite file initialized by the parent VFS.
#[doc(hidden)]
pub unsafe fn supports_v1(file: *mut ffi::sqlite3_file) -> bool {
    // SAFETY: SQLite owns this file and its method table through xClose.
    unsafe {
        if file.is_null() || (*file).pMethods.is_null() {
            return false;
        }
        let methods = (*file).pMethods;
        if (*methods).iVersion < 1 {
            return false;
        }
        (*methods).xClose.is_some()
            && (*methods).xRead.is_some()
            && (*methods).xWrite.is_some()
            && (*methods).xTruncate.is_some()
            && (*methods).xSync.is_some()
            && (*methods).xFileSize.is_some()
            && (*methods).xLock.is_some()
            && (*methods).xUnlock.is_some()
            && (*methods).xCheckReservedLock.is_some()
            && (*methods).xFileControl.is_some()
            && (*methods).xSectorSize.is_some()
            && (*methods).xDeviceCharacteristics.is_some()
    }
}

/// Check the delegated file's mandatory version-3 callbacks.
///
/// # Safety
/// `file` must be a live SQLite file initialized by the parent VFS.
#[doc(hidden)]
pub unsafe fn supports_v3(file: *mut ffi::sqlite3_file) -> bool {
    // SAFETY: SQLite owns this file and its method table through xClose.
    unsafe {
        if file.is_null() || (*file).pMethods.is_null() {
            return false;
        }
        let methods = (*file).pMethods;
        if (*methods).iVersion < 3 || !supports_v1(file) {
            return false;
        }
        (*methods).xShmMap.is_some()
            && (*methods).xShmLock.is_some()
            && (*methods).xShmBarrier.is_some()
            && (*methods).xShmUnmap.is_some()
    }
}

/// Force SQLite to use xRead instead of a memory mapping.
///
/// # Safety
/// SQLite must supply a writable output pointer.
#[doc(hidden)]
pub unsafe extern "C" fn no_mmap_fetch(
    _: *mut ffi::sqlite3_file,
    _: ffi::sqlite3_int64,
    _: c_int,
    output: *mut *mut c_void,
) -> c_int {
    // SAFETY: xFetch's output pointer is supplied by SQLite.
    unsafe { *output = ptr::null_mut() };
    ffi::SQLITE_OK
}

/// Complete an xUnfetch request after mmap has been disabled.
///
/// # Safety
/// SQLite must call this as an xUnfetch callback.
#[doc(hidden)]
pub unsafe extern "C" fn no_mmap_unfetch(
    _: *mut ffi::sqlite3_file,
    _: ffi::sqlite3_int64,
    _: *mut c_void,
) -> c_int {
    ffi::SQLITE_OK
}
