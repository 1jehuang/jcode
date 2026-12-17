//! Event-driven detection of a newer client binary.
//!
//! Every client (local, attached, and `--ssh`) must follow hot reloads, not
//! only the server. Instead of stat-polling, an inotify thread watches the
//! directories whose entries are swapped when a build is published (the
//! `current` channel symlink, the launcher, and the repo self-dev output).
//! Any change raises `PENDING` and wakes the UI loop through the bus; the loop
//! then confirms with `has_newer_binary()` and re-execs once idle.

use std::sync::atomic::{AtomicBool, Ordering};

static PENDING: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

/// True once since the last call if a watched binary location changed.
pub(super) fn take_pending() -> bool {
    PENDING.swap(false, Ordering::AcqRel)
}

/// Re-arm after a change that could not be acted on yet (busy or typing).
pub(super) fn rearm() {
    PENDING.store(true, Ordering::Release);
}

#[cfg_attr(
    not(all(target_os = "linux", not(test))),
    expect(
        unused_variables,
        reason = "inotify watcher is only implemented on Linux outside tests"
    )
)]
pub(super) fn ensure_started() {
    let already_started = STARTED.swap(true, Ordering::AcqRel);
    #[cfg(all(target_os = "linux", not(test)))]
    if !already_started {
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        if let Ok(path) = crate::build::current_binary_path()
            && let Some(dir) = path.parent()
        {
            let mut dirs: Vec<std::path::PathBuf> = Vec::new();
            if let Ok(path) = crate::build::current_binary_path()
                && let Some(dir) = path.parent()
            {
                dirs.push(dir.to_path_buf());
            }
            if let Ok(path) = crate::build::launcher_binary_path()
                && let Some(dir) = path.parent()
            {
                dirs.push(dir.to_path_buf());
            }
            if let Some(repo) = crate::build::get_repo_dir()
                && let Some(dir) = crate::build::selfdev_binary_path(&repo).parent()
            {
                dirs.push(dir.to_path_buf());
            }
            dirs.sort();
            dirs.dedup();
            if let Err(error) = std::thread::Builder::new()
                .name("jcode-bin-watch".to_string())
                .spawn(move || imp::run(dirs))
            {
                STARTED.store(false, Ordering::Release);
                crate::logging::warn(&format!("Failed to start binary watcher: {error}"));
            }
        }
    }
}

#[cfg(all(target_os = "linux", not(test)))]
mod imp {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    /// Builds write several files and swap symlinks; wait for quiet.
    const DEBOUNCE_MS: i32 = 750;

    pub(super) fn run(dirs: Vec<PathBuf>) {
        let Ok(inotify) = jcode_sys::Inotify::new() else {
            return;
        };
        let mask = libc::IN_CREATE
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE
            | libc::IN_ATTRIB
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF;
        let watched = dirs
            .iter()
            .filter(|dir| inotify.add_watch(dir, mask).is_ok())
            .count();
        if watched == 0 {
            return;
        }
        let mut buf = [0u8; 4096];
        let drained = |buf: &mut [u8]| matches!(jcode_sys::read(&inotify, buf), Ok(n) if n > 0);
        loop {
            // Block indefinitely: zero wakeups while nothing is published.
            match jcode_sys::poll_readable(&inotify, -1) {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
                Ok(_) => {}
            }
            if !drained(&mut buf) {
                break;
            }
            // Drain the burst until the publisher goes quiet.
            while matches!(jcode_sys::poll_readable(&inotify, DEBOUNCE_MS), Ok(true)) {
                if !drained(&mut buf) {
                    break;
                }
            }
            super::PENDING.store(true, Ordering::Release);
            crate::bus::Bus::global().publish(crate::bus::BusEvent::ClientBinaryChanged);
        }
    }
}
