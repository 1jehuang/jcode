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
    }
}
