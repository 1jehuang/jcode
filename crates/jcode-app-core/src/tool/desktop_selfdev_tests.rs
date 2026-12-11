use super::*;

fn input(action: &str) -> Input {
    serde_json::from_value(json!({"action":action})).unwrap()
}

fn context(working_dir: Option<PathBuf>) -> ToolContext {
    ToolContext {
        session_id: "desktop-test".into(),
        message_id: "test".into(),
        tool_call_id: "test".into(),
        working_dir,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: super::super::ToolExecutionMode::AgentTurn,
    }
}

fn checkout() -> tempfile::TempDir {
    let root = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    std::fs::create_dir_all(root.path().join("crates/jcode-desktop-ui/src")).unwrap();
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname='jcode-desktop'\nversion='0.1.0'\n",
    )
    .unwrap();
    root
}

#[tokio::test]
async fn every_action_rejects_non_desktop_and_absent_context() {
    let root = tempfile::tempdir().unwrap();
    for action in [
        "status",
        "build",
        "reload",
        "build-reload",
        "test",
        "screenshot",
        "inspect",
    ] {
        for cwd in [None, Some(root.path().to_path_buf())] {
            let error = DesktopSelfDevTool::new()
                .execute(json!({"action":action}), context(cwd))
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("only inside a Jcode Desktop"),
                "{action}: {error}"
            );
        }
    }
}

#[test]
fn builds_both_desktop_packages_with_matching_profile() {
    for (profile, suffix) in [
        ("debug", vec![]),
        ("release", vec!["--release"]),
        ("selfdev", vec!["--profile", "selfdev"]),
    ] {
        let spec = command_spec(Path::new("/desktop"), &input("build"), profile, None).unwrap();
        assert_eq!(spec.program, "cargo");
        let mut expected = vec!["build", "-p", "jcode-desktop", "-p", "jcode-desktop-ui"];
        expected.extend(suffix);
        assert_eq!(spec.args, expected);
        assert!(!spec.args.iter().any(|a| a == "jcode" || a == "self-dev"));
    }
}

#[test]
fn schema_advertises_only_one_desktop_rebuild_and_reload_action() {
    let schema = DesktopSelfDevTool::new().parameters_schema();
    let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
    assert!(actions.contains(&json!("reload")));
    assert!(!actions.contains(&json!("build-reload")));
    assert!(
        schema["properties"]["action"]["description"]
            .as_str()
            .unwrap()
            .contains("reload rebuilds/reloads Desktop")
    );
    assert_eq!(input("build-reload").action, "build-reload");
}

#[test]
fn reload_actions_never_route_to_cli_or_subprocess() {
    for action in ["reload", "build-reload"] {
        assert!(command_spec(Path::new("/desktop"), &input(action), "debug", None).is_err());
    }
}

#[test]
fn test_and_inspection_commands_are_scoped_and_read_only() {
    let root = Path::new("/desktop");
    let default = command_spec(root, &input("test"), "debug", None).unwrap();
    assert_eq!(default.program, "cargo");
    assert_eq!(default.args, ["test"]);
    let mut custom = input("test");
    custom.command = Some("cargo test -p jcode-desktop-ui".into());
    let spec = command_spec(root, &custom, "debug", None).unwrap();
    assert_eq!(spec.program, "bash");
    assert_eq!(spec.args, ["-c", "cargo test -p jcode-desktop-ui"]);
    let inspect = command_spec(root, &input("inspect"), "debug", Some(42)).unwrap();
    assert_eq!(
        inspect.args,
        ["scripts/preview-state.py", "--list", "--pid", "42"]
    );
    assert!(command_spec(root, &input("inspect"), "debug", None).is_err());
}

#[test]
fn screenshot_uses_private_script_with_fresh_build_and_target_output() {
    let root = checkout();
    let spec = command_spec(root.path(), &input("screenshot"), "release", None).unwrap();
    assert_eq!(spec.program, "python3");
    assert_eq!(
        spec.args,
        vec![
            "scripts/screenshot.py".to_string(),
            root.path()
                .join("target/desktop-selfdev.png")
                .display()
                .to_string()
        ]
    );
    assert!(!spec.args.contains(&"--no-build".into()));
    for path in ["/escape.png", "../escape.png", "x/../../escape.png", ""] {
        let mut params = input("screenshot");
        params.output = Some(path.into());
        assert!(command_spec(root.path(), &params, "debug", None).is_err());
    }
}

#[cfg(unix)]
#[test]
fn screenshot_rejects_symlink_destination() {
    let root = checkout();
    std::os::unix::fs::symlink(root.path(), root.path().join("target")).unwrap();
    assert!(command_spec(root.path(), &input("screenshot"), "debug", None).is_err());
}

#[test]
fn ambiguous_instances_and_foreign_executables_are_rejected() {
    let error = choose_instance(vec![
        ("main", "main.sock".into()),
        ("single-panel", "single.sock".into()),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("main, single-panel"), "{error}");
    assert_eq!(choose_instance(vec![]).unwrap(), None);
    assert_eq!(
        choose_instance(vec![("main", "main.sock".into())]).unwrap(),
        Some("main.sock".into())
    );
    assert!(select_instance(Some("../../arbitrary")).is_err());
    assert!(select_instance(Some("single-panel-123")).is_err());
    // The shared single-panel host is reachable by its fixed socket name.
    assert_eq!(
        instance_socket_name("single-panel"),
        "jcode-desktop-single-panel.sock"
    );
    assert_eq!(instance_socket_name("main"), "jcode-desktop.sock");
    assert_eq!(
        instance_socket_name("no-sidebar"),
        "jcode-desktop-no-sidebar.sock"
    );
    let root = Path::new("/desktop");
    assert_eq!(
        host_profile(root, Path::new("/desktop/target/release/jcode-desktop")).unwrap(),
        "release"
    );
    for exe in [
        "/other/target/debug/jcode-desktop",
        "/desktop/target/debug/jcode",
        "/desktop/target/debug/deps/jcode-desktop",
        "/desktop/target/../jcode-desktop",
    ] {
        assert!(host_profile(root, Path::new(exe)).is_err(), "{exe}");
    }
}

#[tokio::test]
async fn custom_test_executes_from_detected_repo_root() {
    let root = checkout();
    let output = DesktopSelfDevTool::new()
        .execute(
            json!({"action":"test", "command":"pwd", "timeout_seconds":5}),
            context(Some(root.path().join("crates/jcode-desktop-ui/src"))),
        )
        .await
        .unwrap();
    let data: Value = serde_json::from_str(&output.output).unwrap();
    assert_eq!(data["success"], true);
    assert_eq!(
        data["stdout"].as_str().unwrap().trim(),
        root.path().canonicalize().unwrap().to_str().unwrap()
    );
}

#[test]
fn command_status_keeps_overlay_and_removes_workspace_wrapper() {
    let _guard = crate::storage::lock_test_env();
    let root = checkout();
    let mut params = input("test");
    params.command = Some(
        "printf '%s|%s' \"${JCODE_DESKTOP_OVERLAY_FIXTURE:-}\" \"${RUSTC_WORKSPACE_WRAPPER-unset}\""
            .into(),
    );
    let spec = command_spec(root.path(), &params, "debug", None).unwrap();
    let previous = ["JCODE_DESKTOP_OVERLAY_FIXTURE", "RUSTC_WORKSPACE_WRAPPER"]
        .map(|key| (key, jcode_env::var_os(key)));
    crate::env::set_var("JCODE_DESKTOP_OVERLAY_FIXTURE", "overlay-value");
    crate::env::set_var("RUSTC_WORKSPACE_WRAPPER", "fixture-wrapper");
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run_command_status(root.path(), spec, 5));
    for (key, previous) in previous {
        match previous {
            Some(value) => crate::env::set_var(key, value),
            None => crate::env::remove_var(key),
        }
    }
    let (success, output) = result.unwrap();
    assert!(success);
    let data: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(data["stdout"], "overlay-value|unset");
}

#[tokio::test]
async fn invalid_timeout_and_action_fail_before_execution() {
    let root = checkout();
    for value in [
        json!({"action":"test", "timeout_seconds":0}),
        json!({"action":"test", "timeout_seconds":601}),
        json!({"action":"bogus"}),
        json!({"action":"build", "command":"echo should-not-run"}),
    ] {
        assert!(
            DesktopSelfDevTool::new()
                .execute(value, context(Some(root.path().to_path_buf())))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn command_timeout_is_bounded_and_failures_are_reported() {
    let root = checkout();
    let mut params = input("test");
    params.command = Some("printf failure >&2; exit 7".into());
    let spec = command_spec(root.path(), &params, "debug", None).unwrap();
    let output = run_command(root.path(), spec, 5).await.unwrap();
    let data: Value = serde_json::from_str(&output.output).unwrap();
    assert_eq!(data["success"], false);
    assert_eq!(data["exit_code"], 7);
    assert_eq!(data["stderr"], "failure");
    params.command = Some("sleep 30".into());
    let spec = command_spec(root.path(), &params, "debug", None).unwrap();
    let start = std::time::Instant::now();
    assert!(
        run_command(root.path(), spec, 1)
            .await
            .unwrap_err()
            .to_string()
            .contains("timed out")
    );
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn process_output_is_bounded() {
    let data = vec![b'x'; OUTPUT_LIMIT * 2];
    let output = bounded_output(data.as_slice()).await.unwrap();
    assert!(output.len() < OUTPUT_LIMIT + 100);
    assert!(output.ends_with("[output truncated after 64 KiB]"));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn reload_sends_c_and_requires_completion_acknowledgement() {
    use tokio::io::AsyncWriteExt;
    let root = checkout();
    for (reply, expected_ok) in [
        (&b"ok\n"[..], true),
        (&b"err:build failed\n"[..], false),
        (&b"bad\n"[..], false),
    ] {
        let (client, mut server) = tokio::net::UnixStream::pair().unwrap();
        let mut host = Host {
            path: "test.sock".into(),
            pid: 1,
            profile: "debug".into(),
            stream: client,
        };
        let receiver = tokio::spawn(async move {
            let mut request = [0];
            server.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"C");
            server.write_all(reply).await.unwrap();
        });
        let result = host.reload(root.path(), 5).await;
        assert_eq!(result.is_ok(), expected_ok);
        if expected_ok {
            assert_eq!(result.unwrap(), true);
        }
        receiver.await.unwrap();
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn unsafe_sockets_are_rejected_before_connecting() {
    use std::os::unix::fs::PermissionsExt;
    let root = checkout();
    let path = root.path().join("host.sock");
    std::fs::write(&path, "not a socket").unwrap();
    assert!(connect_host(root.path(), &path).await.is_err());
    std::fs::remove_file(&path).unwrap();
    let _listener = tokio::net::UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(connect_host(root.path(), &path).await.is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Even a private socket is insufficient: this test process is not the Desktop host.
    assert!(connect_host(root.path(), &path).await.is_err());
}

#[tokio::test]
async fn screenshot_execution_never_discovers_live_instances() {
    let root = checkout();
    std::fs::create_dir(root.path().join("scripts")).unwrap();
    std::fs::write(
        root.path().join("scripts/screenshot.py"),
        "import json,sys\nprint(json.dumps(sys.argv[1:]))\n",
    )
    .unwrap();
    // An invalid instance would fail discovery. Offline screenshot must not consult it.
    let output = DesktopSelfDevTool::new()
        .execute(
            json!({"action":"screenshot", "instance":"not-a-live-instance", "timeout_seconds":5}),
            context(Some(root.path().to_path_buf())),
        )
        .await
        .unwrap();
    let data: Value = serde_json::from_str(&output.output).unwrap();
    assert_eq!(data["success"], true);
    let argv: Vec<String> = serde_json::from_str(data["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(
        argv,
        [root
            .path()
            .join("target/desktop-selfdev.png")
            .display()
            .to_string()]
    );
}

#[test]
fn screenshot_forwards_only_fixture_flags() {
    let root = checkout();
    let mut params = input("screenshot");
    params.screenshot_args = Some(vec!["--accounts".into(), "--release-status=newer".into()]);
    let spec = command_spec(root.path(), &params, "debug", None).unwrap();
    assert_eq!(&spec.args[2..], ["--accounts", "--release-status=newer"]);
    params.screenshot_args = Some(vec!["--fixture=value=tail".into()]);
    assert_eq!(screenshot_flags(&params).unwrap(), ["--fixture=value=tail"]);
    params.screenshot_args = Some(Vec::new());
    assert!(screenshot_flags(&params).unwrap().is_empty());
    for bad in [
        "rm",
        "--binary=/bin/sh",
        "--x;y",
        "-a",
        "",
        "--",
        "--=x",
        "--binary",
        "--é",
    ] {
        params.screenshot_args = Some(vec![bad.into()]);
        assert!(
            command_spec(root.path(), &params, "debug", None).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn release_slug_is_filename_safe() {
    assert_eq!(release_slug("Sidebar: pill rows!"), "sidebar-pill-rows");
    assert_eq!(release_slug("../.."), "ui-change");
}

#[tokio::test]
async fn before_after_requires_baseline_under_target() {
    let root = checkout();
    for before in [
        None,
        Some("../secret.png"),
        Some("/etc/passwd"),
        Some("missing.png"),
    ] {
        let mut params = json!({"action":"before-after"});
        if let Some(before) = before {
            params["before"] = json!(before);
        }
        let error = DesktopSelfDevTool::new()
            .execute(params, context(Some(root.path().to_path_buf())))
            .await
            .unwrap_err();
        assert!(!error.to_string().is_empty());
    }
}

#[tokio::test]
async fn before_after_composes_into_release_attachment() {
    let root = checkout();
    let target = root.path().join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("b.png"), "b").unwrap();
    std::fs::write(target.join("a.png"), "a").unwrap();
    std::fs::create_dir_all(root.path().join("scripts")).unwrap();
    // Fake composer records its arguments and writes the output file.
    std::fs::write(
        root.path().join("scripts/compose_before_after.py"),
        "import sys,pathlib\nargs=sys.argv[1:]\np=pathlib.Path(args[args.index('--output')+1])\np.write_text(' '.join(args))\n",
    )
    .unwrap();
    let out = DesktopSelfDevTool::new()
        .execute(
            json!({"action":"before-after","before":"b.png","after":"a.png","title":"New Sidebar","attach_to_release":true,"auto_crop":true}),
            context(Some(root.path().to_path_buf())),
        )
        .await
        .unwrap();
    let png = root
        .path()
        .join("changelog/discord/desktop-new-sidebar.png");
    let recorded = std::fs::read_to_string(&png).unwrap();
    assert!(recorded.contains("--auto-crop") && recorded.contains("New Sidebar"));
    assert!(out.output.contains("desktop-new-sidebar.png"));
}
