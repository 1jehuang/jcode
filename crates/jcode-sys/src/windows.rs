//! Win32 FFI behind safe wrappers.
//!
//! Every function here owns the handles and buffers it hands to the OS, so
//! callers never touch raw pointers.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, LocalFree, STILL_ACTIVE};

/// Inherit flags for [`set_owner_only_acl`].
pub use windows_sys::Win32::Security::{ACE_FLAGS, SUB_CONTAINERS_AND_OBJECTS_INHERIT};

/// Closes a handle on drop.
struct OwnedRawHandle(HANDLE);

impl Drop for OwnedRawHandle {
    fn drop(&mut self) {
        // SAFETY: the wrapper is only built from a valid handle the OS returned
        // to us, and it is closed exactly once here.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Replace the DACL of `path` with one protected full-control ACE for the
/// current process user. `inheritance` controls ACE propagation to new
/// children (0 for files).
pub fn set_owner_only_acl(path: &Path, inheritance: ACE_FLAGS) -> io::Result<()> {
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, SET_ACCESS, SetEntriesInAclW, TRUSTEE_IS_SID, TRUSTEE_IS_USER,
        TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetTokenInformation, InitializeSecurityDescriptor,
        PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, SECURITY_DESCRIPTOR,
        SetFileSecurityW, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut raw_token = null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle; raw_token is a valid
    // out pointer for the duration of the call.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedRawHandle(raw_token);

    let mut needed = 0u32;
    // SAFETY: a null buffer of length 0 is the documented size query.
    unsafe {
        GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    // TOKEN_USER contains pointer-aligned data followed by its SID. A usize
    // buffer gives the cast the alignment required by the Windows ABI.
    let word = std::mem::size_of::<usize>();
    let mut token_user = vec![0usize; (needed as usize).div_ceil(word)];
    // SAFETY: the buffer is at least `needed` bytes and lives across the call.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            token_user.as_mut_ptr().cast::<c_void>(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the aligned buffer holds a TOKEN_USER
    // whose SID pointer points into the same buffer, which outlives `user`.
    let user = unsafe { &*(token_user.as_ptr().cast::<TOKEN_USER>()) };

    let access = EXPLICIT_ACCESS_W {
        grfAccessPermissions: GENERIC_ALL,
        grfAccessMode: SET_ACCESS,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: user.User.Sid.cast::<u16>(),
        },
    };
    let mut acl = null_mut();
    // SAFETY: `access` is a valid single entry; acl is a valid out pointer.
    let acl_status = unsafe { SetEntriesInAclW(1, &access, null(), &mut acl) };
    if acl_status != 0 {
        return Err(io::Error::from_raw_os_error(acl_status as i32));
    }

    // SetNamedSecurityInfoW propagates inheritable ACEs to existing children,
    // turning an auth.json write into a permission walk of the entire home.
    // SetFileSecurityW changes only this object.
    let apply = || -> io::Result<()> {
        // SAFETY: SECURITY_DESCRIPTOR is plain data; zero is a valid initial state.
        let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let descriptor_ptr = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast::<c_void>();
        // SAFETY: descriptor_ptr points to a live, writable descriptor.
        // SECURITY_DESCRIPTOR_REVISION is 1 in the Windows ABI.
        if unsafe { InitializeSecurityDescriptor(descriptor_ptr, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: descriptor is initialized and acl stays alive until LocalFree below.
        if unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, acl, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: descriptor is initialized.
        if unsafe {
            SetSecurityDescriptorControl(descriptor_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let wide_path = wide_null(path);
        // SAFETY: wide_path is NUL-terminated and descriptor is fully set up.
        if unsafe {
            SetFileSecurityW(
                wide_path.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor_ptr,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let result = apply();
    // SAFETY: acl was allocated by SetEntriesInAclW and is freed exactly once.
    unsafe {
        LocalFree(acl.cast::<c_void>());
    }
    result
}

/// Memory counters of the current process.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessMemoryCounters {
    pub working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub private_bytes: u64,
}

/// Query `GetProcessMemoryInfo` for the current process.
pub fn current_process_memory() -> io::Result<ProcessMemoryCounters> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: this C structure contains only integer fields, so zero is valid.
    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: GetCurrentProcess returns a pseudo-handle (not closed). The API
    // accepts the EX structure through the base pointer with its full size.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessMemoryCounters {
        working_set_bytes: counters.WorkingSetSize as u64,
        peak_working_set_bytes: counters.PeakWorkingSetSize as u64,
        private_bytes: counters.PrivateUsage as u64,
    })
}

fn open_process(access: u32, pid: u32) -> io::Result<OwnedRawHandle> {
    use windows_sys::Win32::System::Threading::OpenProcess;
    // SAFETY: integer arguments only; the returned handle is checked and owned.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(OwnedRawHandle(handle))
    }
}

/// Whether process `pid` exists and has not exited.
pub fn is_process_running(pid: u32) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let Ok(handle) = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid) else {
        return false;
    };
    let mut exit_code = 0u32;
    // SAFETY: handle is valid and owned; exit_code is a valid out pointer.
    let ok = unsafe { GetExitCodeProcess(handle.0, &mut exit_code) };
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

/// Terminate process `pid` with `exit_code`.
pub fn terminate_process(pid: u32, exit_code: u32) -> io::Result<()> {
    use windows_sys::Win32::System::Threading::{PROCESS_TERMINATE, TerminateProcess};
    let handle = open_process(PROCESS_TERMINATE, pid)?;
    // SAFETY: handle is valid, owned, and opened with PROCESS_TERMINATE.
    if unsafe { TerminateProcess(handle.0, exit_code) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Enable ANSI escape processing on the stderr console. Returns whether VT
/// processing is active afterwards.
pub fn enable_stderr_vt_processing() -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
        STD_ERROR_HANDLE, SetConsoleMode,
    };
    // SAFETY: GetStdHandle takes an integer and returns a borrowed handle.
    let handle = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: handle is a valid std handle; mode is a valid out pointer.
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return false;
    }
    if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
        return true;
    }
    // SAFETY: handle is a valid console handle; mode is an integer.
    unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0 }
}

/// Call `SetThreadExecutionState(flags)` for the current thread. Returns the
/// previous state, or the OS error if the call failed.
pub fn set_thread_execution_state(flags: u32) -> io::Result<u32> {
    use windows_sys::Win32::System::Power::SetThreadExecutionState;
    // SAFETY: integer argument only; affects only this thread's power request.
    let previous = unsafe { SetThreadExecutionState(flags) };
    if previous == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(previous)
    }
}

/// Overlapped (asynchronous) I/O on a handle opened with
/// `FILE_FLAG_OVERLAPPED`, exposed as blocking calls.
pub mod overlapped {
    use std::cell::UnsafeCell;
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NOT_FOUND, ERROR_OPERATION_ABORTED, WAIT_FAILED,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    pub use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    /// The buffer for one transfer.
    pub enum Transfer<'b> {
        Read(&'b mut [u8]),
        Write(&'b [u8]),
    }

    /// What the caller's gate decided while holding its submission lock.
    pub enum Gate<G> {
        /// Start the transfer. `guard` is dropped right after submission.
        Proceed {
            guard: G,
            timeout: Option<Duration>,
        },
        /// Do not start anything.
        Skip,
    }

    /// Cancel every pending I/O request on `file` issued by any thread.
    /// Succeeds when there was nothing to cancel.
    pub fn cancel_all(file: &std::fs::File) -> io::Result<()> {
        // SAFETY: the handle is borrowed from a live File; a null OVERLAPPED
        // pointer means "all requests", which touches no caller memory.
        if unsafe { CancelIoEx(file.as_raw_handle(), std::ptr::null()) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
                return Err(error);
            }
        }
        Ok(())
    }

    /// Run one overlapped read or write to completion.
    ///
    /// `gate` runs after per-operation resources exist and before submission,
    /// so a caller can hold a lock across its shutdown check and the submit.
    /// Returns `Ok(None)` if the gate skipped. A read timeout cancels the
    /// request and reports `TimedOut`. The OVERLAPPED, event, and buffer are
    /// all owned by this stack frame, and completion is always awaited before
    /// it returns or unwinds, so the kernel never writes into freed memory.
    pub fn transfer<G>(
        file: &std::fs::File,
        transfer: Transfer<'_>,
        gate: impl FnOnce() -> io::Result<Gate<G>>,
    ) -> io::Result<Option<usize>> {
        let mut operation = Operation::new(file)?;
        let (guard, timeout) = match gate()? {
            Gate::Proceed { guard, timeout } => (guard, timeout),
            Gate::Skip => return Ok(None),
        };
        let handle = file.as_raw_handle();
        let overlapped = operation.overlapped.get();
        let started = match transfer {
            Transfer::Read(buf) => {
                let len = buf.len().min(u32::MAX as usize) as u32;
                // SAFETY: buf and overlapped outlive the request, because
                // `operation` waits for completion before this frame ends.
                unsafe { ReadFile(handle, buf.as_mut_ptr(), len, std::ptr::null_mut(), overlapped) }
            }
            Transfer::Write(buf) => {
                let len = buf.len().min(u32::MAX as usize) as u32;
                // SAFETY: as above, for a read-only buffer.
                unsafe { WriteFile(handle, buf.as_ptr(), len, std::ptr::null_mut(), overlapped) }
            }
        };
        if started == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(code) if code == ERROR_IO_PENDING as i32 => operation.pending = true,
                // Message-mode reads may complete with a valid short buffer.
                Some(code) if code == ERROR_MORE_DATA as i32 => {}
                _ => return Err(error),
            }
        }
        drop(guard);
        operation.complete(timeout).map(Some)
    }

    /// RAII cancellation is essential: even an error waiting for the event must
    /// drain pending I/O before its OVERLAPPED, event, or buffer is freed.
    struct Operation<'a> {
        handle: &'a std::fs::File,
        event: OwnedHandle,
        // The kernel mutates this while requests are pending. Never
        // manufacture a Rust reference to the contents during that time.
        overlapped: Box<UnsafeCell<OVERLAPPED>>,
        pending: bool,
    }

    impl<'a> Operation<'a> {
        fn new(handle: &'a std::fs::File) -> io::Result<Self> {
            // A distinct manual-reset event per operation permits simultaneous
            // reads and writes on the same handle.
            // SAFETY: null security attributes and name are permitted.
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: event is a fresh, valid handle that nothing else owns.
            let event = unsafe { OwnedHandle::from_raw_handle(event) };
            // SAFETY: OVERLAPPED is plain data; all-zero is its documented init.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.as_raw_handle();
            Ok(Self {
                handle,
                event,
                overlapped: Box::new(UnsafeCell::new(overlapped)),
                pending: false,
            })
        }

        fn cancel(&self) {
            // Cancellation can race normal completion (ERROR_NOT_FOUND). Either
            // way GetOverlappedResult must observe completion before cleanup.
            // SAFETY: handle and overlapped are alive; CancelIoEx only reads
            // the OVERLAPPED address as a request identifier.
            unsafe { CancelIoEx(self.handle.as_raw_handle(), self.overlapped.get()) };
        }

        fn complete(&mut self, timeout: Option<Duration>) -> io::Result<usize> {
            let mut timed_out = false;
            if self.pending
                && let Some(timeout) = timeout
            {
                let start = Instant::now();
                loop {
                    // Round up sub-millisecond waits and never turn a finite
                    // timeout into INFINITE. Long timeouts wait in chunks.
                    let remaining = timeout.saturating_sub(start.elapsed());
                    let millis = if remaining.is_zero() {
                        0
                    } else {
                        remaining
                            .as_millis()
                            .saturating_add(1)
                            .min(u128::from(u32::MAX - 1)) as u32
                    };
                    // SAFETY: the event handle is owned by self and alive.
                    let result = unsafe { WaitForSingleObject(self.event.as_raw_handle(), millis) };
                    match result {
                        WAIT_OBJECT_0 => break,
                        WAIT_TIMEOUT if start.elapsed() < timeout => continue,
                        WAIT_TIMEOUT => {
                            timed_out = true;
                            self.cancel();
                            break;
                        }
                        WAIT_FAILED => return Err(io::Error::last_os_error()),
                        _ => return Err(io::Error::other("unexpected overlapped wait result")),
                    }
                }
            }
            let mut transferred = 0;
            // Even after CancelIoEx, wait for terminal completion. Windows does
            // not promise cancellation is instantaneous, so abandoning this
            // wait at a deadline would leave the kernel using freed memory.
            // SAFETY: handle and overlapped are alive; bWait=1 blocks until the
            // request is finished, after which the kernel no longer uses them.
            let succeeded = unsafe {
                GetOverlappedResult(
                    self.handle.as_raw_handle(),
                    self.overlapped.get(),
                    &mut transferred,
                    1,
                )
            };
            self.pending = false;
            if succeeded != 0 {
                return Ok(transferred as usize);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(code) if code == ERROR_MORE_DATA as i32 => Ok(transferred as usize),
                Some(code) if code == ERROR_OPERATION_ABORTED as i32 => Err(if timed_out {
                    io::Error::new(io::ErrorKind::TimedOut, "overlapped read timed out")
                } else {
                    io::Error::new(io::ErrorKind::Interrupted, "overlapped operation canceled")
                }),
                _ => Err(error),
            }
        }
    }

    impl Drop for Operation<'_> {
        fn drop(&mut self) {
            if self.pending {
                self.cancel();
                let _ = self.complete(None);
            }
        }
    }
}
