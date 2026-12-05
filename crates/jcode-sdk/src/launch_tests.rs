use super::*;

#[test]
fn relative_global_home_uses_launcher_working_directory() {
    use std::os::unix::fs::PermissionsExt;
    const ROOT: &str = "JCODE_SDK_RELATIVE_HOME_TEST_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = fs::canonicalize(root).unwrap();
        let binary = root.join("capture-home");
        let captured = root.join("captured-home");
        fs::create_dir(root.join("parent")).unwrap();
        fs::write(root.join("parent/config.toml"), "private settings").unwrap();
        fs::create_dir(root.join("state")).unwrap();
        fs::create_dir(root.join("elsewhere")).unwrap();
        fs::write(root.join("state/config.toml"), "shared settings").unwrap();
        fs::write(
            &binary,
            "#!/bin/sh\nprintf '%s\\n' \"$JCODE_GLOBAL_HOME\" > \"$CAPTURE_PATH\"\ncat \"$JCODE_GLOBAL_HOME/config.toml\" >> \"$CAPTURE_PATH\"\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let mut options = LaunchOptions {
            jcode_home: Some(root.join("instance")),
            working_dir: Some(root.join("elsewhere")),
            inherit_logins: true,
            binary: Some(binary),
            startup_timeout: Duration::from_secs(2),
            ..LaunchOptions::default()
        };
        options.env.insert(
            OsString::from("CAPTURE_PATH"),
            captured.as_os_str().to_owned(),
        );
        assert!(launch_instance(&options).is_err());
        assert_eq!(
            fs::read_to_string(root.join("instance/config.toml")).unwrap(),
            if std::env::var_os("JCODE_GLOBAL_HOME").is_some() {
                "private settings"
            } else {
                "shared settings"
            }
        );
        assert_eq!(
            fs::read_to_string(captured).unwrap(),
            format!("{}\nshared settings", root.join("state").display())
        );
        return;
    }
    for nested in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "launch::tests::relative_global_home_uses_launcher_working_directory",
                "--nocapture",
            ])
            .current_dir(root.path())
            .env(ROOT, root.path())
            .env("HOME", root.path())
            .env("JCODE_HOME", if nested { "./parent" } else { "./state" })
            .env_remove("JCODE_GLOBAL_HOME");
        if nested {
            command.env("JCODE_GLOBAL_HOME", "./state");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "nested={nested}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(root.path().join("captured-home").is_file());
    }
}

#[cfg(unix)]
#[test]
fn swarm_model_reaches_runtime_and_overrides_generic_environment() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = tempfile::tempdir().expect("sandbox");
    let binary = sandbox.path().join("capture-env");
    let captured = sandbox.path().join("swarm-model.txt");
    fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s|%s' \"$JCODE_SWARM_MODEL\" \"$JCODE_GLOBAL_HOME\" > \"$CAPTURE_PATH\"\nexit 1\n",
    )
    .expect("write fake runtime");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
        .expect("make fake runtime executable");

    let mut options = LaunchOptions {
        jcode_home: Some(sandbox.path().join("instance")),
        inherit_logins: false,
        binary: Some(binary),
        swarm_model: Some("inherit".to_string()),
        startup_timeout: Duration::from_secs(2),
        ..LaunchOptions::default()
    };
    options.env.insert(
        OsString::from("CAPTURE_PATH"),
        captured.as_os_str().to_owned(),
    );
    options.env.insert(
        OsString::from("JCODE_SWARM_MODEL"),
        OsString::from("unwanted-model"),
    );
    options.env.insert(
        OsString::from("JCODE_GLOBAL_HOME"),
        OsString::from("unwanted-home"),
    );

    assert!(
        launch_instance(&options).is_err(),
        "fake runtime should fail startup"
    );
    assert_eq!(
        fs::read_to_string(captured).expect("captured model"),
        format!(
            "inherit|{}",
            std::path::absolute(
                std::env::var_os("JCODE_GLOBAL_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(user_jcode_home)
            )
            .unwrap()
            .display()
        )
    );
}

#[cfg(unix)]
#[test]
fn wake_mode_reaches_runtime_and_overrides_generic_environment() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = tempfile::tempdir().expect("sandbox");
    let binary = sandbox.path().join("capture-env");
    let captured = sandbox.path().join("wake-mode.txt");
    fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s' \"$JCODE_WAKE_MODE\" > \"$CAPTURE_PATH\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let mut options = LaunchOptions {
        jcode_home: Some(sandbox.path().join("instance")),
        inherit_logins: false,
        binary: Some(binary),
        wake_mode: Some(WakeMode::External),
        startup_timeout: Duration::from_secs(2),
        ..LaunchOptions::default()
    };
    options
        .env
        .insert("CAPTURE_PATH".into(), captured.as_os_str().to_owned());
    options
        .env
        .insert("JCODE_WAKE_MODE".into(), "internal".into());
    assert!(launch_instance(&options).is_err());
    assert_eq!(fs::read_to_string(captured).unwrap(), "external");
}

#[cfg(unix)]
#[test]
fn private_instances_disable_auto_update() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = tempfile::tempdir().expect("sandbox");
    let binary = sandbox.path().join("capture-env");
    let captured = sandbox.path().join("auto-update.txt");
    fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s|%s' \"${JCODE_NO_AUTO_UPDATE-unset}\" \"$*\" > \"$CAPTURE_PATH\"\nexit 1\n",
    )
    .expect("write fake runtime");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
        .expect("make fake runtime executable");

    let mut options = LaunchOptions {
        jcode_home: Some(sandbox.path().join("instance")),
        inherit_logins: false,
        binary: Some(binary),
        startup_timeout: Duration::from_secs(2),
        ..LaunchOptions::default()
    };
    options.env.insert(
        OsString::from("CAPTURE_PATH"),
        captured.as_os_str().to_owned(),
    );

    assert!(
        launch_instance(&options).is_err(),
        "fake runtime should fail startup"
    );
    assert_eq!(
        fs::read_to_string(captured).expect("captured bridge invocation"),
        format!(
            "1|--no-update api-bridge --api-socket {}",
            sandbox.path().join("instance/run/jcode-api.sock").display()
        )
    );
}

#[test]
fn dropping_an_ephemeral_instance_stops_its_bridge_and_removes_its_home() {
    let home = tempfile::Builder::new()
        .prefix("jcode-sdk-instance-")
        .tempdir()
        .expect("temp home")
        .keep();
    let runtime_dir = home.join("run");
    fs::create_dir(&runtime_dir).expect("runtime dir");
    let child = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("sleep child");
    let pid = child.id() as i32;
    let instance = LaunchedInstance {
        socket_path: runtime_dir.join("jcode-api.sock"),
        jcode_home: home.clone(),
        runtime_dir,
        child: Mutex::new(Some(child)),
        ephemeral: true,
        cleanup_timeout: Duration::ZERO,
        stopped: AtomicBool::new(false),
    };

    drop(instance);

    assert!(!process_exists(pid), "owned bridge process survived Drop");
    assert!(!home.exists(), "ephemeral instance home survived Drop");
}

/// A daemon owned by the test. Its reaper thread reaps the child as soon as it
/// exits, so a stopped daemon is never left as a zombie that still answers
/// `kill(pid, 0)`. The reaper runs on its own thread because `launch_instance`
/// stops daemons synchronously, before it returns to the test.
struct StandInDaemon {
    pid: i32,
    exited: std::sync::mpsc::Receiver<()>,
}

impl StandInDaemon {
    fn spawn() -> Self {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("stand-in daemon");
        let pid = child.id() as i32;
        let (exited_tx, exited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match child.try_wait() {
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Ok(Some(_)) => break,
                    // Never leak the stand-in, even when nothing stopped it.
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            let _ = exited_tx.send(());
        });
        Self { pid, exited }
    }

    fn is_running(&self) -> bool {
        matches!(
            self.exited.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        )
    }

    fn wait_for_exit(&self, timeout: Duration) -> bool {
        self.exited.recv_timeout(timeout).is_ok()
    }
}

impl Drop for StandInDaemon {
    fn drop(&mut self) {
        if self.is_running() {
            // SAFETY: the reaper has not reaped the child yet, so this pid still names it.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
            }
        }
    }
}

/// Registers the stand-in daemon for this runtime, as a real bridge's daemon would.
const REGISTER_DAEMON: &str = r#"printf '{"x":{"socket":"%s","pid":%s}}' "$JCODE_RUNTIME_DIR/jcode.sock" "$DAEMON_PID" > "$JCODE_HOME/servers.json""#;

/// Launch a fake `jcode` whose body is `script`; `DAEMON_PID` names `daemon`.
fn launch_with_fake_runtime(
    sandbox: &Path,
    script: &str,
    daemon: &StandInDaemon,
    jcode_home: Option<PathBuf>,
    startup_timeout: Duration,
) -> Result<LaunchedInstance> {
    use std::os::unix::fs::PermissionsExt;

    let binary = sandbox.join("fake-jcode");
    fs::write(&binary, format!("#!/bin/sh\n{script}\n")).expect("write fake runtime");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
        .expect("make fake runtime executable");
    let mut options = LaunchOptions {
        jcode_home,
        inherit_logins: false,
        binary: Some(binary),
        startup_timeout,
        ..LaunchOptions::default()
    };
    options.env.insert(
        OsString::from("DAEMON_PID"),
        OsString::from(daemon.pid.to_string()),
    );
    launch_instance(&options)
}

#[test]
fn failed_startup_stops_daemon_when_jcode_exits() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let daemon = StandInDaemon::spawn();
    let error = launch_with_fake_runtime(
        sandbox.path(),
        &format!("{REGISTER_DAEMON}\nexit 1"),
        &daemon,
        None,
        Duration::from_secs(5),
    )
    .err()
    .expect("a runtime that exits should fail startup");
    assert_eq!(error.kind, ErrorKind::StartupFailed);
    assert!(
        daemon.wait_for_exit(Duration::from_secs(2)),
        "daemon registered by the failed runtime survived startup failure"
    );
}

#[test]
fn failed_startup_stops_daemon_when_socket_never_appears() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let daemon = StandInDaemon::spawn();
    let error = launch_with_fake_runtime(
        sandbox.path(),
        &format!("{REGISTER_DAEMON}\nexec sleep 30"),
        &daemon,
        None,
        Duration::from_secs(2),
    )
    .err()
    .expect("a runtime without an API socket should time out");
    assert_eq!(error.kind, ErrorKind::StartupTimeout);
    assert!(
        daemon.wait_for_exit(Duration::from_secs(2)),
        "daemon registered by the timed-out runtime survived startup failure"
    );
}

#[test]
fn failed_startup_leaves_a_daemon_registered_before_the_launch_running() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("instance");
    let runtime_dir = home.join("run");
    fs::create_dir_all(&runtime_dir).expect("runtime dir");
    let daemon = StandInDaemon::spawn();
    // A caller-supplied home can already register a daemon from an earlier run.
    let registry = serde_json::json!({
        "x": {
            "socket": runtime_dir.join("jcode.sock").display().to_string(),
            "pid": daemon.pid,
        }
    });
    fs::write(home.join("servers.json"), registry.to_string()).expect("registry");
    let error = launch_with_fake_runtime(
        sandbox.path(),
        "exit 1",
        &daemon,
        Some(home),
        Duration::from_secs(5),
    )
    .err()
    .expect("a runtime that exits should fail startup");
    assert_eq!(error.kind, ErrorKind::StartupFailed);
    assert!(
        daemon.is_running(),
        "failed launch stopped a daemon it did not start"
    );
}
