//! `/desktop`: open the current session in Jcode Desktop.
//!
//! The first launch becomes the shared single-panel host. Later launches
//! forward their arguments to it, so both the live ID and its daemon socket
//! belong to the window, not to the host's environment.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{App, DisplayMessage};

const DESKTOP_BIN_ENV: &str = "JCODE_DESKTOP_BIN";

fn desktop_binary_name() -> &'static str {
    if cfg!(windows) {
        "jcode-desktop.exe"
    } else {
        "jcode-desktop"
    }
}

fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Candidate locations for the Desktop executable, in priority order.
fn desktop_binary_candidates(
    env_override: Option<PathBuf>,
    current_exe: Option<PathBuf>,
    path_var: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Vec<PathBuf> {
    let name = desktop_binary_name();
    let mut out = Vec::new();
    if let Some(path) = env_override {
        out.push(path);
    }
    // Desktop packages ship the `jcode` CLI next to `jcode-desktop`.
    if let Some(dir) = current_exe.as_deref().and_then(Path::parent) {
        out.push(dir.join(name));
    }
    if let Some(path_var) = path_var {
        out.extend(std::env::split_paths(&path_var).map(|dir| dir.join(name)));
    }
    if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/Applications/Jcode.app/Contents/MacOS").join(name));
        if let Some(home) = &home {
            out.push(
                home.join("Applications/Jcode.app/Contents/MacOS")
                    .join(name),
            );
        }
    }
    out
}

pub(super) fn find_desktop_binary() -> Option<PathBuf> {
    desktop_binary_candidates(
        jcode_env::var_os(DESKTOP_BIN_ENV).map(PathBuf::from),
        std::env::current_exe().ok(),
        jcode_env::var_os("PATH"),
        jcode_env::home_dir(),
    )
    .into_iter()
    .find(|path| is_executable(path))
}

fn desktop_session_id(app: &App) -> Result<&str, &'static str> {
    if !app.is_remote {
        return Err(
            "/desktop needs a live Jcode server. This standalone session cannot be shared.",
        );
    }
    // A resume can prefill remote_session_id from disk before the daemon
    // confirms the attach. Never use that preview or the local draft ID.
    app.remote_session_id
        .as_deref()
        .filter(|id| {
            !id.trim().is_empty()
                && app.remote_startup_phase.is_none()
                && app.remote_history_wait_started.is_none()
        })
        .ok_or("This session is still connecting. Try /desktop again once it loads.")
}

fn session_socket_arg(mut socket: PathBuf) -> io::Result<String> {
    // Preserve the exact spelling of rooted sockets (including /tmp/... on
    // Windows). Windows pipe names are derived from the path string itself.
    if !socket.has_root() {
        if cfg!(windows) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Desktop needs an absolute Windows socket path",
            ));
        }
        socket = std::path::absolute(socket)?;
    }
    let path = socket.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Desktop needs a UTF-8 socket path",
        )
    })?;
    Ok(format!("--session-socket={path}"))
}

fn desktop_command(
    binary: &Path,
    session_id: &str,
    working_dir: Option<&Path>,
) -> io::Result<Command> {
    let mut command = jcode_env::command(binary);
    command
        .arg("--single-panel")
        .arg(format!("--session={session_id}"))
        .arg(session_socket_arg(crate::server::socket_path())?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Only this window attaches to the TUI daemon. The host may outlive it
    // and start an unrelated shared bridge. Never give it a per-run grant.
    for key in crate::serverless_client::SERVERLESS_SESSION_ENV {
        command.env_remove(key);
    }
    for key in [
        "JCODE_SOCKET",
        "JCODE_SESSION_ID",
        "JCODE_PER_RUN_SERVER_OWNER_PID",
        "JCODE_SERVER_OWNER_PID",
        "JCODE_SERVER_SCOPE",
        "JCODE_TEMP_SERVER",
        "JCODE_TEMP_SERVER_IDLE_SECS",
        "JCODE_SERVERLESS",
        "JCODE_SERVERLESS_HOST",
        "JCODE_TENANT_GRANT",
    ] {
        command.env_remove(key);
    }
    if let Some(dir) = working_dir {
        command.env("JCODE_DESKTOP_WORKING_DIR", dir);
    }
    Ok(command)
}

fn spawn_detached(mut command: Command) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Keep Desktop alive after this terminal closes.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = command.spawn()?;
    // Reap in the background so the forwarding launcher never lingers as a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub(super) fn handle_desktop_command(app: &mut App, trimmed: &str) -> bool {
    let mut words = trimmed.split_whitespace();
    if words.next() != Some("/desktop") {
        return false;
    }
    if words.next().is_some() {
        app.push_display_message(DisplayMessage::error(
            "Usage: /desktop (opens this session in Jcode Desktop)".to_string(),
        ));
        return true;
    }

    let session_id = match desktop_session_id(app) {
        Ok(id) => id,
        Err(message) => {
            app.push_display_message(DisplayMessage::error(message.to_string()));
            return true;
        }
    };

    let Some(binary) = find_desktop_binary() else {
        app.push_display_message(DisplayMessage::error(format!(
            "Jcode Desktop was not found. Install it from https://jcode.sh/desktop, \
             put `{}` on PATH, or set {DESKTOP_BIN_ENV}.",
            desktop_binary_name()
        )));
        return true;
    };

    let working_dir = app.session.working_dir.as_deref().map(Path::new);
    match desktop_command(&binary, session_id, working_dir).and_then(spawn_detached) {
        Ok(()) => {
            app.push_display_message(DisplayMessage::system(format!(
                "Opening session `{session_id}` in Jcode Desktop."
            )));
            app.set_status_notice("Opened in Desktop");
        }
        Err(error) => app.push_display_message(DisplayMessage::error(format!(
            "Failed to launch Jcode Desktop ({}): {error}",
            binary.display()
        ))),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_env::EnvVarGuard;

    #[test]
    fn launch_uses_the_default_or_overridden_native_socket_per_window() {
        let _lock = crate::storage::lock_test_env();
        let runtime = tempfile::tempdir().unwrap();
        let _runtime = EnvVarGuard::set("JCODE_RUNTIME_DIR", runtime.path());
        let _default = EnvVarGuard::remove("JCODE_SOCKET");
        let default = runtime.path().join("jcode.sock");
        for socket in [
            None,
            Some("/tmp/jcode-serverless-42.sock"),
            Some("/tmp/custom = 1.sock"),
        ] {
            let _override = socket.map(|path| EnvVarGuard::set("JCODE_SOCKET", path));
            let expected = socket.unwrap_or_else(|| default.to_str().unwrap());
            let command = desktop_command(Path::new("desktop"), "session_abc", None).unwrap();
            assert_eq!(
                command.get_args().collect::<Vec<_>>(),
                [
                    "--single-panel",
                    "--session=session_abc",
                    &format!("--session-socket={expected}")
                ]
            );
        }
    }

    #[test]
    fn shared_host_does_not_inherit_daemon_routing_or_grants() {
        let _lock = crate::storage::lock_test_env();
        let _socket = EnvVarGuard::set("JCODE_SOCKET", "/tmp/jcode-serverless-42.sock");
        let _grant = EnvVarGuard::set("JCODE_SERVERLESS_GRANT", "test-grant");
        let dir = Path::new("/work/project");
        let command = desktop_command(Path::new("desktop"), "session_live", Some(dir)).unwrap();
        for key in [
            "JCODE_SOCKET",
            "JCODE_PER_RUN_SERVER_OWNER_PID",
            "JCODE_SERVER_SCOPE",
            "JCODE_SERVER_OWNER_PID",
            "JCODE_TEMP_SERVER",
            "JCODE_SERVERLESS",
            "JCODE_SERVERLESS_HOST",
            "JCODE_SERVERLESS_RUNTIME",
            "JCODE_SERVERLESS_GRANT",
            "JCODE_SERVERLESS_VAULT_KEYS",
            "JCODE_MOBILE_GRANT_B64",
            "JCODE_TENANT_GRANT",
        ] {
            assert!(
                command.get_envs().any(|(k, v)| k == key && v.is_none()),
                "must remove {key}"
            );
        }
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "JCODE_DESKTOP_WORKING_DIR" && v == Some(dir.as_os_str()))
        );
        assert_eq!(
            jcode_env::var("JCODE_SERVERLESS_GRANT").unwrap(),
            "test-grant"
        );
        assert_eq!(
            crate::server::socket_path(),
            Path::new("/tmp/jcode-serverless-42.sock")
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_socket_is_absolute_and_invalid_utf8_is_not_replaced() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let path = "run dir/daemon.sock";
        let expected = std::env::current_dir().unwrap().join(path);
        assert_eq!(
            session_socket_arg(path.into()).unwrap(),
            format!("--session-socket={}", expected.display())
        );
        assert!(session_socket_arg(OsStr::from_bytes(b"/tmp/\xff.sock").into()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_pipe_identity_is_not_rewritten() {
        let path = r"C:\run\..\daemon.sock";
        assert_eq!(
            session_socket_arg(path.into()).unwrap(),
            format!("--session-socket={path}")
        );
        assert!(session_socket_arg("relative.sock".into()).is_err());
    }

    #[test]
    fn desktop_requires_a_live_session_not_a_draft_or_resume_preview() {
        let mut app = super::super::tests::create_test_app();
        let expect_error = |app: &mut App, expected: &str| {
            assert!(handle_desktop_command(app, "/desktop"));
            let notice = app.display_messages.last().unwrap();
            assert!(notice.content.contains(expected));
        };
        expect_error(&mut app, "standalone");

        app.is_remote = true;
        app.resume_session_id = Some("resuming".into());
        expect_error(&mut app, "still connecting");
        app.remote_session_id = Some(" ".into());
        assert!(desktop_session_id(&app).is_err());
        app.remote_session_id = app.resume_session_id.clone();
        app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::Connecting);
        assert!(desktop_session_id(&app).is_err());
        app.clear_remote_startup_phase();
        app.begin_remote_history_wait();
        assert!(desktop_session_id(&app).is_err());
        app.bind_remote_session("session_live");
        app.clear_remote_history_wait();
        assert_eq!(desktop_session_id(&app), Ok("session_live"));
    }

    #[test]
    fn candidates_prefer_override_then_sibling_then_path() {
        let path = std::env::join_paths(["/p1", "/p2"]).unwrap();
        let candidates = desktop_binary_candidates(
            Some(PathBuf::from("/override/jd")),
            Some(PathBuf::from("/bundle/jcode")),
            Some(path),
            None,
        );
        let name = desktop_binary_name();
        assert_eq!(candidates[0], PathBuf::from("/override/jd"));
        assert_eq!(candidates[1], Path::new("/bundle").join(name));
        assert_eq!(candidates[2], Path::new("/p1").join(name));
        assert_eq!(candidates[3], Path::new("/p2").join(name));
    }
}
