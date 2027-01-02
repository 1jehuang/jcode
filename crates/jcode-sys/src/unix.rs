//! Process and identity syscalls.
//!
//! These calls take only integers and touch no caller memory, so they cannot
//! cause undefined behavior. Wrapping them here keeps `unsafe` out of the many
//! call sites that only need a uid, a parent pid, or to send a signal.

use std::io;

/// Effective user id of this process.
#[inline]
pub fn geteuid() -> u32 {
    // SAFETY: geteuid takes no arguments, always succeeds, and touches no memory.
    unsafe { libc::geteuid() }
}

/// Real user id of this process.
#[inline]
pub fn getuid() -> u32 {
    // SAFETY: getuid takes no arguments, always succeeds, and touches no memory.
    unsafe { libc::getuid() }
}

/// Parent process id. Async-signal-safe, so usable inside `pre_exec`.
#[inline]
pub fn getppid() -> i32 {
    // SAFETY: getppid takes no arguments, always succeeds, and touches no memory.
    unsafe { libc::getppid() }
}

/// Send `signal` to `pid` (negative `pid` targets a process group).
/// Async-signal-safe, so usable inside `pre_exec`.
#[inline]
pub fn kill(pid: i32, signal: i32) -> io::Result<()> {
    // SAFETY: kill only takes integers and touches no memory in this process.
    if unsafe { libc::kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Send `signal` to the process group led by `pgid`.
#[inline]
pub fn kill_group(pgid: i32, signal: i32) -> io::Result<()> {
    kill(-pgid, signal)
}

/// Whether a process with `pid` exists (signal 0 probe). A process owned by
/// another user still counts as existing.
pub fn pid_exists(pid: i32) -> bool {
    match kill(pid, 0) {
        Ok(()) => true,
        Err(err) => err.raw_os_error() == Some(libc::EPERM),
    }
}

/// `setsid(2)`: start a new session and process group. Async-signal-safe, so
/// usable inside `pre_exec`.
#[inline]
pub fn setsid() -> io::Result<()> {
    // SAFETY: setsid takes no arguments and touches no memory.
    if unsafe { libc::setsid() } == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Send `signal` to the calling thread. Async-signal-safe.
#[inline]
pub fn raise(signal: i32) {
    // SAFETY: raise takes an integer and touches no memory.
    unsafe { libc::raise(signal) };
}

/// Process group id of this process.
#[inline]
pub fn getpgrp() -> i32 {
    // SAFETY: getpgrp takes no arguments and always succeeds.
    unsafe { libc::getpgrp() }
}

/// Session id of this process.
#[inline]
pub fn getsid_self() -> i32 {
    // SAFETY: getsid(0) takes an integer, touches no memory and cannot fail
    // for the calling process.
    unsafe { libc::getsid(0) }
}

/// How a reaped child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitKind {
    /// Exited normally with this code.
    Exited(i32),
    /// Killed by this signal.
    Signaled(i32),
    /// Any other reported state.
    Other,
}

impl ExitKind {
    /// Shell-style code: exit code, `128 + signal`, or -1.
    pub fn shell_code(self) -> i32 {
        match self {
            Self::Exited(code) => code,
            Self::Signaled(sig) => 128 + sig,
            Self::Other => -1,
        }
    }
}

/// Non-blocking `waitpid(pid, WNOHANG)`. `Ok(None)` while the child runs.
/// `ECHILD` (not our child, or already reaped) is returned as an error.
pub fn waitpid_nohang(pid: i32) -> io::Result<Option<ExitKind>> {
    let mut status: libc::c_int = 0;
    // SAFETY: `status` is a valid writable int for the call.
    let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    if rc == 0 {
        return Ok(None);
    }
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(if libc::WIFEXITED(status) {
        ExitKind::Exited(libc::WEXITSTATUS(status))
    } else if libc::WIFSIGNALED(status) {
        ExitKind::Signaled(libc::WTERMSIG(status))
    } else {
        ExitKind::Other
    }))
}

/// Home directory recorded for `uid` in the password database.
pub fn passwd_home_dir(uid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer references a live, correctly sized buffer owned here.
    let rc = unsafe {
        libc::getpwuid_r(
            uid as libc::uid_t,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    // SAFETY: a non-null result means getpwuid_r filled `pwd`.
    let pwd = unsafe { pwd.assume_init() };
    if pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir is a NUL-terminated string inside `buf`, still alive.
    let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) }.to_bytes();
    (!dir.is_empty()).then(|| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(dir)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_and_signals() {
        assert_eq!(getppid() as u32, std::os::unix::process::parent_id());
        let _ = (geteuid(), getuid());
        assert!(pid_exists(std::process::id() as i32));
        assert!(kill(std::process::id() as i32, 0).is_ok());
        assert!(kill(i32::MAX, 0).is_err());
        assert!(getpgrp() > 0);
        assert!(getsid_self() > 0);
    }

    #[test]
    // The child is reaped below via waitpid_nohang instead of Child::wait,
    // which is exactly what this test exercises.
    #[expect(
        clippy::zombie_processes,
        reason = "the child is reaped below via waitpid_nohang, not Child::wait"
    )]
    fn reap_and_passwd() {
        // `waitpid_nohang` below reaps the child; std's own `wait` is unused
        // on purpose so the libc path is exercised directly.
        let child = std::process::Command::new("sh")
            .args(["-c", "exit 7"])
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let status = loop {
            if let Some(status) = waitpid_nohang(pid).unwrap() {
                break status;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(status, ExitKind::Exited(7));
        assert_eq!(status.shell_code(), 7);
        assert_eq!(ExitKind::Signaled(9).shell_code(), 137);
        assert_eq!(
            waitpid_nohang(pid).unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(passwd_home_dir(getuid()).is_some());
    }

    #[test]
    fn setsid_in_child() {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("true");
        // SAFETY: the closure only calls the async-signal-safe setsid.
        unsafe { command.pre_exec(setsid) };
        assert!(command.status().unwrap().success());
    }
}
