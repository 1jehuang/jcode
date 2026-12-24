use std::path::Path;

#[cfg(target_os = "macos")]
mod macos_power {
    use jcode_sys::macos_frameworks::IopmAssertion;

    pub struct PowerAssertion {
        assertion: Option<IopmAssertion>,
    }

    impl PowerAssertion {
        pub fn prevent_user_idle_system_sleep(reason: &str) -> Self {
            match IopmAssertion::create("PreventUserIdleSystemSleep", reason) {
                Ok(assertion) => {
                    crate::logging::info(&format!(
                        "Created macOS sleep-prevention assertion while streaming (id={})",
                        assertion.id()
                    ));
                    Self {
                        assertion: Some(assertion),
                    }
                }
                Err(result) => {
                    crate::logging::warn(&format!(
                        "Failed to create macOS sleep-prevention assertion while streaming: IOReturn={result}"
                    ));
                    Self { assertion: None }
                }
            }
        }

        #[cfg(test)]
        pub fn is_active(&self) -> bool {
            self.assertion.is_some()
        }
    }

    impl Drop for PowerAssertion {
        fn drop(&mut self) {
            if let Some(assertion) = self.assertion.take() {
                let id = assertion.id();
                if let Err(result) = assertion.release() {
                    crate::logging::warn(&format!(
                        "Failed to release macOS sleep-prevention assertion id={id}: IOReturn={result}"
                    ));
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod macos_power {
    pub struct PowerAssertion;

    impl PowerAssertion {
        pub fn prevent_user_idle_system_sleep(_reason: &str) -> Self {
            Self
        }

        #[cfg(test)]
        pub fn is_active(&self) -> bool {
            false
        }
    }
}

pub use macos_power::PowerAssertion;

#[cfg(any(unix, test))]
fn desired_nofile_soft_limit(current: u64, hard: u64, minimum: u64) -> Option<u64> {
    let desired = current.max(minimum).min(hard);
    (desired > current).then_some(desired)
}

/// Create a symlink (Unix) or copy the file (Windows).
///
/// On Windows, symlinks require elevated privileges or Developer Mode,
/// so we fall back to copying.
pub fn symlink_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        if src.is_dir() {
            std::os::windows::fs::symlink_dir(src, dst).or_else(|_| copy_dir_recursive(src, dst))
        } else {
            std::os::windows::fs::symlink_file(src, dst)
                .or_else(|_| std::fs::copy(src, dst).map(|_| ()))
        }
    }
}

#[cfg(windows)]
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

pub use jcode_core::fs::{set_directory_permissions_owner_only, set_permissions_owner_only};

/// Set file permissions to owner read/write/execute (0o755).
/// No-op on Windows (executability is determined by file extension).
pub fn set_permissions_executable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(path, perms)
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

/// Best-effort increase of the current process soft `RLIMIT_NOFILE` on Unix.
///
/// This helps jcode survive short-lived reload/connect spikes even when it was
/// launched from a shell with a conservative `ulimit -n` like 1024.
pub fn raise_nofile_limit_best_effort(minimum_soft_limit: u64) {
    #[cfg(unix)]
    {
        let (current, hard) = match jcode_sys::nofile_limit() {
            Ok(limits) => limits,
            Err(err) => {
                crate::logging::warn(&format!("Failed to read RLIMIT_NOFILE: {err}"));
                return;
            }
        };
        let Some(desired) = desired_nofile_soft_limit(current, hard, minimum_soft_limit) else {
            return;
        };

        match jcode_sys::set_nofile_limit(desired, hard) {
            Ok(()) => crate::logging::info(&format!(
                "Raised RLIMIT_NOFILE soft limit from {} to {} (hard={})",
                current, desired, hard
            )),
            Err(err) => crate::logging::warn(&format!(
                "Failed to raise RLIMIT_NOFILE from {} toward {} (hard={}): {}",
                current, desired, hard, err
            )),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = minimum_soft_limit;
    }
}

/// Check if a process is running by PID.
///
/// On Unix, uses `kill(pid, 0)` to check without sending a signal. Linux also
/// excludes unreaped zombies, which still have a PID but cannot serve work.
/// On Windows, uses OpenProcess to query the process.
pub fn is_process_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let result = jcode_sys::kill(pid as i32, 0);
        if result.is_ok() {
            #[cfg(target_os = "linux")]
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                && let Some((_, fields)) = stat.rsplit_once(')')
                && matches!(fields.split_whitespace().next(), Some("Z" | "X" | "x"))
            {
                return false;
            }
            return true;
        }
        !matches!(result, Err(err) if err.raw_os_error() == Some(libc::ESRCH))
    }
    #[cfg(windows)]
    {
        jcode_sys::windows::is_process_running(pid)
    }
}

/// Send a signal to an entire detached process group/session led by `pid`.
///
/// On Unix, detached tasks are spawned with `setsid()`, so the leader PID is
/// also the process-group/session ID. Signaling `-pid` reaches the full tree.
pub fn signal_detached_process_group(pid: u32, signal: i32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        jcode_sys::kill_group(pid as i32, signal)
    }
    #[cfg(windows)]
    {
        let _ = signal;
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        // Detached commands commonly run through cmd.exe or PowerShell. Killing
        // only that shell leaves compilers, test runners, and other descendants
        // alive. taskkill's /T flag walks the Windows process tree. Keep the
        // direct Win32 termination below as a fallback if taskkill is missing or
        // the tree operation fails.
        let tree_status = jcode_env::command("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if tree_status.is_ok_and(|status| status.success()) {
            return Ok(());
        }
        // taskkill can report failure when a descendant exits while it walks the
        // tree, even though it successfully terminated the leader and remaining
        // descendants. Avoid turning that benign race into a misleading access
        // denied error from the direct-handle fallback.
        for _ in 0..20 {
            if !is_process_running(pid) {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        jcode_sys::windows::terminate_process(pid, 1)
    }
}

/// Best-effort non-blocking reap for a child process owned by the current process.
///
/// Returns:
/// - `Ok(Some(exit_code))` if the child exited and was reaped now
/// - `Ok(None)` if it is still running or is not our child
pub fn try_reap_child_process(pid: u32) -> std::io::Result<Option<i32>> {
    #[cfg(unix)]
    {
        match jcode_sys::waitpid_nohang(pid as i32) {
            Ok(status) => Ok(status.map(jcode_sys::ExitKind::shell_code)),
            Err(err) if err.raw_os_error() == Some(libc::ECHILD) => Ok(None),
            Err(err) => Err(err),
        }
    }
    #[cfg(windows)]
    {
        let _ = pid;
        Ok(None)
    }
}

/// Atomically swap a symlink by creating a temp symlink and renaming.
///
/// On Unix: creates temp symlink, then renames over target (atomic).
/// On Windows: removes target, copies source (not atomic, but best effort).
pub fn atomic_symlink_swap(src: &Path, dst: &Path, temp: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(temp);
        std::os::unix::fs::symlink(src, temp)?;
        std::fs::rename(temp, dst)?;
    }
    #[cfg(windows)]
    {
        let _ = std::fs::remove_file(temp);
        let _ = std::fs::remove_file(dst);
        std::fs::copy(src, dst).map(|_| ())?;
    }
    Ok(())
}

/// Spawn a process detached from the current client session.
///
/// This is used for launching new terminal windows (for `/resume`, `/split`,
/// crash restore, etc.) so the new client survives if the invoking jcode
/// process exits or its terminal closes.
pub fn spawn_detached(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        // SAFETY: the hook only calls the async-signal-safe setsid.
        unsafe {
            cmd.pre_exec(jcode_sys::setsid);
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    cmd.spawn()
}

/// Spawn a fire-and-forget child that must never flash a console window.
///
/// Why not [`spawn_detached`]: `DETACHED_PROCESS` leaves the child with no console at
/// all, so the first console-subsystem grandchild it starts — a `curl.exe` inside a
/// hook script, say — allocates a brand new console for itself, which Windows Terminal
/// surfaces as a tab. `CREATE_NO_WINDOW` instead gives the child a console that has no
/// window, and descendants inherit it, so the whole subtree stays invisible.
///
/// The two flags cannot be combined: `CREATE_NO_WINDOW` is documented as ignored when
/// `DETACHED_PROCESS` is also specified, which is why this is a separate entry point
/// rather than an extra flag on `spawn_detached`.
pub fn spawn_detached_without_console_window(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    #[cfg(unix)]
    {
        // Same session detachment as `spawn_detached`; consoles are a Windows concept.
        spawn_detached(cmd)
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        cmd.spawn()
    }
}

/// Reap a detached child without blocking the caller.
pub fn reap_detached(child: std::process::Child) {
    #[cfg(unix)]
    {
        let mut child = child;
        let _ = std::thread::Builder::new()
            .name("jcode-detached-child".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
    }

    #[cfg(windows)]
    {
        // Closing the process handle is sufficient on Windows. Unlike Unix,
        // the child does not need to be waited on to avoid a zombie process.
        drop(child);
    }
}

#[cfg(windows)]
fn spawn_replacement_process(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    cmd.spawn()
}

/// Leave the terminal to the replacement while this process waits for it.
///
/// Detaching from the console means nothing left running here can read its
/// keyboard or be stopped by its Ctrl+C. Trimming the working set gives back
/// the memory this process no longer touches.
#[cfg(windows)]
fn step_aside_for_replacement() {
    use windows_sys::Win32::System::Console::FreeConsole;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

    // SAFETY: FreeConsole takes no arguments and only detaches this process.
    let _ = unsafe { FreeConsole() };
    // SAFETY: GetCurrentProcess returns a pseudo handle that is always valid.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: the handle is valid, and usize::MAX for both sizes is the
    // documented request to trim the working set.
    let _ = unsafe { SetProcessWorkingSetSize(process, usize::MAX, usize::MAX) };
}

/// Windows has no exec. A shell that launched jcode reads the keyboard again as
/// soon as the process it started exits, so that process has to stay until its
/// replacement is done, then pass on the exit code.
#[cfg(windows)]
fn run_replacement(cmd: &mut std::process::Command, wait: bool) -> std::io::Result<i32> {
    let mut child = spawn_replacement_process(cmd)?;
    if !wait {
        return Ok(0);
    }
    step_aside_for_replacement();
    // The replacement is already running, so a failed wait is not a failed exec.
    Ok(child
        .wait()
        .ok()
        .and_then(|status| status.code())
        .unwrap_or(0))
}

/// Replace the current process with a new command (exec on Unix).
///
/// On Unix, this calls exec() which never returns on success.
/// On Windows, this spawns the process, waits for it and exits with its code.
///
/// Returns an error only if the operation fails. On success, this function
/// never returns.
pub fn replace_process(cmd: &mut std::process::Command) -> std::io::Error {
    replace_process_with(cmd, true)
}

/// [`replace_process`] for a daemon. On Windows the old process exits at once,
/// because a daemon that lingered would keep its listeners open.
pub fn replace_daemon_process(cmd: &mut std::process::Command) -> std::io::Error {
    replace_process_with(cmd, false)
}

#[cfg_attr(unix, allow(unused_variables))]
fn replace_process_with(cmd: &mut std::process::Command, wait: bool) -> std::io::Error {
    apply_env_overlay_preserving_explicit(cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        crate::logging::error(&format!(
            "replace_process failed: {} ({})",
            err,
            crate::util::process_fd_diagnostic_snapshot()
        ));
        err
    }
    #[cfg(windows)]
    {
        match run_replacement(cmd, wait) {
            Ok(code) => std::process::exit(code),
            Err(e) => e,
        }
    }
}

/// jcode never mutates the real process env; `set_var` writes an in-process
/// overlay. A replacement process must inherit that overlay, otherwise e.g.
/// `JCODE_RESUMING=1` set before a reload re-exec is lost and the new client
/// hard-exits with "No session found matching ...". Variables the caller set
/// or removed explicitly on `cmd` win over the overlay.
fn apply_env_overlay_preserving_explicit(cmd: &mut std::process::Command) {
    let explicit: std::collections::HashSet<std::ffi::OsString> =
        cmd.get_envs().map(|(k, _)| k.to_os_string()).collect();
    for (key, value) in jcode_env::overlay_entries() {
        if explicit.contains(&key) {
            continue;
        }
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
}

#[cfg(test)]
#[path = "platform_tests.rs"]
mod platform_tests;
