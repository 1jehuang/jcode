use super::*;
use crate::transport::Listener;

#[test]
fn optional_configuration_env_distinguishes_absence_and_values() {
    let _lock = crate::storage::lock_test_env();
    const KEY: &str = "JCODE_TEST_OPTIONAL_RELEASE_CONFIGURATION";
    let previous = jcode_env::var_os(KEY);
    crate::env::remove_var(KEY);
    let absent = optional_env(KEY);
    crate::env::set_var(KEY, "configured");
    let configured = optional_env(KEY);
    crate::env::set_var(KEY, "");
    let empty = optional_env(KEY);
    if let Some(previous) = previous {
        crate::env::set_var(KEY, previous);
    } else {
        crate::env::remove_var(KEY);
    }
    assert_eq!(absent, None);
    assert_eq!(configured.as_deref(), Some("configured"));
    assert_eq!(empty.as_deref(), Some(""));
}

#[cfg(unix)]
#[test]
fn optional_configuration_env_rejects_invalid_unicode() {
    use std::os::unix::ffi::OsStringExt;
    let _lock = crate::storage::lock_test_env();
    const KEY: &str = "JCODE_TEST_OPTIONAL_RELEASE_UNICODE";
    let previous = jcode_env::var_os(KEY);
    crate::env::set_var(KEY, std::ffi::OsString::from_vec(vec![0xff]));
    let invalid = optional_env(KEY);
    if let Some(previous) = previous {
        crate::env::set_var(KEY, previous);
    } else {
        crate::env::remove_var(KEY);
    }
    assert_eq!(invalid, None);
}

#[test]
fn only_file_controlled_debug_clients_need_parent_lifetime_binding() {
    let _lock = crate::storage::lock_test_env();
    let previous = jcode_env::var_os("JCODE_DEBUG_CMD_PATH");
    crate::env::remove_var("JCODE_DEBUG_CMD_PATH");
    assert!(!is_file_controlled_debug_client());

    crate::env::set_var("JCODE_DEBUG_CMD_PATH", "/tmp/jcode-test-debug-command");
    assert!(is_file_controlled_debug_client());

    if let Some(previous) = previous {
        crate::env::set_var("JCODE_DEBUG_CMD_PATH", previous);
    } else {
        crate::env::remove_var("JCODE_DEBUG_CMD_PATH");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn init_and_systemd_are_recognized_as_orphan_adopters() {
    assert!(is_orphan_adopter_name("init\n"));
    assert!(is_orphan_adopter_name("systemd\n"));
    assert!(!is_orphan_adopter_name("bash\n"));
    assert!(!is_orphan_adopter_name("jcode\n"));
}

#[test]
fn auth_doctor_provider_focus_uses_global_provider_when_positional_is_absent() {
    assert_eq!(
        auth_doctor_provider_arg(None, &ProviderChoice::Cerebras),
        Some("cerebras")
    );
    assert_eq!(
        auth_doctor_provider_arg(None, &ProviderChoice::Auto),
        None,
        "auto should keep the default doctor behavior of checking configured providers"
    );
}

#[test]
fn client_initial_model_spec_formats_provider_and_model_for_running_server() {
    assert_eq!(
        client_initial_model_spec(
            &ProviderChoice::Openrouter,
            Some("thinkingmachines/inkling-2-mini"),
            None,
        ),
        Some("openrouter:thinkingmachines/inkling-2-mini".to_string())
    );
    assert_eq!(
        client_initial_model_spec(&ProviderChoice::Auto, Some("gpt-5.4"), None),
        Some("gpt-5.4".to_string())
    );
    assert_eq!(
        client_initial_model_spec(
            &ProviderChoice::Openrouter,
            Some("openrouter:thinkingmachines/inkling-2-mini"),
            None,
        ),
        Some("openrouter:thinkingmachines/inkling-2-mini".to_string())
    );
    assert_eq!(
        client_initial_model_spec(&ProviderChoice::Auto, Some("my-model"), Some("my-profile")),
        Some("my-profile:my-model".to_string())
    );
    assert_eq!(
        client_initial_model_spec(&ProviderChoice::Openrouter, None, None),
        None
    );
}

#[test]
fn auth_doctor_positional_provider_wins_over_global_provider() {
    assert_eq!(
        auth_doctor_provider_arg(Some("openai"), &ProviderChoice::Cerebras),
        Some("openai"),
        "`jcode --provider cerebras auth doctor openai` should diagnose the explicit positional provider"
    );
}

#[test]
fn interactive_startup_skips_bootstrap_credential_detection() {
    assert!(!should_detect_cli_bootstrap_credentials(
        &ProviderChoice::Auto,
        false
    ));
    assert!(!should_detect_cli_bootstrap_credentials(
        &ProviderChoice::Openai,
        true
    ));
    assert!(should_detect_cli_bootstrap_credentials(
        &ProviderChoice::Auto,
        true
    ));
}

struct ReloadTestEnv {
    prev_socket: Option<std::ffi::OsString>,
    prev_runtime: Option<std::ffi::OsString>,
    socket_path: std::path::PathBuf,
}

impl ReloadTestEnv {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        crate::storage::ensure_private_runtime_dir(temp.path()).expect("private runtime dir");
        let socket_path = temp.path().join("jcode.sock");
        let prev_socket = jcode_env::var_os("JCODE_SOCKET");
        let prev_runtime = jcode_env::var_os("JCODE_RUNTIME_DIR");
        crate::server::set_socket_path(socket_path.to_str().expect("utf8 socket path"));
        crate::env::set_var("JCODE_RUNTIME_DIR", temp.path());
        // Keep tempdir alive for the duration of the test helper.
        let _ = temp.keep();
        Self {
            prev_socket,
            prev_runtime,
            socket_path,
        }
    }
}

impl Drop for ReloadTestEnv {
    fn drop(&mut self) {
        crate::server::clear_reload_marker();
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(prev_socket) = &self.prev_socket {
            crate::env::set_var("JCODE_SOCKET", prev_socket);
        } else {
            crate::env::remove_var("JCODE_SOCKET");
        }
        if let Some(prev_runtime) = &self.prev_runtime {
            crate::env::set_var("JCODE_RUNTIME_DIR", prev_runtime);
        } else {
            crate::env::remove_var("JCODE_RUNTIME_DIR");
        }
    }
}

#[test]
fn per_run_replacement_keeps_ownership_after_local_fallback() {
    let _guard = crate::storage::lock_test_env();
    let _owner = jcode_env::EnvVarGuard::capture("JCODE_PER_RUN_SERVER_OWNER_PID");
    let _socket = jcode_env::EnvVarGuard::capture("JCODE_SOCKET");
    let _runtime = jcode_env::EnvVarGuard::remove("JCODE_SERVERLESS_RUNTIME");
    let temp = tempfile::tempdir().unwrap();
    crate::storage::ensure_private_runtime_dir(temp.path()).unwrap();
    let _runtime_dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", temp.path());
    let private = server::use_per_run_socket();
    let replacement = ServerLifetime::Shared.on_socket(&server::socket_path());
    assert_eq!(replacement, ServerLifetime::OwnedBy(std::process::id()));
    assert_eq!(
        ServerLifetime::OwnedBy(123).on_socket(&server::socket_path()),
        replacement
    );
    assert_eq!(
        serve_subcommand_args(replacement)[3],
        std::process::id().to_string()
    );
    // Neither an inherited owner nor a matching basename in another directory
    // may change the lifetime of an ordinary custom or shared daemon.
    for socket in [
        server::default_socket_path(),
        temp.path().join("custom.sock"),
        temp.path()
            .join(std::path::Path::new(&private).file_name().unwrap()),
    ] {
        assert_eq!(
            ServerLifetime::Shared.on_socket(&socket),
            ServerLifetime::Shared
        );
        assert_eq!(
            ServerLifetime::OwnedBy(123).on_socket(&socket),
            ServerLifetime::OwnedBy(123)
        );
    }
}

#[test]
fn serverless_pool_replacements_are_never_owned_by_one_client() {
    let path = std::path::Path::new("/tmp/jcode-sl-abcdef0123456789abcdef0123456789.sock");
    for caller in [ServerLifetime::Shared, ServerLifetime::OwnedBy(42)] {
        assert_eq!(caller.on_socket(path), ServerLifetime::ServerlessPool);
        assert_eq!(
            serve_subcommand_args(caller.on_socket(path)),
            ["serve", "--temporary-server"]
        );
    }
    assert!(daemon_pool::launch_provider(path).is_err());
    assert!(!daemon_pool::is_pool_path(std::path::Path::new(
        "jcode-sl-custom.sock"
    )));
}

/// The shared daemon must keep its plain `serve` argv; an owned server must
/// ask for the temporary lifecycle and name its owner, or the ephemeral server
/// a headless `run` starts would outlive the run (#1748).
#[test]
fn owned_server_argv_requests_the_temporary_lifecycle() {
    assert_eq!(
        serve_subcommand_args(ServerLifetime::Shared),
        vec!["serve".to_string()]
    );
    assert_eq!(
        serve_subcommand_args(ServerLifetime::OwnedBy(4321)),
        vec![
            "serve".to_string(),
            "--temporary-server".to_string(),
            "--owner-pid".to_string(),
            "4321".to_string(),
        ]
    );

    // The argv must parse back into the flags `serve` actually reads.
    let argv = std::iter::once("jcode".to_string())
        .chain(serve_subcommand_args(ServerLifetime::OwnedBy(4321)))
        .collect::<Vec<_>>();
    // As in the other full-CLI parsing tests, clap's debug parser needs a
    // larger stack than the default test thread.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let parsed =
                <Args as clap::Parser>::try_parse_from(argv).expect("parse owned serve argv");
            assert!(matches!(
                parsed.command,
                Some(Command::Serve {
                    temporary_server: true,
                    owner_pid: Some(4321),
                    ..
                })
            ));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(unix)]
#[test]
fn spawn_lock_serializes_shared_server_bootstrap() {
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("jcode.sock");
    let lock_path = spawn_lock_path(&socket_path);

    let first = try_acquire_spawn_lock(&lock_path)
        .expect("acquire first lock")
        .expect("first lock should succeed");
    let second = try_acquire_spawn_lock(&lock_path).expect("acquire second lock");
    assert!(
        second.is_none(),
        "second lock should be held by first guard"
    );

    drop(first);

    let third = try_acquire_spawn_lock(&lock_path)
        .expect("acquire third lock")
        .expect("third lock should succeed after release");
    drop(third);

    assert!(
        !lock_path.exists(),
        "lock file should be cleaned up when the guard drops"
    );
}

#[test]
fn resolve_resume_id_imports_raw_codex_session_ids() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let codex_dir = temp.path().join("external/.codex/sessions/2026/04/16");
    std::fs::create_dir_all(&codex_dir).expect("create codex dir");
    std::fs::write(
            codex_dir.join("rollout.jsonl"),
            concat!(
                "{\"timestamp\":\"2026-04-16T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-cli-resume-test\",\"timestamp\":\"2026-04-16T09:59:00Z\",\"cwd\":\"/tmp/codex-cli-resume\"}}\n",
                "{\"timestamp\":\"2026-04-16T10:00:01Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"Resume this Codex session\"}]}}\n",
                "{\"timestamp\":\"2026-04-16T10:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Imported\"}]}}\n"
            ),
        )
        .expect("write codex transcript");

    let resolved = resolve_resume_id("codex-cli-resume-test").expect("resolve codex id");
    let imported_id = crate::import::imported_codex_session_id("codex-cli-resume-test");
    assert_eq!(resolved, imported_id);

    let session = crate::session::Session::load(&resolved).expect("load imported session");
    assert_eq!(session.messages.len(), 2);

    crate::env::remove_var("JCODE_HOME");
}

#[test]
fn resume_failure_defers_to_server_during_reload_handoff() {
    // Issue #328: when `--resume <id>` cannot be resolved locally but a reload/
    // update/restart handoff is in progress (JCODE_RESUMING set), we must defer
    // to the server instead of exiting with "No session found matching ...".
    let with_resuming = |key: &str| {
        if key == "JCODE_RESUMING" {
            Some(std::ffi::OsString::from("1"))
        } else {
            None
        }
    };
    assert_eq!(
        resume_resolution_failure_action("ses_1780655839703_174710856", with_resuming),
        ResumeResolutionFailureAction::DeferToServer,
    );
}

#[test]
fn resume_failure_exits_when_no_handoff_in_progress() {
    // Without a reload handoff, an unresolved id is a genuine user error and
    // should still surface the actionable "use --resume to list" message + exit.
    let no_env = |_key: &str| Option::<std::ffi::OsString>::None;
    assert_eq!(
        resume_resolution_failure_action("totally-bogus-id", no_env),
        ResumeResolutionFailureAction::Exit,
    );
}

#[tokio::test]
async fn wait_for_existing_reload_server_uses_reloading_server_instead_of_spawning() {
    let _guard = crate::storage::lock_test_env();
    let env = ReloadTestEnv::new();
    crate::server::write_reload_state(
        "reload-test",
        "hash",
        crate::server::ReloadPhase::Starting,
        None,
    );

    let bind_path = env.socket_path.clone();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let bind_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let listener = Listener::bind(&bind_path).expect("bind replacement listener");
        crate::server::write_reload_state(
            "reload-test",
            "hash",
            crate::server::ReloadPhase::SocketReady,
            None,
        );
        let _listener = listener;
        let _ = release_rx.await;
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        wait_for_existing_reload_server("test"),
    )
    .await
    .expect("reload wait should not hang");
    let _ = release_tx.send(());
    bind_task.await.expect("bind task");
    assert!(result);
}

#[tokio::test]
async fn wait_for_existing_reload_server_returns_false_for_failed_reload() {
    let _guard = crate::storage::lock_test_env();
    let _env = ReloadTestEnv::new();
    crate::server::write_reload_state(
        "reload-test",
        "hash",
        crate::server::ReloadPhase::Failed,
        Some("boom".to_string()),
    );

    assert!(!wait_for_existing_reload_server("test").await);
}

#[tokio::test]
async fn wait_for_resuming_server_detects_delayed_listener_without_marker() {
    let _guard = crate::storage::lock_test_env();
    let env = ReloadTestEnv::new();

    let bind_path = env.socket_path.clone();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let bind_task = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let listener = Listener::bind(&bind_path).expect("bind delayed listener");
        let _listener = listener;
        let _ = release_rx.await;
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        wait_for_resuming_server("test", std::time::Duration::from_secs(1)),
    )
    .await
    .expect("resume wait should not hang");
    let _ = release_tx.send(());
    bind_task.await.expect("bind task");
    assert!(
        result,
        "resume wait should detect a delayed server without requiring a reload marker"
    );
}

#[tokio::test]
async fn wait_for_reloading_server_returns_false_when_idle() {
    let _guard = crate::storage::lock_test_env();
    let _env = ReloadTestEnv::new();

    assert!(!wait_for_reloading_server().await);
}

#[tokio::test]
async fn wait_for_reloading_server_returns_false_when_reload_failed() {
    let _guard = crate::storage::lock_test_env();
    let _env = ReloadTestEnv::new();
    crate::server::write_reload_state(
        "reload-test",
        "hash",
        crate::server::ReloadPhase::Failed,
        Some("boom".to_string()),
    );

    assert!(!wait_for_reloading_server().await);
}

#[tokio::test]
async fn wait_for_reloading_server_returns_true_for_live_listener() {
    let _guard = crate::storage::lock_test_env();
    let env = ReloadTestEnv::new();
    let _listener = Listener::bind(&env.socket_path).expect("bind listener");

    assert!(wait_for_reloading_server().await);
}

#[tokio::test]
async fn server_is_running_at_treats_live_listener_as_running_without_pong() {
    let temp = tempfile::tempdir().expect("tempdir");
    let socket_path = temp.path().join("jcode.sock");

    let _listener = Listener::bind(&socket_path).expect("bind listener");

    assert!(
        server_is_running_at(&socket_path).await,
        "a live listener should prevent duplicate server spawns even if ping is slow or absent"
    );
}

#[cfg(unix)]
#[test]
fn spawn_lock_creates_missing_runtime_directory() {
    let root = tempfile::tempdir().expect("tempdir");
    let path = root.path().join("missing/nested/jcode.sock.spawning");
    assert!(!path.parent().unwrap().exists());

    let guard = try_acquire_spawn_lock(&path)
        .expect("create runtime directory and acquire lock")
        .expect("first lock should succeed");
    assert!(path.is_file());
    assert!(try_acquire_spawn_lock(&path).unwrap().is_none());

    drop(guard);
    assert!(!path.exists());
    assert!(path.parent().unwrap().is_dir());
}

#[cfg(unix)]
#[test]
fn spawn_lock_fails_closed_on_symlink_runtime_directory() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = crate::storage::lock_test_env();
    let root = tempfile::tempdir().expect("tempdir");
    let real = root.path().join("real-runtime");
    std::fs::create_dir(&real).expect("create real dir");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755))
        .expect("set permissive mode");
    let link = root.path().join("symlink-runtime");
    std::os::unix::fs::symlink(&real, &link).expect("create symlink");

    {
        let _runtime_dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &link);
        let lock_path = link.join("jcode.sock.spawning");
        assert!(
            try_acquire_spawn_lock(&lock_path).is_err(),
            "spawn lock must fail closed when runtime dir is a symlink"
        );
        assert!(
            !real.join("jcode.sock.spawning").exists(),
            "spawn lock must not write through a symlinked runtime dir"
        );
        assert_eq!(
            std::fs::symlink_metadata(&real)
                .expect("real metadata")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "symlink target permissions must not be mutated"
        );
    }

    // Existing group/world-writable explicit JCODE_RUNTIME_DIR (0775) is refused
    // without mutating its mode.
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o775)).expect("set 0775");
    {
        let _runtime_dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &real);
        let lock_path = real.join("jcode.sock.spawning");
        assert!(
            try_acquire_spawn_lock(&lock_path).is_err(),
            "spawn lock must refuse group-writable explicit runtime dir without silent chmod"
        );
        assert_eq!(
            std::fs::symlink_metadata(&real)
                .expect("real metadata after refusal")
                .permissions()
                .mode()
                & 0o777,
            0o775,
            "group-writable explicit runtime dir must not be silently chmodded"
        );
    }

    // Existing group/other-accessible explicit JCODE_RUNTIME_DIR (0755) is also
    // refused without mutating its mode.
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).expect("set 0755");
    {
        let _runtime_dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &real);
        let lock_path = real.join("jcode.sock.spawning");
        assert!(
            try_acquire_spawn_lock(&lock_path).is_err(),
            "spawn lock must refuse 0755 explicit runtime dir without silent chmod"
        );
        assert_eq!(
            std::fs::symlink_metadata(&real)
                .expect("real metadata after 0755 refusal")
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "owned 0755 explicit runtime dir must not be silently chmodded"
        );
    }

    // Valid owned 0700 explicit runtime dir succeeds, while a symlinked subdir
    // inside it fails closed.
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).expect("set 0700");
    {
        let _runtime_dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &real);
        let lock_path = real.join("jcode.sock.spawning");
        let guard = try_acquire_spawn_lock(&lock_path)
            .expect("owned 0700 explicit runtime dir should succeed")
            .expect("first lock should succeed");
        drop(guard);

        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).expect("create outside");
        let sub_link = real.join("sub-link");
        std::os::unix::fs::symlink(&outside, &sub_link).expect("symlink subdir");
        assert!(
            try_acquire_spawn_lock(&sub_link.join("named.sock.spawning")).is_err(),
            "spawn lock must fail closed on symlinked subdirectory under runtime dir"
        );
    }
}

#[test]
fn provider_profile_transport_follows_profile_type() {
    // Issue #1560: --provider-profile forced OpenAI-compatible for every profile.
    let config: crate::config::Config = toml::from_str(
        r#"
[providers.fcc-anthropic]
type = "anthropic-compatible"
base_url = "http://127.0.0.1:8082/v1"
auth = "none"

[providers.local-openai]
type = "openai-compatible"
base_url = "http://127.0.0.1:8000/v1"
auth = "none"
"#,
    )
    .expect("valid config");

    assert!(matches!(
        provider_choice_for_named_profile_in("fcc-anthropic", &config),
        ProviderChoice::Auto
    ));
    assert!(matches!(
        provider_choice_for_named_profile_in("local-openai", &config),
        ProviderChoice::OpenaiCompatible
    ));
    assert!(matches!(
        provider_choice_for_named_profile_in("missing", &config),
        ProviderChoice::OpenaiCompatible
    ));
}

#[test]
fn no_serverless_overrides_serverless_default() {
    // Default on, no flags: opt in.
    assert!(should_default_to_serverless(
        false,
        false,
        false,
        false,
        || true
    ));
    // Default on but --no-serverless: stay local, and never consult the default.
    assert!(!should_default_to_serverless(
        false,
        true,
        false,
        false,
        || { panic!("default must not be consulted when --no-serverless is set") }
    ));
    // Default off: stay local.
    assert!(!should_default_to_serverless(
        false,
        false,
        false,
        false,
        || false
    ));
    // Subcommands and explicit sockets are never redirected.
    assert!(!should_default_to_serverless(
        false,
        false,
        true,
        false,
        || true
    ));
    assert!(!should_default_to_serverless(
        false,
        false,
        false,
        true,
        || true
    ));
}

#[tokio::test]
async fn serverless_terminal_bootstrap_keeps_the_reactor_and_propagates_failure() {
    let caller = std::thread::current().id();
    for pooled in [false, true] {
        let error = server_lifecycle::terminal_startup(pooled, async move {
            let isolated = pooled
                && cfg!(all(
                    target_os = "linux",
                    target_env = "gnu",
                    not(feature = "jemalloc")
                ));
            assert_eq!(std::thread::current().id() != caller, isolated);
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            anyhow::bail!("bootstrap failed")
        })
        .await
        .unwrap_err();
        assert_eq!(error.to_string(), "bootstrap failed");
    }
}

#[tokio::test]
async fn aborting_serverless_terminal_bootstrap_drops_the_exchange() {
    let (started, ready) = tokio::sync::oneshot::channel();
    let (guard, dropped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(server_lifecycle::terminal_startup(true, async move {
        started.send(()).unwrap();
        std::future::pending::<()>().await;
        guard.send(()).unwrap();
        Ok(())
    }));
    let limit = std::time::Duration::from_secs(5);
    tokio::time::timeout(limit, ready).await.unwrap().unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(tokio::time::timeout(limit, dropped).await.unwrap().is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn serverless_api_startup_waits_for_owned_daemon() {
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let completed = ready.clone();
    await_serverless_startup(async move {
        tokio::task::yield_now().await;
        completed.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    })
    .await
    .unwrap();
    assert!(ready.load(std::sync::atomic::Ordering::SeqCst));
}

#[cfg(unix)]
#[tokio::test]
async fn serverless_api_startup_propagates_exchange_and_spawn_errors() {
    for message in ["grant exchange failed", "owned daemon startup failed"] {
        let error = await_serverless_startup(async { anyhow::bail!(message) })
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn serverless_api_requires_existing_daemon_instead_of_local_fallback() {
    for ready in [true, false] {
        let result = prepare_api_daemon(true, async { ready }, async {
            panic!("serverless API must never start a local provider")
        })
        .await;
        assert_eq!(result.is_ok(), ready);
        if let Err(error) = result {
            assert!(
                error
                    .to_string()
                    .contains("refusing to start a local daemon")
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn local_api_still_starts_its_daemon() {
    let error = prepare_api_daemon(
        false,
        async { panic!("local startup uses the normal daemon spawner") },
        async { anyhow::bail!("local spawn called") },
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "local spawn called");
}

#[cfg(unix)]
#[inline(never)]
fn parse_serverless_mobile_guard(argv: &[&str]) -> Result<(bool, bool, bool), clap::Error> {
    let argv: Vec<String> = argv.iter().map(|value| value.to_string()).collect();
    std::thread::Builder::new()
        .name("parse-mobile-guard-cli".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let args = <Args as clap::Parser>::try_parse_from(argv)?;
            match args.command {
                Some(Command::ApiBridge {
                    stdio,
                    require_serverless_context,
                    ..
                }) => Ok((args.serverless, stdio, require_serverless_context)),
                other => panic!("expected API bridge, got {other:?}"),
            }
        })
        .unwrap()
        .join()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn serverless_mobile_guard_accepts_exact_production_launcher() {
    for command in ["api", "api-bridge"] {
        let parsed = parse_serverless_mobile_guard(&[
            "jcode",
            "--no-update",
            "--serverless",
            command,
            "--stdio",
            "--require-serverless-context",
        ])
        .unwrap();
        assert_eq!(parsed, (true, true, true));
        validate_serverless_context_guard(parsed.2, parsed.0).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn serverless_mobile_guard_rejects_local_api_launch() {
    let (serverless, _, required) =
        parse_serverless_mobile_guard(&["jcode", "api", "--stdio", "--require-serverless-context"])
            .unwrap();
    let error = validate_serverless_context_guard(required, serverless).unwrap_err();
    assert!(error.to_string().contains("--serverless"));
    assert!(validate_serverless_context_guard(false, false).is_ok());
}

#[cfg(unix)]
#[test]
fn serverless_mobile_guard_is_discoverable_without_starting_runtime() {
    let help =
        parse_serverless_mobile_guard(&["jcode", "--no-update", "--serverless", "api", "--help"])
            .unwrap_err();
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    assert!(help.to_string().contains("--require-serverless-context"));
}
