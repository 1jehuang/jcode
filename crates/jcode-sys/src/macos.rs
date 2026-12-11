//! macOS-only interfaces: sysctl, libproc and socket peer credentials.

use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;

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
        assert!(proc_pidpath(pid).unwrap().is_absolute());
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(&a).unwrap(), pid);
        assert!(proc_list_fds(pid, 256).iter().any(|(fd, _)| *fd == 0));
        let threads = proc_list_threads(pid, 64);
        assert!(!threads.is_empty());
        let _ = proc_thread_run_state(pid, threads[0]);
    }
}

/// BSD process identity, including owner, parent and start time.
pub fn proc_bsdinfo(pid: i32) -> Option<libc::proc_bsdinfo> {
    if pid <= 0 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // SAFETY: proc_pidinfo receives a writable buffer of the exact struct size.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    if written != size as i32 {
        return None;
    }
    // SAFETY: the full struct was initialized successfully by proc_pidinfo.
    Some(unsafe { info.assume_init() })
}

/// The kernel's per-user temporary directory, independent of environment overrides.
pub fn darwin_user_temp_dir() -> Option<PathBuf> {
    let mut buffer = [0_u8; 4096];
    // SAFETY: confstr writes at most buffer.len() bytes to the supplied buffer.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    parse_macos_temp_directory(&buffer, length)
}

fn parse_macos_temp_directory(buffer: &[u8], length: usize) -> Option<PathBuf> {
    if length <= 1 || length > buffer.len() {
        return None;
    }
    let Ok(value) = std::ffi::CStr::from_bytes_with_nul(&buffer[..length]) else {
        return None;
    };
    let Ok(value) = value.to_str() else {
        return None;
    };
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod browser_identity_tests {
    use super::*;
    #[test]
    fn darwin_temp_directory_parser_rejects_invalid_confstr_results() {
        let path = b"/var/folders/user/T/\0";
        assert_eq!(
            parse_macos_temp_directory(path, path.len()),
            Some(PathBuf::from("/var/folders/user/T/"))
        );
        for (bytes, length) in [
            (&b"\0"[..], 1),
            (&b"relative\0"[..], 9),
            (&b"/missing-terminator"[..], 19),
            (&b"/embedded\0nul\0"[..], 14),
            (&b"/\xff\0"[..], 3),
            (&b"/ok\0"[..], 0),
            (&b"/ok\0"[..], 100),
        ] {
            assert!(parse_macos_temp_directory(bytes, length).is_none());
        }
    }

    #[test]
    fn process_identity_uses_kernel_owner_and_start_time() {
        let info = proc_bsdinfo(std::process::id() as i32).unwrap();
        assert_eq!(info.pbi_uid, crate::getuid());
        assert_eq!(info.pbi_ppid, crate::getppid() as u32);
        assert!(info.pbi_start_tvsec > 0);
        assert!(proc_bsdinfo(0).is_none());
        assert!(proc_bsdinfo(-1).is_none());
        assert!(darwin_user_temp_dir().unwrap().is_absolute());
    }
}
