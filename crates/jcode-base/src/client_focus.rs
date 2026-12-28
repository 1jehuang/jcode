//! Which jcode session each local client is showing.
//!
//! TUI clients record the session they display when they gain focus. The server
//! reads this to route `jcode transcript` text to the session the user is
//! looking at, and desktop-side tools (dictation, the voice companion) map a
//! focused window to its client's session. Plain files under `~/.jcode`, so
//! readers never need a live connection.

use anyhow::{Context, Result};
use std::sync::Mutex;

struct ClientSessionWrite {
    session_id: String,
    socket_override: Option<std::path::PathBuf>,
}

static CLIENT_SESSION_WRITE_CACHE: Mutex<Option<ClientSessionWrite>> = Mutex::new(None);

pub fn remember_last_focused_session(session_id: &str) -> Result<()> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(());
    }

    // Always rewrite the shared file (callers debounce): another client may
    // have taken it since this process last wrote the same session.
    let path = last_focused_session_path()?;
    if let Some(parent) = path.parent() {
        crate::storage::ensure_dir(parent)?;
    }
    std::fs::write(&path, session_id).context("failed to persist last focused jcode session")?;

    // Best effort: lets a global voice hold map a focused terminal window to
    // exactly this client's session, even with several CLIs open.
    if let Err(error) = remember_current_client_session(session_id) {
        crate::logging::warn(&format!("Cannot record focused client session: {error:#}"));
    }

    Ok(())
}

/// Record which session this TUI client process is showing without updating
/// the global last-focused session marker. Used when an unfocused background
/// client attaches or reloads so it never steals focus routing from the
/// foreground window.
pub fn remember_current_client_session(session_id: &str) -> Result<()> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(());
    }
    // Focus can be recorded before background startup selects the final
    // daemon. A resumed session keeps its ID across that socket change.
    let mut cache = CLIENT_SESSION_WRITE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let socket_override = jcode_env::var_os("JCODE_SOCKET").map(std::path::PathBuf::from);
    if cache.as_ref().is_some_and(|last| {
        last.session_id == session_id && last.socket_override == socket_override
    }) {
        return Ok(());
    }
    let socket = socket_override
        .clone()
        .unwrap_or_else(|| crate::storage::runtime_dir().join("jcode.sock"));
    remember_client_session(std::process::id(), session_id, &socket)?;
    *cache = Some(ClientSessionWrite {
        session_id: session_id.to_owned(),
        socket_override,
    });
    Ok(())
}

/// Last modification time of the global last-focused session marker, if any.
/// Used by focus caches to detect focus/tab switches without re-walking `/proc`.
pub fn last_focused_session_modified() -> Option<std::time::SystemTime> {
    let modified = || -> Result<std::time::SystemTime> {
        let path = last_focused_session_path()?;
        Ok(std::fs::metadata(path)?.modified()?)
    };
    match modified() {
        Ok(time) => Some(time),
        Err(error) => {
            if !error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                crate::logging::debug(&format!("Cannot stat focused session marker: {error:#}"));
            }
            None
        }
    }
}

pub fn last_focused_session() -> Result<Option<String>> {
    let path = last_focused_session_path()?;
    let session_id = match std::fs::read_to_string(path) {
        Ok(text) => text.trim().to_string(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).context("failed to read last focused jcode session"),
    };
    if session_id.is_empty() {
        return Ok(None);
    }

    if crate::storage::active_session_ids()
        .iter()
        .any(|id| id == &session_id)
    {
        Ok(Some(session_id))
    } else {
        Ok(None)
    }
}

fn client_sessions_dir() -> Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("client_sessions"))
}

/// Record which session a TUI client process is showing. Keyed by client PID.
fn remember_client_session(pid: u32, session_id: &str, socket: &std::path::Path) -> Result<()> {
    let dir = client_sessions_dir()?;
    crate::storage::ensure_dir(&dir)?;
    // Opportunistically drop markers of exited clients.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let alive = entry
                .file_name()
                .to_str()
                .and_then(|name| match name.parse::<u32>() {
                    Ok(pid) => Some(pid),
                    Err(error) => {
                        crate::logging::debug(&format!(
                            "Invalid client session marker filename: {error}"
                        ));
                        None
                    }
                })
                .is_some_and(|pid| std::path::Path::new(&format!("/proc/{pid}")).exists());
            if !alive
                && cfg!(target_os = "linux")
                && let Err(error) = std::fs::remove_file(entry.path())
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::logging::debug(&format!(
                    "Cannot remove stale client session marker: {error}"
                ));
            }
        }
    }
    // Keep the plain session marker compatible with existing readers. The
    // sidecar lets external dictation reach clients on dedicated daemons.
    let sockets = crate::storage::jcode_dir()?.join("client_sockets");
    crate::storage::ensure_dir(&sockets)?;
    std::fs::write(
        sockets.join(pid.to_string()),
        socket.as_os_str().as_encoded_bytes(),
    )?;
    std::fs::write(dir.join(pid.to_string()), session_id)?;
    Ok(())
}

pub fn registered_client_session(pid: u32) -> Option<String> {
    let path = match client_sessions_dir() {
        Ok(dir) => dir.join(pid.to_string()),
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot resolve client session directory: {error:#}"
            ));
            return None;
        }
    };
    let session_id = match std::fs::read_to_string(path) {
        Ok(text) => text.trim().to_string(),
        // A client that has not focused a session has no marker yet.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            crate::logging::warn(&format!("Cannot read registered client session: {error}"));
            return None;
        }
    };
    (!session_id.is_empty()).then_some(session_id)
}

/// Socket of a live local client displaying this session, when registered.
/// Never route an unknown session to an arbitrary dedicated daemon.
pub fn socket_for_session(session_id: &str) -> Option<std::path::PathBuf> {
    let dir = match crate::storage::jcode_dir() {
        Ok(dir) => dir.join("client_sockets"),
        Err(_) => {
            crate::logging::debug("Cannot locate client socket directory");
            return None;
        }
    };
    clients_showing_session(session_id)
        .into_iter()
        .find_map(|pid| read_client_socket(&dir, pid))
}

fn read_client_socket(dir: &std::path::Path, pid: u32) -> Option<std::path::PathBuf> {
    let bytes = match std::fs::read(dir.join(pid.to_string())) {
        Ok(bytes) => bytes,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                crate::logging::debug(&format!(
                    "Cannot read client socket registration: {}",
                    error.kind()
                ));
            }
            return None;
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        (!bytes.is_empty()).then(|| std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        match String::from_utf8(bytes) {
            Ok(path) => (!path.is_empty()).then(|| path.into()),
            Err(_) => {
                crate::logging::debug("Client socket registration contains invalid UTF-8");
                None
            }
        }
    }
}

/// PIDs of other live local TUI clients whose registered session is
/// `session_id`. Linux only: liveness and identity are read from `/proc`.
pub fn clients_showing_session(session_id: &str) -> Vec<u32> {
    match client_sessions_dir() {
        Ok(dir) => {
            clients_showing_session_in(&dir, session_id, std::process::id(), is_live_jcode_client)
        }
        Err(_) => Vec::new(),
    }
}

/// Snapshot all live TUI registrations, including clients of dedicated daemons.
#[cfg(target_os = "linux")]
pub(crate) fn registered_clients() -> Result<Vec<(u32, String)>> {
    Ok(registered_clients_in(&client_sessions_dir()?, |pid, _| {
        pid != std::process::id() && is_live_jcode_client(pid)
    }))
}

fn clients_showing_session_in(
    dir: &std::path::Path,
    session_id: &str,
    own_pid: u32,
    is_live: impl Fn(u32) -> bool,
) -> Vec<u32> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Vec::new();
    }
    let mut pids: Vec<_> = registered_clients_in(dir, |pid, shown| {
        pid != own_pid && shown == session_id && is_live(pid)
    })
    .into_iter()
    .map(|(pid, _)| pid)
    .collect();
    pids.sort_unstable();
    pids
}

fn registered_clients_in(
    dir: &std::path::Path,
    include: impl Fn(u32, &str) -> bool,
) -> Vec<(u32, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = match entry.file_name().to_str()?.parse::<u32>() {
                Ok(pid) => pid,
                // Unrelated files in the registry are not client markers.
                Err(_) => return None,
            };
            let shown = match std::fs::read_to_string(entry.path()) {
                Ok(shown) => shown,
                Err(error) => {
                    crate::logging::debug(&format!("Cannot read client session marker: {error}"));
                    return None;
                }
            };
            let shown = shown.trim();
            (!shown.is_empty() && include(pid, shown)).then(|| (pid, shown.to_owned()))
        })
        .collect()
}

/// The process and its ancestors, nearest first. On Linux the nearest owner
/// of a compositor window is usually the terminal hosting the client.
pub fn process_ancestry(pid: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut pid = pid;
    while pid > 1 && !chain.contains(&pid) {
        chain.push(pid);
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            break;
        };
        // The command name may contain spaces and parentheses; the parent pid
        // is the second field after the final ')'.
        let Some(parent) = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|ppid| match ppid.parse::<u32>() {
                Ok(parent) => Some(parent),
                Err(error) => {
                    crate::logging::debug(&format!("invalid parent pid for {pid}: {error}"));
                    None
                }
            })
        else {
            break;
        };
        pid = parent;
    }
    chain
}

/// A marker PID can be reused after its client exits, so require the process
/// to still be a jcode binary before anyone moves or closes its window.
fn is_live_jcode_client(pid: u32) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    match std::fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(exe) => exe
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("jcode")),
        // Exited or inaccessible processes cannot safely be identified as clients.
        Err(error) => {
            crate::logging::debug(&format!("Cannot identify client process {pid}: {error}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::clients_showing_session_in;

    #[test]
    fn finds_other_live_clients_showing_the_session() {
        let dir = tempfile::tempdir().unwrap();
        for (pid, session) in [(10, "a"), (11, "a\n"), (12, "b"), (13, "a"), (14, "a")] {
            std::fs::write(dir.path().join(pid.to_string()), session).unwrap();
        }
        std::fs::write(dir.path().join("junk"), "a").unwrap();
        std::fs::write(dir.path().join("999999999999999999999999"), "a").unwrap();
        // A numeric entry that cannot be read must not hide valid clients.
        std::fs::create_dir(dir.path().join("15")).unwrap();
        // 13 is this process, 14 has exited.
        let found = clients_showing_session_in(dir.path(), "a", 13, |pid| pid != 14);
        assert_eq!(found, vec![10, 11]);
        assert!(clients_showing_session_in(dir.path(), " ", 13, |_| true).is_empty());
        std::fs::write(dir.path().join("16"), " \n").unwrap();
        let mut clients = super::registered_clients_in(dir.path(), |pid, _| pid < 13);
        clients.sort();
        assert_eq!(
            clients,
            vec![(10, "a".into()), (11, "a".into()), (12, "b".into())]
        );
    }

    #[test]
    fn remember_current_client_session_does_not_clobber_last_focused_session() {
        let _guard = crate::storage::lock_test_env();
        let prev = jcode_env::var_os("JCODE_HOME");
        let temp = tempfile::TempDir::new().expect("tempdir");
        crate::env::set_var("JCODE_HOME", temp.path());
        if let Ok(mut cache) = super::CLIENT_SESSION_WRITE_CACHE.lock() {
            *cache = None;
        }

        let active_dir = temp.path().join("active_pids");
        std::fs::create_dir_all(&active_dir).expect("create active_pids");
        std::fs::write(active_dir.join("session_focused_1"), "111").expect("active focused");
        std::fs::write(active_dir.join("session_bg_2"), "222").expect("active bg");

        super::remember_last_focused_session("session_focused_1").expect("remember focused");
        super::remember_current_client_session("session_bg_2").expect("remember current only");

        assert_eq!(
            super::last_focused_session().expect("read last focused"),
            Some("session_focused_1".to_string()),
            "background client session update must not overwrite last_focused_session"
        );
        assert_eq!(
            super::registered_client_session(std::process::id()),
            Some("session_bg_2".to_string()),
            "per-PID client session marker should still be updated"
        );
        assert!(super::last_focused_session_modified().is_some());

        if let Some(prev) = prev {
            crate::env::set_var("JCODE_HOME", prev);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }
}

fn last_focused_session_path() -> Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("last_focused_client_session"))
}

#[cfg(test)]
mod socket_tests {
    #[test]
    fn resumed_session_rewrites_socket_after_background_selection() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", temp.path());
        let private = temp.path().join("private.sock");
        let pooled = temp.path().join("pooled.sock");
        let _socket = jcode_env::EnvVarGuard::set("JCODE_SOCKET", &private);
        let sockets = temp.path().join("client_sockets");
        let pid = std::process::id();
        let session = "session_resume_1";

        super::remember_current_client_session(session).unwrap();
        assert_eq!(super::read_client_socket(&sockets, pid), Some(private));
        jcode_env::set_var("JCODE_SOCKET", &pooled);
        super::remember_current_client_session(session).unwrap();
        assert_eq!(super::read_client_socket(&sockets, pid), Some(pooled));
        assert_eq!(
            super::registered_client_session(pid).as_deref(),
            Some(session)
        );
        assert!(!super::last_focused_session_path().unwrap().exists());
    }

    #[test]
    fn dedicated_socket_marker_roundtrips_and_missing_markers_fall_back() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(super::read_client_socket(dir.path(), 42), None);
        std::fs::write(dir.path().join("42"), "/tmp/jcode-serverless-42.sock").unwrap();
        assert_eq!(
            super::read_client_socket(dir.path(), 42),
            Some(std::path::PathBuf::from("/tmp/jcode-serverless-42.sock"))
        );
        std::fs::write(dir.path().join("42"), "").unwrap();
        assert_eq!(super::read_client_socket(dir.path(), 42), None);
    }
}
