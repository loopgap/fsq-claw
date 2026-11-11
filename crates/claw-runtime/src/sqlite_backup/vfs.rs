//! SQLite VFS used only by one backup worker.
//!
//! SQLite owns the callback invocations. Every callback forwards to the same
//! underlying VFS/file, except that reads and writes acquire IO tokens first
//! and mmap fetches are disabled. The registered context outlives every file.

use std::cell::{Cell, UnsafeCell};
use std::ffi::{CString, c_int, c_void};
use std::mem::{align_of, size_of};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use claw_api::ClawError;
use claw_memory::sqlite_vfs::{self as forwarding, FilePrefix, VfsPrefix};
use libsqlite3_sys as ffi;

use super::IoBudget;

// SQLite supplies storage aligned for any sqlite3_file implementation. The
// delegated file follows this header at an 8-byte-aligned offset.
#[repr(C)]
struct WrappedFile {
    prefix: FilePrefix,
    budget: *const IoBudget,
}

const FILE_OFFSET: usize = (size_of::<WrappedFile>() + 7) & !7;

#[repr(C)]
struct Context {
    // SQLite's process-wide VFS registry may change pNext independently of
    // this worker, so the registered C object is interior-mutable.
    prefix: VfsPrefix,
    budget: Arc<IoBudget>,
    _name: CString,
    connections: Rc<Cell<usize>>,
}

/// A registered non-default VFS. It is constructed and used on one worker.
pub(super) struct LimitedVfs {
    // Owns a Box converted to a raw pointer while SQLite may mutate its vfs.
    context: *mut Context,
}

impl LimitedVfs {
    pub(super) fn new(budget: Arc<IoBudget>) -> Result<Self, ClawError> {
        budget.check()?;
        // SAFETY: SQLite owns the default VFS for the lifetime of the process;
        // registration below never changes the default or frees this pointer.
        let parent = unsafe { ffi::sqlite3_vfs_find(ptr::null()) };
        if parent.is_null() {
            return Err(ClawError::Execution(
                "SQLite default VFS unavailable".to_string(),
            ));
        }
        // SAFETY: the first field is present in every SQLite VFS version.
        let version = unsafe { parent.cast::<c_int>().read() };
        if version < 3 {
            return Err(ClawError::Execution(
                "SQLite VFS version 3 is required for bounded backup".to_string(),
            ));
        }
        // SAFETY: a version-3 VFS has these immutable fields. Read them by
        // field projection: SQLite may concurrently update its pNext link.
        let (parent_file_size, parent_open) = unsafe {
            (
                ptr::addr_of!((*parent).szOsFile).read(),
                ptr::addr_of!((*parent).xOpen).read(),
            )
        };
        if parent_file_size <= 0 || parent_open.is_none() {
            return Err(ClawError::Execution(
                "SQLite VFS cannot open files".to_string(),
            ));
        }
        let size = FILE_OFFSET
            .checked_add(
                usize::try_from(parent_file_size).map_err(|_| {
                    ClawError::Execution("invalid SQLite VFS file size".to_string())
                })?,
            )
            .and_then(|size| c_int::try_from(size).ok())
            .ok_or_else(|| ClawError::ResourceLimit("SQLite VFS file size overflow".to_string()))?;
        if !FILE_OFFSET.is_multiple_of(align_of::<ffi::sqlite3_file>()) {
            return Err(ClawError::Execution(
                "SQLite VFS file alignment unavailable".to_string(),
            ));
        }
        let name = CString::new(format!("claw-backup-{}", uuid::Uuid::new_v4()))
            .map_err(|error| ClawError::Execution(error.to_string()))?;
        let connections = Rc::new(Cell::new(0));
        // SAFETY: these fields belong to the live default VFS and are not its
        // mutable registry link. No reference to the complete VFS is formed.
        let vfs = unsafe {
            ffi::sqlite3_vfs {
                iVersion: 3,
                szOsFile: size,
                mxPathname: ptr::addr_of!((*parent).mxPathname).read(),
                pNext: ptr::null_mut(),
                zName: name.as_ptr(),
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
        let context = Box::into_raw(Box::new(Context {
            prefix: VfsPrefix {
                vfs: UnsafeCell::new(vfs),
                parent,
            },
            budget,
            _name: name,
            connections,
        }));
        // SAFETY: UnsafeCell is transparent and vfs is Context's first field;
        // the raw allocation remains owned until all connections close and
        // unregister succeeds. makeDflt=0 does not change the default VFS.
        let registered =
            unsafe { ptr::addr_of_mut!((*context).prefix.vfs).cast::<ffi::sqlite3_vfs>() };
        let result = unsafe { ffi::sqlite3_vfs_register(registered, 0) };
        if result != ffi::SQLITE_OK {
            // SAFETY: a failed SQLite registration did not retain this object.
            unsafe { drop(Box::from_raw(context)) };
            return Err(ClawError::Database(format!(
                "register backup VFS failed: {result}"
            )));
        }
        Ok(Self { context })
    }

    pub(super) fn name(&self) -> Result<&std::ffi::CStr, ClawError> {
        if self.context.is_null() {
            return Err(ClawError::Execution(
                "backup VFS is no longer available".to_string(),
            ));
        }
        // SAFETY: this field is immutable until self drops, and is disjoint
        // from the VFS registry link SQLite can mutate.
        Ok(unsafe { (&*ptr::addr_of!((*self.context)._name)).as_c_str() })
    }

    pub(super) fn connections(&self) -> Result<Rc<Cell<usize>>, ClawError> {
        if self.context.is_null() {
            return Err(ClawError::Execution(
                "backup VFS is no longer available".to_string(),
            ));
        }
        // SAFETY: the Rc belongs only to this worker and is disjoint from vfs.
        Ok(unsafe { Rc::clone(&*ptr::addr_of!((*self.context).connections)) })
    }
}

impl Drop for LimitedVfs {
    fn drop(&mut self) {
        let context = std::mem::replace(&mut self.context, ptr::null_mut());
        if context.is_null() {
            return;
        }
        // SAFETY: only this worker touches connections; this is a reference to
        // that field, not the registered VFS or the containing Context.
        if unsafe { (&*ptr::addr_of!((*context).connections)).get() } != 0 {
            // A failed sqlite3_close must not leave SQLite pointing at freed
            // callbacks or budget. Retain the complete context on this fault.
            tracing::error!("backup VFS retained because a SQLite connection did not close");
            // SAFETY: budget remains live in the intentionally retained raw
            // allocation and is disjoint from SQLite's VFS registry link.
            unsafe { &*ptr::addr_of!((*context).budget) }
                .unclosed
                .store(true, std::sync::atomic::Ordering::Release);
            return;
        }
        // SAFETY: all backup connections/files have closed, and the pointer is
        // the registered address. Only this worker opens the unique VFS name.
        let registered =
            unsafe { ptr::addr_of_mut!((*context).prefix.vfs).cast::<ffi::sqlite3_vfs>() };
        if unsafe { ffi::sqlite3_vfs_unregister(registered) } != ffi::SQLITE_OK {
            tracing::error!("backup VFS retained because unregister failed");
            // SAFETY: the failed unregister leaves the raw allocation live.
            unsafe { &*ptr::addr_of!((*context).budget) }
                .unclosed
                .store(true, std::sync::atomic::Ordering::Release);
        } else {
            // SAFETY: unregister succeeded and all private connections have
            // closed, so SQLite can no longer call into this owned allocation.
            unsafe { drop(Box::from_raw(context)) };
        }
    }
}

unsafe extern "C" fn open(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    file: *mut ffi::sqlite3_file,
    flags: c_int,
    output: *mut c_int,
) -> c_int {
    // SAFETY: SQLite allocated `szOsFile` aligned bytes for this VFS. The
    // trailing region has the parent's full szOsFile and remains live until
    // SQLite closes the wrapper; parent and budget live in the registered Box.
    unsafe {
        let context = vfs.cast::<Context>();
        let parent = ptr::addr_of!((*context).prefix.parent).read();
        let budget = Arc::as_ptr(&*ptr::addr_of!((*context).budget));
        let delegated = file
            .cast::<u8>()
            .add(FILE_OFFSET)
            .cast::<ffi::sqlite3_file>();
        ptr::write_bytes(
            delegated.cast::<u8>(),
            0,
            ptr::addr_of!((*parent).szOsFile).read() as usize,
        );
        let wrapper = file.cast::<WrappedFile>();
        ptr::write(
            wrapper,
            WrappedFile {
                prefix: FilePrefix {
                    file: ffi::sqlite3_file {
                        pMethods: ptr::null(),
                    },
                    delegated,
                },
                budget,
            },
        );
        let Some(callback) = ptr::addr_of!((*parent).xOpen).read() else {
            return ffi::SQLITE_CANTOPEN;
        };
        let result = callback(parent, name, delegated, flags, output);
        if result != ffi::SQLITE_OK {
            if !(*delegated).pMethods.is_null()
                && let Some(close) = (*(*delegated).pMethods).xClose
            {
                close(delegated);
            }
            return result;
        }
        if (*delegated).pMethods.is_null() {
            return ffi::SQLITE_CANTOPEN;
        }
        // Gate by file kind, matching claw-memory's managed VFS: only the main
        // database file must provide the version-3 surface; journals, WAL and
        // SHM files need the version-1 callbacks (supports_v3 already includes
        // supports_v1).
        let is_main_db = flags & ffi::SQLITE_OPEN_MAIN_DB != 0;
        let supported = if is_main_db {
            forwarding::supports_v3(delegated)
        } else {
            forwarding::supports_v1(delegated)
        };
        if !supported {
            // SQLite guarantees xClose is in every version of this table.
            if let Some(close) = (*(*delegated).pMethods).xClose {
                close(delegated);
            }
            (&*budget).record_fault(&ClawError::Execution(
                "bounded backup VFS callbacks unavailable".to_string(),
            ));
            return ffi::SQLITE_CANTOPEN;
        }
        (*file).pMethods = &METHODS_V3;
        ffi::SQLITE_OK
    }
}

unsafe extern "C" fn truncate(file: *mut ffi::sqlite3_file, size: ffi::sqlite3_int64) -> c_int {
    // SAFETY: SQLite owns the live wrapper and delegated file for this call.
    unsafe {
        let wrapper = &*file.cast::<WrappedFile>();
        let budget = &*wrapper.budget;
        if let Err(error) = budget.check() {
            budget.record_fault(&error);
            return ffi::SQLITE_IOERR_TRUNCATE;
        }
        forwarding::truncate(file, size)
    }
}

unsafe extern "C" fn sync(file: *mut ffi::sqlite3_file, flags: c_int) -> c_int {
    // SAFETY: SQLite owns the live wrapper and delegated file for this call.
    unsafe {
        let wrapper = &*file.cast::<WrappedFile>();
        let budget = &*wrapper.budget;
        if let Err(error) = budget.check() {
            budget.record_fault(&error);
            return ffi::SQLITE_IOERR_FSYNC;
        }
        forwarding::sync(file, flags)
    }
}

unsafe extern "C" fn read(
    file: *mut ffi::sqlite3_file,
    buffer: *mut c_void,
    amount: c_int,
    offset: ffi::sqlite3_int64,
) -> c_int {
    // SAFETY: SQLite passes a live WrappedFile and writable buffer of `amount`
    // bytes. The delegated file and budget outlive every callback.
    unsafe {
        let wrapper = &*file.cast::<WrappedFile>();
        let budget = &*wrapper.budget;
        let Ok(amount_u64) = u64::try_from(amount) else {
            return ffi::SQLITE_IOERR_READ;
        };
        if let Err(error) = budget.read(amount_u64) {
            budget.record_fault(&error);
            return ffi::SQLITE_IOERR_READ;
        }
        #[cfg(test)]
        if let Err(error) = budget.test_pause_in_read() {
            budget.record_fault(&error);
            return ffi::SQLITE_IOERR_READ;
        }
        forwarding::read(file, buffer, amount, offset)
    }
}

unsafe extern "C" fn write(
    file: *mut ffi::sqlite3_file,
    buffer: *const c_void,
    amount: c_int,
    offset: ffi::sqlite3_int64,
) -> c_int {
    // SAFETY: SQLite passes a live WrappedFile and readable buffer of `amount`
    // bytes. Charge the requested bytes even if the delegated write fails.
    unsafe {
        let wrapper = &*file.cast::<WrappedFile>();
        let budget = &*wrapper.budget;
        let Ok(amount_u64) = u64::try_from(amount) else {
            return ffi::SQLITE_IOERR_WRITE;
        };
        if let Err(error) = budget.write(amount_u64) {
            budget.record_fault(&error);
            return ffi::SQLITE_IOERR_WRITE;
        }
        forwarding::write(file, buffer, amount, offset)
    }
}

unsafe extern "C" fn file_control(
    file: *mut ffi::sqlite3_file,
    operation: c_int,
    argument: *mut c_void,
) -> c_int {
    // SAFETY: SQLite supplies the operation-specific argument. Disabling mmap
    // also ensures xRead is the only path for database contents.
    unsafe {
        if operation == ffi::SQLITE_FCNTL_MMAP_SIZE && !argument.is_null() {
            *argument.cast::<ffi::sqlite3_int64>() = 0;
            return ffi::SQLITE_OK;
        }
        if operation == ffi::SQLITE_FCNTL_SIZE_HINT {
            // This is only an optional preallocation hint. Some native VFSes
            // implement it by writing directly, outside their xWrite callback;
            // ignoring the hint keeps backup writes on the accounted path.
            return ffi::SQLITE_OK;
        }
        forwarding::file_control(file, operation, argument)
    }
}

const METHODS: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 3,
    xClose: Some(forwarding::close),
    xRead: Some(read),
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
    xShmLock: Some(forwarding::shm_lock),
    xShmBarrier: Some(forwarding::shm_barrier),
    xShmUnmap: Some(forwarding::shm_unmap),
    xFetch: Some(forwarding::no_mmap_fetch),
    xUnfetch: Some(forwarding::no_mmap_unfetch),
};
static METHODS_V3: ffi::sqlite3_io_methods = METHODS;
