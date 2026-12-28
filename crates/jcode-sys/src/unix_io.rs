//! Polling, raw reads, pipes, terminals, clocks and resource limits.

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::Duration;

/// Wait until `fd` is readable (or hung up). `timeout_ms < 0` blocks forever.
/// Returns `Ok(false)` on timeout. `EINTR` is returned as an
/// [`io::ErrorKind::Interrupted`] error so callers choose whether to retry.
pub fn poll_readable(fd: impl AsFd, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` is one valid, writable pollfd for the duration of the call.
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rc > 0)
}

/// Like [`poll_readable`] but only reports `true` when `POLLIN` is set
/// (not for a bare `POLLHUP`/`POLLERR`).
pub fn poll_pollin(fd: impl AsFd, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pfd` is one valid, writable pollfd for the duration of the call.
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rc > 0 && pfd.revents & libc::POLLIN != 0)
}

/// One unbuffered `read(2)` into `buf`. Bypasses std's stdin buffering, so
/// the bytes it does not consume remain visible to a later `poll`.
pub fn read(fd: impl AsFd, buf: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `buf` is writable for `buf.len()` bytes and outlives the call.
    let n = unsafe { libc::read(fd.as_fd().as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// `pipe(2)`: `(read_end, write_end)`, both without `FD_CLOEXEC`.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors pipe writes.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success both descriptors are fresh and exclusively ours.
    let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: as above.
    let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    Ok((read, write))
}

/// Path of the terminal open on `fd`, if it is one.
pub fn ttyname(fd: impl AsFd) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 1024];
    // SAFETY: `buffer` is writable for its full length and `fd` is live.
    let rc = unsafe { libc::ttyname_r(fd.as_fd().as_raw_fd(), buffer.as_mut_ptr(), buffer.len()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: a successful ttyname_r NUL-terminates inside `buffer`.
    let value = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    let Ok(path) = value.to_str() else {
        return None;
    };
    Some(path.to_owned())
}

/// Foreground process group of the terminal on `fd`.
pub fn tcgetpgrp(fd: impl AsFd) -> io::Result<i32> {
    // SAFETY: integer argument only.
    let rc = unsafe { libc::tcgetpgrp(fd.as_fd().as_raw_fd()) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

/// Discard unread terminal input on `fd` (`tcflush(TCIFLUSH)`).
pub fn tcflush_input(fd: impl AsFd) -> io::Result<()> {
    // SAFETY: integer arguments only.
    if unsafe { libc::tcflush(fd.as_fd().as_raw_fd(), libc::TCIFLUSH) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Open a pseudo-terminal pair of the given size: `(master, slave)`.
pub fn openpty(rows: u16, cols: u16) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut winsize = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    // SAFETY: openpty writes two descriptors into valid locals. The name and
    // termios pointers are null (unused); winsize is read only.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut winsize,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success both descriptors are fresh and exclusively ours.
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    // SAFETY: as above.
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    Ok((master, slave))
}

fn clock(id: libc::clockid_t) -> io::Result<Duration> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable timespec.
    if unsafe { libc::clock_gettime(id, &mut ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
}

/// `CLOCK_MONOTONIC`, comparable across processes on the same boot.
pub fn monotonic_clock() -> io::Result<Duration> {
    clock(libc::CLOCK_MONOTONIC)
}

/// `CLOCK_BOOTTIME`: monotonic, includes suspend, shared across processes.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn boottime_clock() -> io::Result<Duration> {
    clock(libc::CLOCK_BOOTTIME)
}

/// CPU time consumed by the calling thread.
pub fn thread_cpu_time() -> io::Result<Duration> {
    clock(libc::CLOCK_THREAD_CPUTIME_ID)
}

/// User plus system CPU time of this process (`getrusage(RUSAGE_SELF)`).
pub fn process_cpu_time() -> io::Result<Duration> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: `usage` is writable for a full rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: getrusage fully initializes the struct on success.
    let usage = unsafe { usage.assume_init() };
    let d = |tv: libc::timeval| Duration::new(tv.tv_sec as u64, tv.tv_usec as u32 * 1000);
    Ok(d(usage.ru_utime) + d(usage.ru_stime))
}

// Android's libc has no portable getloadavg binding. This optional
// diagnostic is unavailable there rather than a fabricated zero.
#[cfg(target_os = "android")]
pub fn loadavg_1m() -> Option<f64> {
    None
}

#[cfg(not(target_os = "android"))]
fn load_samples() -> (libc::c_int, [f64; 3]) {
    let mut load = [0.0; 3];
    // SAFETY: `load` has room for all three samples requested.
    let n = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) };
    (n, load)
}

/// One-, five- and fifteen-minute load averages.
#[cfg(not(target_os = "android"))]
pub fn loadavg() -> Option<[f64; 3]> {
    let (n, load) = load_samples();
    (n == 3).then_some(load)
}

/// One-minute load average.
#[cfg(not(target_os = "android"))]
pub fn loadavg_1m() -> Option<f64> {
    let (n, load) = load_samples();
    (n >= 1).then_some(load[0])
}

/// `(soft, hard)` limit on open files.
pub fn nofile_limit() -> io::Result<(u64, u64)> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid writable rlimit.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    Ok((limit.rlim_cur as u64, limit.rlim_max as u64))
}

/// Set the open-file limits.
pub fn set_nofile_limit(soft: u64, hard: u64) -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: soft as libc::rlim_t,
        rlim_max: hard as libc::rlim_t,
    };
    // SAFETY: `limit` is a valid rlimit that setrlimit only reads.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Raw-number variant of `close`, for descriptors received from elsewhere
/// that are not owned by any Rust value. Prefer dropping an `OwnedFd`.
pub fn close_raw(fd: RawFd) {
    // SAFETY: integer argument only. Callers guarantee nothing else owns `fd`.
    unsafe { libc::close(fd) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn pipe_poll_read() {
        let (r, w) = pipe().unwrap();
        assert!(!poll_readable(&r, 0).unwrap());
        std::fs::File::from(w).write_all(b"xy").unwrap();
        assert!(poll_pollin(&r, 1000).unwrap());
        let mut buf = [0u8; 8];
        assert_eq!(read(&r, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"xy");
        // Writer dropped: EOF.
        assert!(poll_readable(&r, 1000).unwrap());
        assert_eq!(read(&r, &mut buf).unwrap(), 0);
    }

    #[test]
    fn pty_and_terminal_queries() {
        let (master, slave) = openpty(24, 80).unwrap();
        assert!(ttyname(&slave).is_some());
        let _ = tcgetpgrp(&slave);
        tcflush_input(&slave).unwrap();
        let (r, _w) = pipe().unwrap();
        assert!(ttyname(&r).is_none());
        assert!(tcgetpgrp(&r).is_err());
        drop(master);
    }

    #[test]
    fn clocks_and_limits() {
        let a = monotonic_clock().unwrap();
        assert!(monotonic_clock().unwrap() >= a);
        #[cfg(target_os = "linux")]
        assert!(boottime_clock().unwrap() >= a);
        let _ = thread_cpu_time().unwrap();
        let _ = process_cpu_time().unwrap();
        assert!(loadavg_1m().is_some());
        let (soft, hard) = nofile_limit().unwrap();
        set_nofile_limit(soft, hard).unwrap();
        let (r, w) = pipe().unwrap();
        close_raw(std::os::fd::IntoRawFd::into_raw_fd(w));
        drop(r);
    }
}
