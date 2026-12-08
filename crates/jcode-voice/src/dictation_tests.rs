#[cfg(target_os = "linux")]
use super::focused_jcode_session;
use super::{
    ClientCandidate, extract_session_short_name_from_window_title, normalize_session_short_name,
    parse_ppid, read_resumed_session_id, run_command, select_candidate,
};
use jcode_base::client_focus::{last_focused_session, remember_last_focused_session};
#[cfg(target_os = "linux")]
use std::ffi::OsString;

#[cfg(target_os = "linux")]
struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

#[cfg(target_os = "linux")]
impl EnvVarGuard {
    fn set<K: AsRef<std::ffi::OsStr>>(key: &'static str, value: K) -> Self {
        let previous = jcode_env::var_os(key);
        jcode_base::env::set_var(key, value);
        Self { key, previous }
    }
}

#[cfg(target_os = "linux")]
impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            jcode_base::env::set_var(self.key, previous);
        } else {
            jcode_base::env::remove_var(self.key);
        }
    }
}

#[cfg(target_os = "linux")]
struct ChildGuard(std::process::Child);

#[cfg(target_os = "linux")]
impl ChildGuard {
    fn spawn_named(name: &str) -> Self {
        let child = jcode_env::command("python3")
                .args([
                    "-c",
                    "import ctypes, sys, time; libc = ctypes.CDLL(None); libc.prctl(15, sys.argv[1].encode(), 0, 0, 0); time.sleep(30)",
                    name,
                ])
                .spawn()
                .expect("spawn named helper process");
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

#[cfg(target_os = "linux")]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn install_fake_niri(bin_dir: &std::path::Path, pid: u32, title: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(bin_dir).expect("create fake bin dir");
    let script = bin_dir.join("niri");
    let json = serde_json::json!({
        "pid": pid,
        "title": title,
        "app_id": "kitty"
    });
    std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", json))
        .expect("write fake niri script");
    let mut perms = std::fs::metadata(&script)
        .expect("fake niri metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod fake niri");
}

#[test]
fn parse_ppid_from_proc_status() {
    let status = "Name:\tbash\nState:\tS (sleeping)\nPPid:\t1234\n";
    assert_eq!(parse_ppid(status), Some(1234));
}

#[tokio::test]
async fn run_command_trims_trailing_newlines() {
    let text = run_command("printf 'hello from test\\n'", 5)
        .await
        .expect("dictation command should succeed");
    assert_eq!(text, "hello from test");
}

#[test]
fn select_candidate_prefers_title_match() {
    let candidates = vec![
        ClientCandidate {
            pid: 1,
            short_name: "whale".to_string(),
            session_id: Some("session_whale_1".to_string()),
        },
        ClientCandidate {
            pid: 2,
            short_name: "crab".to_string(),
            session_id: Some("session_crab_1".to_string()),
        },
    ];

    let selected = select_candidate(&candidates, Some("🦀 jcode/sleeping Crab [self-dev]"))
        .expect("should select matching candidate");
    assert_eq!(selected.short_name, "crab");
}

#[test]
fn read_resumed_session_id_from_cmdline_for_current_process() {
    let _ = read_resumed_session_id(std::process::id());
}

#[test]
fn extract_session_short_name_from_jcode_window_title() {
    assert_eq!(
        extract_session_short_name_from_window_title("🦢 jcode/cliff Swan [self-dev]"),
        Some("swan".to_string())
    );
    assert_eq!(
        extract_session_short_name_from_window_title("🦊 jcode Fox"),
        Some("fox".to_string())
    );
    assert_eq!(
        extract_session_short_name_from_window_title("🌐 jcode Fox · last ~18s"),
        Some("fox".to_string())
    );
    assert_eq!(
        extract_session_short_name_from_window_title("🌐 jcode Mushroom · +2 -2 · last ~16s"),
        Some("mushroom".to_string())
    );
}

#[test]
fn normalize_session_short_name_strips_wrapping_punctuation() {
    assert_eq!(
        normalize_session_short_name("[Swan]"),
        Some("swan".to_string())
    );
    assert_eq!(
        normalize_session_short_name("Polar-bear"),
        Some("polar-bear".to_string())
    );
}

#[test]
fn remember_and_read_last_focused_session() {
    let _guard = jcode_base::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_HOME");
    let temp = tempfile::TempDir::new().expect("tempdir");
    jcode_base::env::set_var("JCODE_HOME", temp.path());

    let active_dir = temp.path().join("active_pids");
    std::fs::create_dir_all(&active_dir).expect("create active_pids");
    std::fs::write(active_dir.join("session_whale_123"), "99999").expect("write active pid");

    remember_last_focused_session("session_whale_123").expect("remember session");
    assert_eq!(
        last_focused_session().expect("read session"),
        Some("session_whale_123".to_string())
    );

    if let Some(prev) = prev {
        jcode_base::env::set_var("JCODE_HOME", prev);
    } else {
        jcode_base::env::remove_var("JCODE_HOME");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn focused_jcode_session_uses_niri_window_title_when_process_name_is_generic() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("tempdir");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());

    let active_dir = temp.path().join("active_pids");
    std::fs::create_dir_all(&active_dir).expect("create active_pids");
    std::fs::write(active_dir.join("session_swan_123"), "12345").expect("write active pid");

    let focused_process = ChildGuard::spawn_named("jcode");
    let bin_dir = temp.path().join("bin");
    install_fake_niri(
        &bin_dir,
        focused_process.pid(),
        "🦢 jcode/cliff Swan [self-dev]",
    );

    let prev_path = jcode_env::var_os("PATH").unwrap_or_default();
    let mut path = OsString::from(bin_dir.as_os_str());
    path.push(":");
    path.push(prev_path);
    let _path = EnvVarGuard::set("PATH", path);

    assert_eq!(
        focused_jcode_session().expect("resolve focused session"),
        Some("session_swan_123".to_string())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn focused_cli_session_uses_client_registry_for_task_titled_windows() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("tempdir");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());

    let focused_process = ChildGuard::spawn_named("kitty");
    let registry = temp.path().join("client_sessions");
    std::fs::create_dir_all(&registry).expect("create registry");
    std::fs::write(
        registry.join(focused_process.pid().to_string()),
        "session_fox_123",
    )
    .expect("register client");

    let bin_dir = temp.path().join("bin");
    install_fake_niri(
        &bin_dir,
        focused_process.pid(),
        "🌐 Let MCP tools be added mid-session · work ~8m58s",
    );
    let prev_path = jcode_env::var_os("PATH").unwrap_or_default();
    let mut path = OsString::from(bin_dir.as_os_str());
    path.push(":");
    path.push(prev_path);
    let _path = EnvVarGuard::set("PATH", path);

    assert_eq!(
        super::focused_cli_session().expect("resolve focused session"),
        Some("session_fox_123".to_string())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn focused_cli_session_ignores_unrelated_windows() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("tempdir");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    std::fs::create_dir_all(temp.path().join("active_pids")).expect("active_pids");
    std::fs::write(temp.path().join("active_pids/session_fox_1"), "1").expect("pid");
    remember_last_focused_session("session_fox_1").expect("remember");

    let focused_process = ChildGuard::spawn_named("firefox");
    let bin_dir = temp.path().join("bin");
    install_fake_niri(&bin_dir, focused_process.pid(), "Mozilla Firefox");
    let prev_path = jcode_env::var_os("PATH").unwrap_or_default();
    let mut path = OsString::from(bin_dir.as_os_str());
    path.push(":");
    path.push(prev_path);
    let _path = EnvVarGuard::set("PATH", path);

    assert_eq!(super::focused_cli_session().expect("resolve"), None);
}

/// kitty runs every OS window from one process, so a focused window's PID tree
/// can hold several registered clients. The last-focused one must win, not the
/// window title or the first candidate.
#[cfg(target_os = "linux")]
#[test]
fn shared_terminal_process_routes_to_last_focused_client() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("tempdir");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());

    let first = ChildGuard::spawn_named("jcode");
    let second = ChildGuard::spawn_named("jcode");
    let registry = temp.path().join("client_sessions");
    std::fs::create_dir_all(&registry).expect("create registry");
    let active = temp.path().join("active_pids");
    std::fs::create_dir_all(&active).expect("create active_pids");
    for (child, session) in [(&first, "session_owl_1"), (&second, "session_tiger_2")] {
        std::fs::write(registry.join(child.pid().to_string()), session).expect("register");
        std::fs::write(active.join(session), child.pid().to_string()).expect("active");
    }
    std::fs::write(
        temp.path().join("last_focused_client_session"),
        "session_tiger_2",
    )
    .expect("last focused");

    // This test process stands in for the shared kitty process.
    let window = super::NiriFocusedWindow {
        id: Some(44),
        pid: std::process::id(),
        title: Some("🌐 jcode/citadel Owl".to_string()),
        _app_id: Some("kitty".to_string()),
        focus_timestamp: None,
    };
    assert_eq!(
        super::resolve_session_for_window(&window),
        Some("session_tiger_2".to_string())
    );
}

#[test]
fn cache_title_key_ignores_live_metrics_but_keeps_tab_title() {
    assert_eq!(
        super::cache_title_key(Some("🌐 Fix bug · last ~18s")),
        super::cache_title_key(Some("🌐 Fix bug · last ~45s"))
    );
    assert_ne!(
        super::cache_title_key(Some("🌐 Fix bug · last ~18s")),
        super::cache_title_key(Some("🦊 Other tab · last ~18s"))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn focused_cli_window_invalidates_cache_when_last_focused_changes() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("tempdir");
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _no_socket = EnvVarGuard::set("NIRI_SOCKET", temp.path().join("no-niri.sock"));

    // Spawn a child process standing in for a shared single-instance kitty
    // (must have a distinct PID from this test process because `window_is_desktop`
    // filters out `std::process::id()`), with two child processes inside it.
    let pids_file = temp.path().join("child_pids");
    let parent = ChildGuard(
        jcode_env::command("python3")
            .args([
                "-c",
                "import subprocess, sys, time\n\
                 a = subprocess.Popen(['sleep', '5'])\n\
                 b = subprocess.Popen(['sleep', '5'])\n\
                 open(sys.argv[1], 'w').write(f'{a.pid} {b.pid}\\n')\n\
                 time.sleep(5)\n",
                pids_file.to_str().unwrap(),
            ])
            .spawn()
            .expect("spawn shared terminal helper"),
    );
    let mut child_pids = None;
    for _ in 0..50 {
        if let Ok(text) = std::fs::read_to_string(&pids_file) {
            let parsed: Vec<u32> = text
                .split_whitespace()
                .filter_map(|part| part.parse().ok())
                .collect();
            if parsed.len() == 2 {
                child_pids = Some((parsed[0], parsed[1]));
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (pid_a, pid_b) = child_pids.expect("helper wrote two child PIDs");

    let registry = temp.path().join("client_sessions");
    std::fs::create_dir_all(&registry).expect("create registry");
    let active = temp.path().join("active_pids");
    std::fs::create_dir_all(&active).expect("create active_pids");
    for (pid, session) in [(pid_a, "session_owl_10"), (pid_b, "session_tiger_20")] {
        std::fs::write(registry.join(pid.to_string()), session).expect("register");
        std::fs::write(active.join(session), pid.to_string()).expect("active");
    }

    let last_path = temp.path().join("last_focused_client_session");
    std::fs::write(&last_path, "session_owl_10").expect("last focused owl");

    let bin_dir = temp.path().join("bin");
    install_fake_niri(&bin_dir, parent.pid(), "🌐 Shared kitty");
    let prev_path = jcode_env::var_os("PATH").unwrap_or_default();
    let mut path = OsString::from(bin_dir.as_os_str());
    path.push(":");
    path.push(prev_path);
    let _path = EnvVarGuard::set("PATH", path);

    assert_eq!(
        super::focused_cli_session().expect("resolve owl"),
        Some("session_owl_10".to_string())
    );

    // Simulate switching to another tab in the same kitty window (same window id & pid):
    // updating last_focused_client_session (and bumping mtime) must invalidate the cache.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&last_path, "session_tiger_20").expect("last focused tiger");
    assert_eq!(
        super::focused_cli_session().expect("resolve tiger"),
        Some("session_tiger_20".to_string())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn voice_delivery_uses_target_sessions_dedicated_daemon() {
    use std::io::{BufRead, BufReader, Write};
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _socket = EnvVarGuard::set("JCODE_SOCKET", temp.path().join("wrong.sock"));
    // The registry validates the executable, not a spoofable process name.
    let executable = temp.path().join("jcode-voice-fixture");
    std::fs::copy("/bin/sleep", &executable).unwrap();
    let child = ChildGuard(
        std::process::Command::new(executable)
            .arg("30")
            .spawn()
            .unwrap(),
    );
    let registry = temp.path().join("client_sessions");
    let sockets = temp.path().join("client_sockets");
    std::fs::create_dir_all(&registry).unwrap();
    std::fs::create_dir_all(&sockets).unwrap();
    std::fs::write(
        registry.join(child.pid().to_string()),
        "ses_serverless_voice",
    )
    .unwrap();
    let main = temp.path().join("dedicated.sock");
    std::fs::write(
        sockets.join(child.pid().to_string()),
        main.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let listener =
        std::os::unix::net::UnixListener::bind(temp.path().join("dedicated-debug.sock")).unwrap();
    let receiver = std::thread::spawn(move || {
        for expected in ["voice_activity", "transcript"] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["type"], expected);
            assert_eq!(request["session_id"], "ses_serverless_voice");
            stream.write_all(b"{\"type\":\"done\",\"id\":1}\n").unwrap();
        }
    });
    let timeout = std::time::Duration::from_secs(5);
    super::send_voice_activity_blocking(
        "ses_serverless_voice",
        jcode_base::protocol::VoiceActivity::Idle,
        timeout,
    )
    .unwrap();
    super::send_transcript_blocking(
        "hello",
        jcode_base::protocol::TranscriptMode::Send,
        Some("ses_serverless_voice".into()),
        timeout,
    )
    .unwrap();
    receiver.join().unwrap();
}
