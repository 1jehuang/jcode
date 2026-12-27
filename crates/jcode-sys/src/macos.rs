//! macOS-only interfaces: sysctl, libproc and socket peer credentials.

use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;

/// Per-user Darwin temporary directory from `confstr(_CS_DARWIN_USER_TEMP_DIR)`.
///
/// Unlike `$TMPDIR`, this queries the system-assigned per-user directory
/// directly and is unaffected by process-local environment overrides.
pub fn darwin_user_temp_dir() -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let mut needed = confstr_len(libc::_CS_DARWIN_USER_TEMP_DIR)?;
    for _ in 0..2 {
        let mut buf = vec![0u8; needed];
        clear_errno();
        // SAFETY: `buf` is writable for `buf.len()` bytes; `confstr` writes at
        // most `buf.len()` bytes and NUL-terminates when `buf.len() > 0`.
        let written = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
            )
        };
        if written == 0 {
            return Err(confstr_error());
        }
        if written > buf.len() {
            needed = written;
            continue;
        }
        let end = buf[..written]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(written);
        buf.truncate(end);
        while buf.len() > 1 && buf.last() == Some(&b'/') {
            buf.pop();
        }
        if buf.is_empty() || buf[0] != b'/' {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "confstr(_CS_DARWIN_USER_TEMP_DIR) returned an invalid path",
            ));
        }
        return Ok(PathBuf::from(std::ffi::OsString::from_vec(buf)));
    }

    Err(io::Error::other(
        "confstr(_CS_DARWIN_USER_TEMP_DIR) length changed repeatedly",
    ))
}

fn clear_errno() {
    // SAFETY: `libc::__error()` returns a valid non-null pointer to the
    // calling thread's thread-local `errno` slot on macOS.
    let errno_ptr = unsafe { libc::__error() };
    // SAFETY: `errno_ptr` points to this thread's exclusive `errno` `c_int`.
    unsafe { *errno_ptr = 0 };
}

fn confstr_len(name: libc::c_int) -> io::Result<usize> {
    clear_errno();
    // SAFETY: Passing NULL with length 0 queries the required buffer size
    // without writing to any caller memory.
    let len = unsafe { libc::confstr(name, std::ptr::null_mut(), 0) };
    if len == 0 {
        return Err(confstr_error());
    }
    Ok(len)
}

fn confstr_error() -> io::Error {
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(0) {
        io::Error::new(io::ErrorKind::NotFound, "confstr value is not defined")
    } else {
        err
    }
}

/// Read an integer `sysctlbyname` value such as `hw.memsize`.
pub fn sysctl_u64(name: &std::ffi::CStr) -> io::Result<u64> {
    let mut value: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: `value`/`len` describe a writable u64; no new value is set.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// Executable path of `pid` (`proc_pidpath`).
pub fn proc_pidpath(pid: i32) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buffer` is writable for the length passed.
    let size = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if size <= 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(buffer.iter().position(|b| *b == 0).unwrap_or(size as usize));
    Ok(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
}

/// PID of the process on the other end of a connected Unix socket.
pub fn peer_pid(socket: impl AsFd) -> io::Result<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: `pid` and `len` are valid and sized for LOCAL_PEERPID.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_fd().as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

const PROC_PIDLISTFDS: i32 = 1;
const PROC_PIDTHREADINFO: i32 = 5;
const PROC_PIDLISTTHREADS: i32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcFdInfo {
    proc_fd: i32,
    proc_fdtype: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcThreadInfo {
    pth_user_time: u64,
    pth_system_time: u64,
    pth_cpu_usage: i32,
    pth_policy: i32,
    pth_run_state: i32,
    pth_flags: i32,
    pth_sleep_time: i32,
    pth_curpri: i32,
    pth_priority: i32,
    pth_maxpriority: i32,
    pth_name: [u8; 64],
}

/// Fill `buf` via `proc_pidinfo`, returning the element count written.
fn proc_pidinfo_into<T: Copy>(pid: i32, flavor: i32, arg: u64, buf: &mut [T]) -> usize {
    let bytes = std::mem::size_of_val(buf) as libc::c_int;
    // SAFETY: `buf` is writable for `bytes` bytes. T is a plain-old-data
    // repr(C) type matching the flavor, so any bytes written are valid.
    let ret = unsafe { libc::proc_pidinfo(pid, flavor, arg, buf.as_mut_ptr().cast(), bytes) };
    if ret <= 0 {
        0
    } else {
        ret as usize / std::mem::size_of::<T>()
    }
}

/// `(fd, fdtype)` pairs for up to `max` open descriptors of `pid`.
pub fn proc_list_fds(pid: i32, max: usize) -> Vec<(i32, u32)> {
    let mut buf = vec![ProcFdInfo::default(); max];
    let n = proc_pidinfo_into(pid, PROC_PIDLISTFDS, 0, &mut buf);
    buf[..n]
        .iter()
        .map(|f| (f.proc_fd, f.proc_fdtype))
        .collect()
}

/// Up to `max` thread ids of `pid`.
pub fn proc_list_threads(pid: i32, max: usize) -> Vec<u64> {
    let mut buf = vec![0u64; max];
    let n = proc_pidinfo_into(pid, PROC_PIDLISTTHREADS, 0, &mut buf);
    buf.truncate(n);
    buf
}

/// Run state (`TH_STATE_*`) of thread `thread_id` in `pid`.
pub fn proc_thread_run_state(pid: i32, thread_id: u64) -> Option<i32> {
    let zero = ProcThreadInfo {
        pth_user_time: 0,
        pth_system_time: 0,
        pth_cpu_usage: 0,
        pth_policy: 0,
        pth_run_state: 0,
        pth_flags: 0,
        pth_sleep_time: 0,
        pth_curpri: 0,
        pth_priority: 0,
        pth_maxpriority: 0,
        pth_name: [0; 64],
    };
    let mut buf = [zero];
    (proc_pidinfo_into(pid, PROC_PIDTHREADINFO, thread_id, &mut buf) == 1)
        .then_some(buf[0].pth_run_state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_queries() {
        let pid = std::process::id() as i32;
        assert!(sysctl_u64(c"hw.memsize").unwrap() > 0);
        let temp_dir = darwin_user_temp_dir().unwrap();
        assert!(temp_dir.is_absolute());
        assert!(!temp_dir.to_string_lossy().ends_with('/'));
        assert!(proc_pidpath(pid).unwrap().is_absolute());
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(&a).unwrap(), pid);
        assert!(proc_list_fds(pid, 256).iter().any(|(fd, _)| *fd == 0));
        let threads = proc_list_threads(pid, 64);
        assert!(!threads.is_empty());
        let _ = proc_thread_run_state(pid, threads[0]);
    }
}
