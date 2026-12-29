#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StdinState {
    Reading,
    NotReading,
    Unknown,
}

pub fn is_waiting_for_stdin(pid: u32) -> StdinState {
    #[cfg(target_os = "linux")]
    return linux::check(pid);

    #[cfg(target_os = "macos")]
    return macos::check(pid);

    #[cfg(target_os = "windows")]
    return windows::check(pid);

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    return StdinState::Unknown;
}

#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;

    pub fn check(pid: u32) -> StdinState {
        check_inner(pid, false)
    }

    fn check_inner(pid: u32, strict: bool) -> StdinState {
        // /proc/PID/syscall reports the syscall number followed by its arguments.
        let mut splice_stdin = false;
        if let Ok(contents) = std::fs::read_to_string(format!("/proc/{}/syscall", pid)) {
            // Format: "syscall_nr fd ..."
            let parts: Vec<&str> = contents.split_whitespace().collect();
            if parts.len() >= 2 {
                let syscall = parts[0].parse::<libc::c_long>().ok();
                let fd = parts[1];
                // fd 0 is the common case. Some readers duplicate stdin to
                // another descriptor and read that instead (uutils coreutils'
                // `head` reads a dup at fd 3), so a read on a descriptor that
                // points at the same pipe/pty endpoint as fd 0 also counts.
                let reads_stdin = fd == "0x0" || fd_aliases_stdin(pid, fd);
                if reads_stdin && syscall == Some(libc::SYS_read) {
                    return StdinState::Reading;
                }
                splice_stdin = reads_stdin && syscall == Some(libc::SYS_splice);
            }
        }

        // Fallback: /proc/PID/wchan (no special permissions needed).
        // This is less exact than /proc/PID/syscall, so pair it with an fd 0
        // pipe/pty check. For child processes, check_process_tree also verifies
        // the child shares the parent's stdin pipe before calling strict mode.
        if let Ok(wchan) = std::fs::read_to_string(format!("/proc/{}/wchan", pid)) {
            let wchan = wchan.trim();
            // `anon_pipe_read` is the symbol newer kernels report for a read
            // blocked on an anonymous pipe; older kernels report `pipe_read` /
            // `pipe_wait_readable`.
            // Recent GNU cat splices fd 0 into an internal pipe, so it also
            // holds another readable fd. Only count the input side of splice:
            // waiting for space in the output pipe is not an input prompt.
            if splice_stdin
                && matches!(wchan, "pipe_read" | "pipe_wait_readable" | "anon_pipe_read")
            {
                return StdinState::Reading;
            }
            if (wchan == "n_tty_read"
                || wchan == "wait_woken"
                || wchan == "pipe_read"
                || wchan == "pipe_wait_readable"
                || wchan == "anon_pipe_read"
                || wchan == "unix_stream_read_generic")
                && stdin_is_pipe_or_pty(pid)
                && stdin_is_only_blocking_input(pid)
            {
                return StdinState::Reading;
            }
            return StdinState::NotReading;
        }

        if strict {
            StdinState::NotReading
        } else {
            StdinState::Unknown
        }
    }

    /// Whether `fd_hex` (the first syscall argument, hex) is an alias of
    /// stdin: a read on it can only be satisfied by the same endpoint fd 0
    /// refers to, so the process is waiting on its standard input.
    fn fd_aliases_stdin(pid: u32, fd_hex: &str) -> bool {
        let Ok(fd) = u32::from_str_radix(fd_hex.trim_start_matches("0x"), 16) else {
            return false;
        };
        if fd == 0 {
            return true;
        }
        let link = |fd: u32| std::fs::read_link(format!("/proc/{}/fd/{}", pid, fd)).ok();
        match (link(0), link(fd)) {
            (Some(stdin), Some(other)) if stdin == other => {
                let path = stdin.to_string_lossy();
                path.contains("pipe") || path.contains("pts") || path.contains("ptmx")
            }
            _ => false,
        }
    }

    fn stdin_is_pipe_or_pty(pid: u32) -> bool {
        if let Ok(link) = std::fs::read_link(format!("/proc/{}/fd/0", pid)) {
            let path = link.to_string_lossy();
            return path.contains("pipe") || path.contains("pts") || path.contains("ptmx");
        }
        false
    }

    /// `wchan` only says the process is blocked reading *some* pipe, socket or
    /// tty, not which fd. Commands commonly block on other inputs (cargo's
    /// jobserver pipe, the read end of `a | b`, network sockets), which caused
    /// false "waiting for input" pushes. Only trust wchan when fd 0 is the sole
    /// readable pipe/socket/tty the process holds.
    fn stdin_is_only_blocking_input(pid: u32) -> bool {
        let Ok(entries) = std::fs::read_dir(format!("/proc/{}/fd", pid)) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(fd) = name.to_str() else { continue };
            if fd == "0" {
                continue;
            }
            let Ok(link) = std::fs::read_link(entry.path()) else {
                continue;
            };
            let link = link.to_string_lossy();
            let blocking_kind = link.starts_with("pipe:")
                || link.starts_with("socket:")
                || link.contains("/pts/")
                || link.contains("ptmx")
                || link.starts_with("anon_inode:");
            if !blocking_kind {
                continue;
            }
            if fd_is_readable(pid, fd) {
                return false;
            }
        }
        true
    }

    fn fd_is_readable(pid: u32, fd: &str) -> bool {
        let Ok(info) = std::fs::read_to_string(format!("/proc/{}/fdinfo/{}", pid, fd)) else {
            return true;
        };
        info.lines()
            .find_map(|l| l.strip_prefix("flags:"))
            .and_then(|f| u32::from_str_radix(f.trim(), 8).ok())
            // O_ACCMODE: 0 = O_RDONLY, 1 = O_WRONLY, 2 = O_RDWR
            .map(|flags| flags & 0o3 != 1)
            .unwrap_or(true)
    }

    /// Check all threads in a process group (for cases where a child is the one reading)
    pub fn check_process_tree(pid: u32) -> StdinState {
        // Check the process itself
        let result = check(pid);
        if result == StdinState::Reading {
            return result;
        }

        // Walk the descendant tree (children, grandchildren, ...) so wrapper
        // chains like `sh -> wrapper -> reader` are detected even when the
        // intermediate process is not itself reading stdin. At each hop we keep
        // the existing same-stdin-pipe gate: a descendant only counts if it
        // shares fd 0 with `pid`, so unrelated background processes that happen
        // to read their own stdin do not trigger a false positive.
        let parent_stdin_link = std::fs::read_link(format!("/proc/{}/fd/0", pid))
            .ok()
            .map(|p| p.to_string_lossy().to_string());

        // Bound the traversal so a pathological/deep tree cannot turn this
        // few-hundred-ms poll into an expensive scan, and guard against cycles.
        const MAX_DEPTH: usize = 32;
        const MAX_VISITED: usize = 512;
        let mut visited: std::collections::HashSet<u32> = std::collections::HashSet::new();
        visited.insert(pid);
        // (pid, depth) work queue for a breadth-first descent.
        let mut queue: std::collections::VecDeque<(u32, usize)> = direct_children(pid)
            .into_iter()
            .map(|child| (child, 1usize))
            .collect();

        while let Some((child_pid, depth)) = queue.pop_front() {
            if !visited.insert(child_pid) || visited.len() > MAX_VISITED {
                continue;
            }

            // Only descendants sharing the same stdin pipe are relevant.
            if let Some(ref parent_link) = parent_stdin_link {
                let child_link = std::fs::read_link(format!("/proc/{}/fd/0", child_pid))
                    .ok()
                    .map(|p| p.to_string_lossy().to_string());
                if child_link.as_deref() != Some(parent_link) {
                    continue;
                }
            }

            if check_inner(child_pid, true) == StdinState::Reading {
                return StdinState::Reading;
            }

            if depth < MAX_DEPTH {
                for grandchild in direct_children(child_pid) {
                    queue.push_back((grandchild, depth + 1));
                }
            }
        }

        result
    }

    /// Return the direct child PIDs of `pid` using the kernel's
    /// `/proc/<pid>/task/<tid>/children` interface, which lists only the
    /// immediate children of each thread as a space-separated list. This avoids
    /// scanning the entire `/proc` directory and reading every process's
    /// `status` file just to filter on `PPid`.
    ///
    /// Requires `CONFIG_PROC_CHILDREN` (standard on modern Linux). If the file
    /// is unavailable we fall back to a `/proc` scan so behavior is preserved on
    /// older kernels.
    pub(crate) fn direct_children(pid: u32) -> Vec<u32> {
        // A process's children are tracked per-thread, so union across all
        // threads of `pid`.
        let mut children = Vec::new();
        // Distinguish "interface works and the process has no children" (the
        // common leaf-process case) from "interface unavailable". Falling back
        // to the full /proc scan on a merely-empty result reintroduced the
        // exact per-poll whole-/proc scan this function exists to avoid
        // (issue #392 A1): every childless polled process triggered a scan of
        // every PID's status file on each 500ms stdin poll.
        let mut children_interface_readable = false;
        if let Ok(threads) = std::fs::read_dir(format!("/proc/{}/task", pid)) {
            for thread in threads.flatten() {
                let tid = thread.file_name();
                let Some(tid) = tid.to_str() else { continue };
                if let Ok(list) =
                    std::fs::read_to_string(format!("/proc/{}/task/{}/children", pid, tid))
                {
                    children_interface_readable = true;
                    for child in list.split_whitespace() {
                        if let Ok(child_pid) = child.parse::<u32>() {
                            children.push(child_pid);
                        }
                    }
                }
            }
        }

        if children_interface_readable {
            return children;
        }

        // Fallback for kernels without CONFIG_PROC_CHILDREN: scan /proc once.
        // This preserves the original behavior on those systems.
        children_via_proc_scan(pid)
    }

    fn children_via_proc_scan(pid: u32) -> Vec<u32> {
        let mut children = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                if let Ok(name) = entry.file_name().into_string()
                    && let Ok(child_pid) = name.parse::<u32>()
                    && let Ok(status) =
                        std::fs::read_to_string(format!("/proc/{}/status", child_pid))
                {
                    for line in status.lines() {
                        if let Some(ppid_str) = line.strip_prefix("PPid:\t")
                            && ppid_str.trim().parse::<u32>() == Ok(pid)
                        {
                            children.push(child_pid);
                            break;
                        }
                    }
                }
            }
        }
        children
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    // Take this from `libc` rather than hand-rolling it. It was previously
    // defined locally as 2, which is `TH_STATE_STOPPED`, so a thread blocked on
    // `read(0)` never registered and macOS stdin forwarding never fired
    // (issue #651). Apple's `mach/thread_info.h` has RUNNING=1, STOPPED=2,
    // WAITING=3, and `libc` already exposes it, so sourcing it removes the
    // opportunity for this constant to drift again.
    use libc::TH_STATE_WAITING;

    pub fn check(pid: u32) -> StdinState {
        // Check if fd 0 (stdin) is a pipe or pty
        if !stdin_is_interactive(pid as i32) {
            return StdinState::NotReading;
        }

        // Check thread states - if any thread is in WAITING state,
        // the process might be blocked on I/O
        if is_thread_waiting(pid as i32) {
            return StdinState::Reading;
        }

        StdinState::NotReading
    }

    fn stdin_is_interactive(pid: i32) -> bool {
        // Check if fd 0 exists and is a pipe or vnode (pty).
        // fd type 1 = vnode (could be pty), 6 = pipe.
        jcode_sys::proc_list_fds(pid, 256)
            .into_iter()
            .find(|(fd, _)| *fd == 0)
            .is_some_and(|(_, kind)| kind == 1 || kind == 6)
    }

    fn is_thread_waiting(pid: i32) -> bool {
        jcode_sys::proc_list_threads(pid, 64)
            .into_iter()
            .any(|thread_id| {
                jcode_sys::proc_thread_run_state(pid, thread_id) == Some(TH_STATE_WAITING)
            })
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;

    pub fn check(_pid: u32) -> StdinState {
        // Windows: use NtQueryInformationThread to check thread state
        // A process blocked on ReadFile/ReadConsole on stdin will have
        // its thread in a Wait state with a wait reason of UserRequest
        //
        // For now, use the simpler approach: check if the process has
        // a console handle and its thread is in a wait state via
        // WaitForSingleObject with zero timeout on the process handle

        // TODO: implement with windows-sys crate
        // - OpenProcess(PROCESS_QUERY_INFORMATION, pid)
        // - NtQuerySystemInformation for thread states
        // - Check for KWAIT_REASON::WrUserRequest on stdin handle
        StdinState::Unknown
    }
}

#[cfg(test)]
#[path = "stdin_detect_tests.rs"]
mod stdin_detect_tests;
