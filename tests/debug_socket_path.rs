//! `jcode debug socket-path` prints the runtime dir and the daemon socket a
//! client would dial. TMPDIR differs between processes of one user (tool
//! calls, scripts, exports), so it must not change either line: a client that
//! resolved another socket would start a second server.
#![cfg(unix)]

fn socket_path(tmpdir: Option<&str>) -> String {
    let root = tempfile::tempdir().unwrap();
    let mut command = jcode_env::command(env!("CARGO_BIN_EXE_jcode"));
    command
        .current_dir(root.path())
        .env_clear()
        .env("HOME", root.path())
        .env("JCODE_HOME", root.path().join("jcode"))
        .env("JCODE_NO_TELEMETRY", "1")
        .env("NO_COLOR", "1")
        .env("PATH", "/usr/bin:/bin")
        .args(["debug", "socket-path"]);
    if let Some(tmpdir) = tmpdir {
        command.env("TMPDIR", tmpdir);
    }
    let output = command.output().expect("run jcode debug socket-path");
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn socket_path_is_the_same_under_any_tmpdir() {
    let scratch = tempfile::tempdir().unwrap();
    let unset = socket_path(None);
    assert_eq!(socket_path(Some("/tmp")), unset);
    assert_eq!(socket_path(Some(scratch.path().to_str().unwrap())), unset);

    let lines: Vec<&str> = unset.lines().collect();
    assert_eq!(lines.len(), 2, "{unset}");
    let (runtime, socket) = (lines[0], lines[1]);
    assert_eq!(socket, format!("{runtime}/jcode.sock"));
    assert!(!runtime.starts_with(scratch.path().to_str().unwrap()));
    #[cfg(target_os = "macos")]
    assert!(runtime.ends_with("/T/jcode"), "{runtime}");
}

#[test]
fn socket_path_creates_nothing() {
    let runtime = tempfile::tempdir().unwrap();
    let dir = runtime.path().join("absent");
    let output = jcode_env::command(env!("CARGO_BIN_EXE_jcode"))
        .env("JCODE_RUNTIME_DIR", &dir)
        .env("JCODE_HOME", runtime.path().join("home"))
        .env_remove("JCODE_SOCKET")
        .args(["debug", "socket-path"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}\n{}\n", dir.display(), dir.join("jcode.sock").display())
    );
    assert!(!dir.exists(), "socket-path created the runtime dir");
}
