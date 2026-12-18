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

/// Preserved native argc, executable path and NUL-delimited argv for `pid`.
pub fn proc_args(pid: u32) -> io::Result<Vec<u8>> {
    let pid = i32::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "PID exceeds i32"))?;
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 0;
    // SAFETY: the MIB and length pointers are valid and no data is written yet.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = vec![0u8; size];
    // SAFETY: bytes has size writable bytes, and sysctl updates size to the used length.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            bytes.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if size > bytes.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "process arguments grew",
        ));
    }
    bytes.truncate(size);
    Ok(bytes)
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
        assert!(proc_args(pid as u32).unwrap().len() >= 4);
        assert_eq!(
            proc_args(u32::MAX).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(&a).unwrap(), pid);
        assert!(proc_list_fds(pid, 256).iter().any(|(fd, _)| *fd == 0));
        let threads = proc_list_threads(pid, 64);
        assert!(!threads.is_empty());
        let _ = proc_thread_run_state(pid, threads[0]);
    }
}
