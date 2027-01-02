//! Reap child processes inherited across an `exec` reload.
//!
//! The daemon reloads itself with `exec`, which keeps the PID. Children the
//! previous image spawned (MCP servers, power-inhibit helpers, shell tools)
//! stay our children, but the new image holds no `Child` handle for them. Their
//! pipes are close-on-exec, so most exit right after the reload and then sit
//! as zombies forever because nobody calls `waitpid`. Over a day of self-dev
//! reloads that reached hundreds of zombie `npm`/`node` entries.
//!
//! Only PIDs present at startup are touched. Children spawned by this image
//! are owned by tokio/std handles, and reaping them here would steal their
//! exit status. An inherited PID cannot be reused while it is unreaped, so the
//! snapshot stays accurate until we reap it.

/// Environment marker set on MCP stdio children so a fresh image can tell
/// leaked MCP servers (safe to kill: the new image reconnects its own) apart
/// from detached work that is meant to outlive a reload.
pub const MCP_CHILD_MARKER_ENV: &str = "JCODE_MCP_CHILD";

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod imp {
    use std::collections::HashSet;
    use std::time::Duration;

    const REAP_INTERVAL: Duration = Duration::from_secs(30);

    /// PIDs the previous image handed to this one for its background tasks
    /// to own (`reload-handoff-<pid>`). `start()` runs before those tasks
    /// take over, and `waitpid` here would steal their exit code (recovery
    /// then sees ECHILD and drops the command with its unread output), so the
    /// reaper must leave them to the background-task supervisors.
    fn handed_off_pids() -> HashSet<i32> {
        crate::background::handoff::handed_off_pids()
            .into_iter()
            .map(|pid| pid as i32)
            .collect()
    }

    #[cfg(target_os = "macos")]
    fn children_of(pid: u32) -> HashSet<i32> {
        jcode_sys::proc_listchildpids(pid as i32)
            .into_iter()
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn children_of(pid: u32) -> HashSet<i32> {
        let mut out = HashSet::new();
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            return out;
        };
        for task in tasks.flatten() {
            let path = task.path().join("children");
            if let Ok(text) = std::fs::read_to_string(path) {
                out.extend(
                    text.split_whitespace()
                        .filter_map(|p| match p.parse::<i32>() {
                            Ok(pid) => Some(pid),
                            Err(error) => {
                                crate::logging::info(&format!(
                                    "Invalid inherited PID {p}: {error}"
                                ));
                                None
                            }
                        }),
                );
            }
        }
        out
    }

    // shortcut: macOS only reaps; reading another process's environment needs
    // KERN_PROCARGS2. Stale MCP servers still exit once their pipes close.
    #[cfg(target_os = "macos")]
    fn has_mcp_marker(_pid: i32) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    fn has_mcp_marker(pid: i32) -> bool {
        let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
            return false;
        };
        let needle = format!("{}=", super::MCP_CHILD_MARKER_ENV);
        environ
            .split(|b| *b == 0)
            .any(|entry| entry.starts_with(needle.as_bytes()))
    }

    /// Reap whatever has exited. Returns the PIDs still alive.
    fn reap(pids: &mut HashSet<i32>) {
        pids.retain(|&pid| {
            // A PID we inherited and nobody else owns. Errors mean it is gone.
            matches!(jcode_sys::waitpid_nohang(pid), Ok(None))
        });
    }

    /// Children of this process that the reaper may wait on: inherited
    /// children minus the ones the previous image handed to our background
    /// tasks, whose exit codes their supervisors must collect.
    fn snapshot_inherited_children() -> HashSet<i32> {
        let mut inherited = children_of(std::process::id());
        let handed_off = handed_off_pids();
        inherited.retain(|pid| !handed_off.contains(pid));
        inherited
    }

    pub fn start() {
        let mut inherited = snapshot_inherited_children();
        if inherited.is_empty() {
            return;
        }
        let mut killed = 0usize;
        for &pid in &inherited {
            if has_mcp_marker(pid) {
                // MCP children run in their own process group (see mcp client),
                // so this also stops `npx` wrappers' node grandchildren.
                // SAFETY: signalling a process group we created.
                let group = jcode_sys::kill(-pid, libc::SIGKILL);
                let child = jcode_sys::kill(pid, libc::SIGKILL);
                if group.is_ok() || child.is_ok() {
                    killed += 1;
                }
                for error in [group, child].into_iter().filter_map(Result::err) {
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        crate::logging::warn(&format!(
                            "Could not signal inherited MCP process: {error}"
                        ));
                    }
                }
            }
        }
        let before = inherited.len();
        reap(&mut inherited);
        crate::logging::info(&format!(
            "inherited_children: {before} inherited, killed {killed} stale MCP servers, reaped {}",
            before - inherited.len()
        ));
        if inherited.is_empty() {
            return;
        }
        if let Err(error) = std::thread::Builder::new()
            .name("jcode-inherited-reaper".to_string())
            .spawn(move || {
                while !inherited.is_empty() {
                    std::thread::sleep(REAP_INTERVAL);
                    reap(&mut inherited);
                }
            })
        {
            crate::logging::info(&format!("Unable to start inherited child reaper: {error}"));
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn reaps_exited_inherited_child() {
            let child = jcode_env::command("true").spawn().unwrap();
            let pid = child.id() as i32;
            std::mem::forget(child);
            std::thread::sleep(std::time::Duration::from_millis(200));
            let mut set = std::collections::HashSet::from([pid]);
            assert!(super::children_of(std::process::id()).contains(&pid));
            super::reap(&mut set);
            assert!(set.is_empty());
            assert!(!super::children_of(std::process::id()).contains(&pid));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn detects_mcp_marker() {
            let mut child = jcode_env::command("sleep")
                .arg("5")
                .env(super::super::MCP_CHILD_MARKER_ENV, "x")
                .spawn()
                .unwrap();
            let mut plain = jcode_env::command("sleep").arg("5").spawn().unwrap();
            // Some process launchers return before the final image's environ is
            // visible through procfs. Wait for the observable marker, not a
            // fixed startup delay, and retain diagnostics on a real failure.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !super::has_mcp_marker(child.id() as i32) {
                if std::time::Instant::now() >= deadline {
                    let environ = std::fs::read(format!("/proc/{}/environ", child.id()))
                        .map(|bytes| format!("read {} bytes without marker", bytes.len()));
                    child.kill().unwrap();
                    child.wait().unwrap();
                    plain.kill().unwrap();
                    plain.wait().unwrap();
                    panic!("MCP marker did not become visible: {environ:?}");
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(!super::has_mcp_marker(plain.id() as i32));
            assert!(super::children_of(std::process::id()).contains(&(child.id() as i32)));
            let _ = child.kill();
            let _ = plain.kill();
            let _ = child.wait();
            let _ = plain.wait();
        }

        // The reaper snapshot must skip children the previous image handed
        // to our background tasks: waitpid here would steal their exit code,
        // so their supervisor would see ECHILD and drop the command output.
        // A handoff file for this process that names the child excludes it;
        // one that names another PID leaves the child reapable.
        #[cfg(unix)]
        #[test]
        fn snapshot_excludes_handed_off_children() {
            fn temp_dir(tag: &str) -> std::path::PathBuf {
                std::env::temp_dir()
                    .join(format!("jcode-reaper-handoff-{tag}-{}", std::process::id()))
            }
            fn write_handoff(dir: &std::path::Path, command_pid: u32) {
                std::fs::create_dir_all(dir).unwrap();
                let saved = serde_json::json!({
                    "commands": [{
                        "task_id": "task1",
                        "pid": command_pid,
                        "timeout_ms": null,
                        "deadline_unix_ms": null
                    }],
                    "detached": []
                });
                let path = dir.join(format!("reload-handoff-{}", std::process::id()));
                std::fs::write(path, serde_json::to_vec(&saved).unwrap()).unwrap();
            }
            fn snapshot_with(dir: &std::path::Path) -> std::collections::HashSet<i32> {
                let mut inherited = super::children_of(std::process::id());
                let handed_off: std::collections::HashSet<i32> =
                    crate::background::handoff::handed_off_pids_in(dir, std::process::id())
                        .into_iter()
                        .map(|pid| pid as i32)
                        .collect();
                inherited.retain(|pid| !handed_off.contains(pid));
                inherited
            }

            let mut reaper = jcode_env::command("sleep").arg("5").spawn().unwrap();
            let pid = reaper.id();
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(super::children_of(std::process::id()).contains(&(pid as i32)));

            let dir = temp_dir("excluded");
            write_handoff(&dir, pid);
            assert!(!snapshot_with(&dir).contains(&(pid as i32)));
            std::fs::remove_file(dir.join(format!("reload-handoff-{}", std::process::id())))
                .unwrap();

            let other = temp_dir("other");
            write_handoff(&other, pid + 1);
            assert!(snapshot_with(&other).contains(&(pid as i32)));
            std::fs::remove_file(other.join(format!("reload-handoff-{}", std::process::id())))
                .unwrap();

            let _ = reaper.kill();
            let _ = reaper.wait();
        }
    }
}

/// Kill stale MCP servers and reap exited children inherited from a previous
/// process image. Call once at daemon startup, before spawning anything.
pub fn start() {
    // Idempotent: process startup calls this for every mode (clients exec
    // reload too), and the server calls it again. A second snapshot taken
    // after this image spawned children would steal their exit statuses.
    static ONCE: std::sync::Once = std::sync::Once::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    ONCE.call_once(imp::start);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    ONCE.call_once(|| {});
}
