use super::*;

#[test]
fn novita_login_saves_private_key_and_rejects_empty_replacement() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_key = jcode_env::var_os("NOVITA_API_KEY");
    crate::env::set_var("JCODE_HOME", temp.path());
    let profile = crate::provider_catalog::NOVITA_PROFILE;
    login_openai_compatible_flow(
        &profile,
        &LoginOptions {
            openai_compatible_api_key: Some(" novita_test_key ".into()),
            ..LoginOptions::default()
        },
    )
    .unwrap();
    let path = crate::storage::app_config_dir()
        .unwrap()
        .join(profile.env_file);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("NOVITA_API_KEY=novita_test_key"));
    // File only (#1386): the key must not be copied into the process env.
    assert_eq!(jcode_env::var_os("NOVITA_API_KEY"), prev_key);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let err = login_openai_compatible_flow(
        &profile,
        &LoginOptions {
            openai_compatible_api_key: Some("  ".into()),
            ..LoginOptions::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("No API key provided"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
    set_or_clear_env("NOVITA_API_KEY", prev_key);
    set_or_clear_env("JCODE_HOME", prev_home);
}

fn set_or_clear_env(key: &str, value: Option<std::ffi::OsString>) {
    if let Some(value) = value {
        crate::env::set_var(key, value);
    } else {
        crate::env::remove_var(key);
    }
}

#[test]
fn scriptable_resume_command_matches_input_kind() {
    assert_eq!(
        scriptable_resume_command("openai", "callback_url", None),
        "jcode login --provider openai --callback-url '<url-or-query>'"
    );
    assert_eq!(
        scriptable_resume_command("gemini", "auth_code", None),
        "jcode login --provider gemini --auth-code '<code>'"
    );
    assert_eq!(
        scriptable_resume_command("copilot", "complete", None),
        "jcode login --provider copilot --complete"
    );
    assert_eq!(
        scriptable_resume_command("muse-subscription", "complete", None),
        "jcode login --provider muse-subscription --complete"
    );
}

#[test]
fn load_pending_login_removes_expired_record() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let path = pending_login_path("openai", None).expect("pending path");
    let record = PendingScriptableLoginRecord {
        expires_at_ms: current_time_ms() - 1,
        login: PendingScriptableLogin::Openai {
            account_label: "default".to_string(),
            verifier: "verifier".to_string(),
            state: "state".to_string(),
            redirect_uri: "http://localhost:1455/auth/callback".to_string(),
        },
    };
    crate::storage::write_json_secret(&path, &record).expect("write pending login");

    let err = load_pending_login(&path, "openai").expect_err("expected expired state");
    assert!(err.to_string().contains("expired"));
    assert!(!path.exists(), "expired pending login should be removed");

    set_or_clear_env("JCODE_HOME", prev_home);
}

#[test]
fn load_pending_login_accepts_legacy_format() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let path = pending_login_path("gemini", None).expect("pending path");
    let legacy = PendingScriptableLogin::Gemini {
        verifier: "verifier".to_string(),
        redirect_uri: auth::gemini::GEMINI_MANUAL_REDIRECT_URI.to_string(),
    };
    crate::storage::write_json_secret(&path, &legacy).expect("write legacy pending login");

    let loaded = load_pending_login(&path, "gemini").expect("load legacy pending login");
    match loaded {
        PendingScriptableLogin::Gemini {
            verifier,
            redirect_uri,
        } => {
            assert_eq!(verifier, "verifier");
            assert_eq!(redirect_uri, auth::gemini::GEMINI_MANUAL_REDIRECT_URI);
        }
        other => panic!("unexpected login variant: {:?}", other),
    }

    set_or_clear_env("JCODE_HOME", prev_home);
}

#[test]
fn uses_scriptable_flow_detects_dash_input_without_consuming_stdin() {
    let options = LoginOptions {
        callback_url: Some("-".to_string()),
        ..LoginOptions::default()
    };
    assert!(
        options
            .uses_scriptable_flow()
            .expect("uses scriptable flow")
    );
    assert!(options.has_provided_input());
}

#[test]
fn auto_scriptable_flow_reason_prefers_non_interactive_for_oauth_provider() {
    let provider =
        crate::provider_catalog::resolve_login_provider("openai").expect("resolve openai provider");
    let reason = auto_scriptable_flow_reason(provider, &LoginOptions::default(), false);
    assert_eq!(reason, Some("non_interactive_terminal"));
}

#[test]
fn auto_scriptable_flow_reason_uses_no_browser_reason_when_requested() {
    let provider =
        crate::provider_catalog::resolve_login_provider("claude").expect("resolve claude provider");
    let reason = auto_scriptable_flow_reason(
        provider,
        &LoginOptions {
            no_browser: true,
            ..LoginOptions::default()
        },
        true,
    );
    assert_eq!(reason, Some("no_browser_requested"));
}

#[test]
fn auto_scriptable_flow_reason_skips_api_key_only_provider() {
    let provider = crate::provider_catalog::resolve_login_provider("openrouter")
        .expect("resolve openrouter provider");
    let reason = auto_scriptable_flow_reason(provider, &LoginOptions::default(), false);
    assert_eq!(reason, None);
}

#[test]
fn auto_scriptable_flow_reason_skips_when_scriptable_input_already_explicit() {
    let provider =
        crate::provider_catalog::resolve_login_provider("openai").expect("resolve openai provider");
    let reason = auto_scriptable_flow_reason(
        provider,
        &LoginOptions {
            print_auth_url: true,
            ..LoginOptions::default()
        },
        false,
    );
    assert_eq!(reason, None);
}

#[test]
fn scoped_pending_paths_validate_ids_and_preserve_legacy_layout() {
    let dir = Path::new("pending-login");
    assert_eq!(
        pending_login_path_in(dir, "openai", None).unwrap(),
        dir.join("openai.json")
    );
    assert_eq!(
        pending_login_path_in(dir, "openai", Some("flow_A-1")).unwrap(),
        dir.join("flows/flow_A-1/openai.json")
    );
    assert_eq!(
        pending_login_path_in(dir, "muse-subscription", None).unwrap(),
        dir.join("muse-subscription.json")
    );
    for id in [
        "",
        "..",
        "../victim",
        "a/b",
        "a\\b",
        "a.json",
        "a b",
        "é",
        "x\0y",
    ] {
        assert!(pending_login_path_in(dir, "openai", Some(id)).is_err());
    }
    assert!(pending_login_path_in(dir, "../credentials", Some("safe")).is_err());
    assert!(pending_login_path_in(dir, "openai", Some(&"a".repeat(65))).is_err());
    assert!(pending_login_path_in(dir, "openai", Some(&"a".repeat(64))).is_ok());
    for (provider, kind) in [
        ("openai", "callback_url"),
        ("gemini", "auth_code"),
        ("copilot", "complete"),
        ("muse-subscription", "complete"),
        ("claude", "auth_code_or_callback_url"),
    ] {
        let command = scriptable_resume_command(provider, kind, Some("flow_A-1"));
        assert!(command.contains(&format!("--provider {provider} --flow-id flow_A-1 ")));
    }
}

struct ScopedLoginTestHome(Option<std::ffi::OsString>);

impl ScopedLoginTestHome {
    fn new(path: &Path) -> Self {
        let previous = jcode_env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", path);
        Self(previous)
    }
}

impl Drop for ScopedLoginTestHome {
    fn drop(&mut self) {
        set_or_clear_env("JCODE_HOME", self.0.take());
    }
}

#[tokio::test]
async fn scoped_concurrent_begin_completion_and_cancel_are_isolated() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = ScopedLoginTestHome::new(temp.path());
    let provider = crate::provider_catalog::resolve_login_provider("openai").unwrap();
    let options_a = LoginOptions {
        flow_id: Some("flow-a".into()),
        print_auth_url: true,
        json: true,
        no_browser: true,
        ..Default::default()
    };
    let options_b = LoginOptions {
        flow_id: Some("flow-b".into()),
        ..options_a.clone()
    };
    let (a, b) = tokio::join!(
        start_scriptable_login(provider, None, &options_a),
        start_scriptable_login(provider, None, &options_b),
    );
    assert_eq!(a.unwrap(), LoginFlowOutcome::Deferred);
    assert_eq!(b.unwrap(), LoginFlowOutcome::Deferred);
    let path_a = pending_login_path("openai", Some("flow-a")).unwrap();
    let path_b = pending_login_path("openai", Some("flow-b")).unwrap();
    assert_ne!(path_a, path_b);
    let record_a: PendingScriptableLoginRecord =
        serde_json::from_str(&std::fs::read_to_string(&path_a).unwrap()).unwrap();
    let record_b: PendingScriptableLoginRecord =
        serde_json::from_str(&std::fs::read_to_string(&path_b).unwrap()).unwrap();
    match (&record_a.login, &record_b.login) {
        (
            PendingScriptableLogin::Openai {
                verifier: a,
                state: sa,
                ..
            },
            PendingScriptableLogin::Openai {
                verifier: b,
                state: sb,
                ..
            },
        ) => {
            assert_ne!(a, b);
            assert_ne!(sa, sb);
        }
        _ => panic!("expected OpenAI records"),
    }
    assert!(!pending_login_path("openai", None).unwrap().exists());
    // Auth-code rejection happens only after loading the selected flow, before any HTTP call.
    let error = complete_scriptable_openai_login(
        "openai",
        &options_a,
        ProvidedAuthInput::AuthCode("unused".into()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("requires --callback-url"));
    let missing = LoginOptions {
        flow_id: Some("missing".into()),
        ..options_a.clone()
    };
    let error = complete_scriptable_openai_login(
        "openai",
        &missing,
        ProvidedAuthInput::AuthCode("unused".into()),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("No pending"));
    let legacy = pending_login_path("openai", None).unwrap();
    let other_provider = pending_login_path("claude", Some("flow-a")).unwrap();
    let credentials = temp.path().join("openai-auth.json");
    for path in [&legacy, &other_provider, &credentials] {
        std::fs::write(path, "preserve me").unwrap();
    }
    let before_b = std::fs::read(&path_b).unwrap();
    let cancel = LoginOptions {
        flow_id: Some("flow-a".into()),
        cancel: true,
        json: true,
        ..Default::default()
    };
    run_login_provider(provider, None, cancel.clone())
        .await
        .unwrap();
    run_login_provider(provider, None, cancel).await.unwrap();
    assert!(!path_a.exists());
    assert_eq!(std::fs::read(&path_b).unwrap(), before_b);
    for path in [&legacy, &other_provider, &credentials] {
        assert_eq!(std::fs::read_to_string(path).unwrap(), "preserve me");
    }
}

#[tokio::test]
async fn scoped_cancel_requires_explicit_provider_and_flow() {
    let options = LoginOptions {
        cancel: true,
        flow_id: Some("safe".into()),
        ..Default::default()
    };
    let error = run_login(&ProviderChoice::Auto, None, options)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("explicit provider"));
    let options = LoginOptions {
        cancel: true,
        ..Default::default()
    };
    let error = run_login(&ProviderChoice::Openai, None, options)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("requires --flow-id"));
}

fn scoped_test_record() -> PendingScriptableLoginRecord {
    PendingScriptableLoginRecord {
        expires_at_ms: current_time_ms() + 60_000,
        login: PendingScriptableLogin::Gemini {
            verifier: "test-verifier".into(),
            redirect_uri: "https://example.invalid/callback".into(),
        },
    }
}

#[test]
fn scoped_cancel_before_begin_fences_late_writes_and_expires() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = pending_login_path_in(temp.path(), "gemini", Some("cancelled-first")).unwrap();
    cancel_scoped_pending_login(&path).unwrap();
    cancel_scoped_pending_login(&path).unwrap();
    let error = persist_pending_login(&path, &scoped_test_record(), true).unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert!(!path.exists());
    let marker = path.with_extension("cancelled");
    let expires: i64 = serde_json::from_str(&std::fs::read_to_string(&marker).unwrap()).unwrap();
    assert!(expires > current_time_ms());
    assert!(expires <= current_time_ms() + 30 * 60 * 1000);
    crate::storage::write_json_secret(&marker, &(current_time_ms() - 1)).unwrap();
    persist_pending_login(&path, &scoped_test_record(), true).unwrap();
    assert!(path.exists());
    assert!(!marker.exists());
}

#[test]
fn scoped_concurrent_begin_and_cancel_never_resurrect_pending_state() {
    let temp = tempfile::TempDir::new().unwrap();
    for attempt in 0..32 {
        let path =
            pending_login_path_in(temp.path(), "gemini", Some(&format!("race-{attempt}"))).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let begin = scope.spawn(|| {
                barrier.wait();
                persist_pending_login(&path, &scoped_test_record(), true)
            });
            let cancel = scope.spawn(|| {
                barrier.wait();
                cancel_scoped_pending_login(&path)
            });
            if let Err(error) = begin.join().unwrap() {
                assert!(error.to_string().contains("cancelled"));
            }
            cancel.join().unwrap().unwrap();
        });
        assert!(!path.exists(), "cancelled pending state resurrected");
        assert!(persist_pending_login(&path, &scoped_test_record(), true).is_err());
    }
}

#[tokio::test]
async fn complete_saved_muse_subscription_login_uses_code_only_path() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_opt_in = jcode_env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::set_var(auth::muse::EXPERIMENTAL_ENV_VAR, "1");

    let path = pending_login_path("muse-subscription", Some("flow-muse")).expect("pending path");
    let record = PendingScriptableLoginRecord {
        expires_at_ms: current_time_ms() + 60_000,
        login: PendingScriptableLogin::MuseSubscription {
            device_code: "muse-device-code-test-123".to_string(),
            // Empty user code and verification URI: previously caused
            // "Muse device challenge carries an empty user code" before any network call.
            user_code: String::new(),
            verification_uri: String::new(),
            interval: 1,
        },
    };
    persist_pending_login(&path, &record, true).expect("persist pending login");

    let captured_device_code = std::sync::Arc::new(std::sync::Mutex::new(None));
    let captured_device_code_clone = captured_device_code.clone();
    let _poll_guard = device_login::set_test_poll_override(move |code, _interval| {
        *captured_device_code_clone.lock().unwrap() = Some(code.to_string());
        Ok(auth::muse::PollOutcome::Approved(
            auth::muse::MuseCredentials {
                api_key: "muse_test_api_key".to_string(),
                access_token: "muse_test_access_token".to_string(),
                base_url: "https://api.meta.ai/v1".to_string(),
                user_email: Some("user@example.com".to_string()),
                user_full_name: Some("Test User".to_string()),
                is_subs_active: true,
                minted_at_ms: 1000,
                subs_usage: None,
            },
        ))
    });

    let options = LoginOptions {
        flow_id: Some("flow-muse".to_string()),
        complete: true,
        json: true,
        ..LoginOptions::default()
    };
    let outcome = complete_scriptable_muse_subscription_login("muse-subscription", &options)
        .await
        .expect("completing saved muse subscription login must succeed");

    assert_eq!(outcome, LoginFlowOutcome::Completed);
    assert_eq!(
        captured_device_code.lock().unwrap().as_deref(),
        Some("muse-device-code-test-123")
    );
    assert!(
        !path.exists(),
        "pending file should be cleared on completion"
    );

    let credentials = auth::muse::load_credentials().expect("credentials must be saved");
    assert_eq!(credentials.api_key, "muse_test_api_key");
    assert_eq!(credentials.access_token, "muse_test_access_token");

    set_or_clear_env(auth::muse::EXPERIMENTAL_ENV_VAR, prev_opt_in);
    set_or_clear_env("JCODE_HOME", prev_home);
}

#[tokio::test]
async fn cancelling_muse_subscription_login_during_polling_prevents_credential_persistence() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_opt_in = jcode_env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::set_var(auth::muse::EXPERIMENTAL_ENV_VAR, "1");

    let flow_id = "flow-muse-cancel-race";
    let path = pending_login_path("muse-subscription", Some(flow_id)).expect("pending path");
    let record = PendingScriptableLoginRecord {
        expires_at_ms: current_time_ms() + 60_000,
        login: PendingScriptableLogin::MuseSubscription {
            device_code: "muse-device-code-cancel-race".to_string(),
            user_code: String::new(),
            verification_uri: String::new(),
            interval: 1,
        },
    };
    persist_pending_login(&path, &record, true).expect("persist pending login");

    let path_clone = path.clone();
    let _poll_guard = device_login::set_test_poll_override(move |_code, _interval| {
        // Simulate a concurrent cancellation during polling.
        cancel_scoped_pending_login(&path_clone).expect("cancel scoped pending login must succeed");
        Ok(auth::muse::PollOutcome::Approved(
            auth::muse::MuseCredentials {
                api_key: "muse_test_api_key".to_string(),
                access_token: "muse_test_access_token".to_string(),
                base_url: "https://api.meta.ai/v1".to_string(),
                user_email: Some("user@example.com".to_string()),
                user_full_name: Some("Test User".to_string()),
                is_subs_active: true,
                minted_at_ms: 1000,
                subs_usage: None,
            },
        ))
    });

    let options = LoginOptions {
        flow_id: Some(flow_id.to_string()),
        complete: true,
        json: true,
        ..LoginOptions::default()
    };
    let outcome = complete_scriptable_muse_subscription_login("muse-subscription", &options).await;
    let error = outcome.expect_err("cancelled completion must return an error");
    assert!(
        error.to_string().contains("cancelled"),
        "error must indicate cancellation: {error}"
    );

    let creds_path = auth::muse::credentials_path().expect("credentials path");
    assert!(
        !creds_path.exists(),
        "credentials file must not be created when flow was cancelled"
    );
    assert!(
        auth::muse::load_credentials().is_err(),
        "credentials must not be loadable"
    );

    set_or_clear_env(auth::muse::EXPERIMENTAL_ENV_VAR, prev_opt_in);
    set_or_clear_env("JCODE_HOME", prev_home);
}

#[tokio::test]
async fn replacing_muse_subscription_login_during_polling_prevents_credential_persistence() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_opt_in = jcode_env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::set_var(auth::muse::EXPERIMENTAL_ENV_VAR, "1");

    let flow_id = "flow-muse-replace-race";
    let path = pending_login_path("muse-subscription", Some(flow_id)).expect("pending path");
    let record = PendingScriptableLoginRecord {
        expires_at_ms: current_time_ms() + 60_000,
        login: PendingScriptableLogin::MuseSubscription {
            device_code: "muse-device-code-old".to_string(),
            user_code: String::new(),
            verification_uri: String::new(),
            interval: 1,
        },
    };
    persist_pending_login(&path, &record, true).expect("persist pending login");

    let path_clone = path.clone();
    let _poll_guard = device_login::set_test_poll_override(move |_code, _interval| {
        let new_record = PendingScriptableLoginRecord {
            expires_at_ms: current_time_ms() + 60_000,
            login: PendingScriptableLogin::MuseSubscription {
                device_code: "muse-device-code-new".to_string(),
                user_code: String::new(),
                verification_uri: String::new(),
                interval: 1,
            },
        };
        persist_pending_login(&path_clone, &new_record, true).expect("persist replacement login");
        Ok(auth::muse::PollOutcome::Approved(
            auth::muse::MuseCredentials {
                api_key: "muse_test_api_key".to_string(),
                access_token: "muse_test_access_token".to_string(),
                base_url: "https://api.meta.ai/v1".to_string(),
                user_email: Some("user@example.com".to_string()),
                user_full_name: Some("Test User".to_string()),
                is_subs_active: true,
                minted_at_ms: 1000,
                subs_usage: None,
            },
        ))
    });

    let options = LoginOptions {
        flow_id: Some(flow_id.to_string()),
        complete: true,
        json: true,
        ..LoginOptions::default()
    };
    let outcome = complete_scriptable_muse_subscription_login("muse-subscription", &options).await;
    let error = outcome.expect_err("replaced completion must return an error");
    assert!(
        error.to_string().contains("cancelled"),
        "error must indicate flow invalidation: {error}"
    );

    let creds_path = auth::muse::credentials_path().expect("credentials path");
    assert!(
        !creds_path.exists(),
        "credentials file must not be created when flow was replaced"
    );

    set_or_clear_env(auth::muse::EXPERIMENTAL_ENV_VAR, prev_opt_in);
    set_or_clear_env("JCODE_HOME", prev_home);
}

#[tokio::test]
async fn complete_scriptable_muse_subscription_login_fails_if_already_cancelled() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_opt_in = jcode_env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::set_var(auth::muse::EXPERIMENTAL_ENV_VAR, "1");

    let flow_id = "flow-muse-pre-cancelled";
    let path = pending_login_path("muse-subscription", Some(flow_id)).expect("pending path");
    let record = PendingScriptableLoginRecord {
        expires_at_ms: current_time_ms() + 60_000,
        login: PendingScriptableLogin::MuseSubscription {
            device_code: "muse-device-code-pre".to_string(),
            user_code: String::new(),
            verification_uri: String::new(),
            interval: 1,
        },
    };
    persist_pending_login(&path, &record, true).expect("persist pending login");
    cancel_scoped_pending_login(&path).expect("cancel scoped pending login must succeed");

    let options = LoginOptions {
        flow_id: Some(flow_id.to_string()),
        complete: true,
        json: true,
        ..LoginOptions::default()
    };
    let outcome = complete_scriptable_muse_subscription_login("muse-subscription", &options).await;
    let error = outcome.expect_err("completing an already cancelled flow must fail");
    assert!(
        error.to_string().contains("cancelled"),
        "error must indicate cancellation: {error}"
    );

    set_or_clear_env(auth::muse::EXPERIMENTAL_ENV_VAR, prev_opt_in);
    set_or_clear_env("JCODE_HOME", prev_home);
}

#[tokio::test]
async fn muse_device_login_slow_down_accumulates_delay_code_only() {
    let _guard = crate::storage::lock_test_env();
    let prev_opt_in = jcode_env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
    crate::env::set_var(auth::muse::EXPERIMENTAL_ENV_VAR, "1");

    let poll_intervals = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let poll_intervals_clone = poll_intervals.clone();

    let _poll_guard = device_login::set_test_poll_override(move |_code, interval| {
        poll_intervals_clone.lock().unwrap().push(interval);
        match interval {
            1 => Ok(auth::muse::PollOutcome::SlowDown { retry_after: 6 }),
            6 => Ok(auth::muse::PollOutcome::SlowDown { retry_after: 11 }),
            11 => Ok(auth::muse::PollOutcome::SlowDown { retry_after: 16 }),
            16 => Ok(auth::muse::PollOutcome::Approved(
                auth::muse::MuseCredentials {
                    api_key: "api-key".to_string(),
                    access_token: "token".to_string(),
                    base_url: "https://api.meta.ai/v1".to_string(),
                    user_email: None,
                    user_full_name: None,
                    is_subs_active: true,
                    minted_at_ms: 1000,
                    subs_usage: None,
                },
            )),
            other => panic!("unexpected interval: {other}"),
        }
    });

    let sleep_delays = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sleep_delays_clone = sleep_delays.clone();
    let _sleep_guard = device_login::set_test_sleep_override(move |delay| {
        sleep_delays_clone.lock().unwrap().push(delay.as_secs());
    });

    let client = reqwest::Client::new();
    let creds = device_login::poll_muse_subscription_until_decided_by_code(&client, "test-code", 1)
        .await
        .expect("poll must succeed after slowdowns");
    assert_eq!(creds.api_key, "api-key");

    let intervals = poll_intervals.lock().unwrap().clone();
    let delays = sleep_delays.lock().unwrap().clone();

    // Intervals passed into poll increase on each slowdown: 1, 6, 11, 16.
    assert_eq!(intervals, vec![1, 6, 11, 16]);
    // Delays slept between attempts strictly increase: 6, 11, 16.
    assert_eq!(delays, vec![6, 11, 16]);
    assert!(delays.windows(2).all(|w| w[0] < w[1]));

    set_or_clear_env(auth::muse::EXPERIMENTAL_ENV_VAR, prev_opt_in);
}

#[tokio::test]
async fn muse_device_login_slow_down_accumulates_delay_challenge_loop() {
    let _guard = crate::storage::lock_test_env();
    let prev_opt_in = jcode_env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
    crate::env::set_var(auth::muse::EXPERIMENTAL_ENV_VAR, "1");

    let poll_intervals = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let poll_intervals_clone = poll_intervals.clone();

    let _poll_guard = device_login::set_test_poll_challenge_override(move |challenge| {
        poll_intervals_clone
            .lock()
            .unwrap()
            .push(challenge.interval);
        match challenge.interval {
            1 => Ok(auth::muse::PollOutcome::SlowDown { retry_after: 6 }),
            6 => Ok(auth::muse::PollOutcome::SlowDown { retry_after: 11 }),
            11 => Ok(auth::muse::PollOutcome::SlowDown { retry_after: 16 }),
            16 => Ok(auth::muse::PollOutcome::Approved(
                auth::muse::MuseCredentials {
                    api_key: "api-key".to_string(),
                    access_token: "token".to_string(),
                    base_url: "https://api.meta.ai/v1".to_string(),
                    user_email: None,
                    user_full_name: None,
                    is_subs_active: true,
                    minted_at_ms: 1000,
                    subs_usage: None,
                },
            )),
            other => panic!("unexpected challenge interval: {other}"),
        }
    });

    let sleep_delays = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sleep_delays_clone = sleep_delays.clone();
    let _sleep_guard = device_login::set_test_sleep_override(move |delay| {
        sleep_delays_clone.lock().unwrap().push(delay.as_secs());
    });

    let challenge = auth::muse::DeviceChallenge {
        device_code: "code".to_string(),
        user_code: "USER-1234".to_string(),
        verification_uri: "https://auth.meta.com".to_string(),
        verification_uri_complete: None,
        expires_in: 1800,
        interval: 1,
    };

    let client = reqwest::Client::new();
    let creds = device_login::poll_muse_subscription_until_decided(&client, &challenge)
        .await
        .expect("poll must succeed after slowdowns");
    assert_eq!(creds.api_key, "api-key");

    let intervals = poll_intervals.lock().unwrap().clone();
    let delays = sleep_delays.lock().unwrap().clone();

    // Challenge interval increases on each slowdown: 1, 6, 11, 16.
    assert_eq!(intervals, vec![1, 6, 11, 16]);
    // Delays slept between attempts strictly increase: 6, 11, 16.
    assert_eq!(delays, vec![6, 11, 16]);
    assert!(delays.windows(2).all(|w| w[0] < w[1]));

    set_or_clear_env(auth::muse::EXPERIMENTAL_ENV_VAR, prev_opt_in);
}

#[test]
fn obtain_api_key_prefers_flag_then_env_var() {
    let options = LoginOptions {
        openai_compatible_api_key: Some("  sk-flag  ".into()),
        openai_compatible_api_key_env: Some("JCODE_TEST_UNUSED_KEY".into()),
        ..Default::default()
    };
    assert_eq!(obtain_api_key(&options, "Test").unwrap(), "sk-flag");

    let var = "JCODE_TEST_LOGIN_KEY_FROM_ENV";
    // SAFETY: unique variable name only read by this test.
    jcode_env::set_var(var, " sk-env ");
    let options = LoginOptions {
        openai_compatible_api_key_env: Some(var.into()),
        ..Default::default()
    };
    assert_eq!(obtain_api_key(&options, "Test").unwrap(), "sk-env");
    jcode_env::remove_var(var);
    assert!(obtain_api_key(&options, "Test").is_err());

    let options = LoginOptions {
        openai_compatible_api_key_env: Some("BAD NAME".into()),
        ..Default::default()
    };
    assert!(obtain_api_key(&options, "Test").is_err());
}

#[tokio::test]
async fn antigravity_scriptable_login_is_explicitly_unsupported() {
    let provider = crate::provider_catalog::resolve_login_provider("antigravity").unwrap();
    let options = LoginOptions::default();
    let begin = start_scriptable_login(provider, None, &options)
        .await
        .unwrap_err()
        .to_string();
    assert!(begin.contains("does not support --print-auth-url"));
    assert!(begin.contains("agy acp --login"));
    let complete = complete_scriptable_login(provider, None, &options, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(complete.contains("does not support scriptable"));
    assert!(complete.contains("agy acp --login"));
}

#[test]
fn every_api_key_provider_accepts_api_key_flag_and_oauth_ones_do_not() {
    for id in [
        "anthropic-api",
        "openai-api",
        "openrouter",
        "bedrock",
        "azure",
        "cursor",
        "gemini",
        "openai-compatible",
    ] {
        let provider = crate::provider_catalog::resolve_login_provider(id)
            .unwrap_or_else(|| panic!("resolve {id}"));
        assert!(target_accepts_api_key(provider.target), "{id}");
    }
    for id in ["claude", "openai", "copilot", "antigravity"] {
        let provider = crate::provider_catalog::resolve_login_provider(id)
            .unwrap_or_else(|| panic!("resolve {id}"));
        assert!(!target_accepts_api_key(provider.target), "{id}");
    }
}

/// Fake daemon socket: accepts one client, records the first request line, and
/// acks it like `handle_notify_auth_changed` does. Lets a test observe whether
/// `jcode login` told the daemon about the renewed credentials.
struct FakeDaemonSocket {
    _temp: tempfile::TempDir,
    marker: std::path::PathBuf,
    _prev_socket: Option<std::ffi::OsString>,
}

impl FakeDaemonSocket {
    async fn start() -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let socket = temp.path().join("fake.sock");
        let marker = temp.path().join("notify.seen");
        // `crate::transport::Listener` is a Unix socket here and a named pipe on
        // Windows, so these fixtures compile on every CI target. Windows'
        // `accept` takes `&mut self`; Unix' does not need the `mut`.
        #[allow(unused_mut)]
        let mut listener = crate::transport::Listener::bind(&socket).unwrap();
        let marker_task = marker.clone();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read_half, mut write_half) = stream.into_split();
            let mut line = String::new();
            use tokio::io::AsyncBufReadExt as _;
            let mut reader = tokio::io::BufReader::new(read_half);
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            if line.contains("notify_auth_changed") {
                let _ = std::fs::write(&marker_task, &line);
            }
            let id: u64 = serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .and_then(|v| v.get("id").and_then(|i| i.as_u64()))
                .unwrap_or(0);
            let ack = format!(r#"{{"type":"ack","id":{id}}}"#) + "\n";
            use tokio::io::AsyncWriteExt as _;
            let _ = write_half.write_all(ack.as_bytes()).await;
            // Keep the peer open until the client is done so the ack is read.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        });
        let prev_socket = jcode_env::var_os("JCODE_SOCKET");
        crate::env::set_var("JCODE_SOCKET", &socket);
        Self {
            _temp: temp,
            marker,
            _prev_socket: prev_socket,
        }
    }

    fn notified(&self) -> bool {
        self.marker.exists()
    }
}

impl Drop for FakeDaemonSocket {
    fn drop(&mut self) {
        set_or_clear_env("JCODE_SOCKET", self._prev_socket.take());
    }
}

/// Gap D.5(b): post-login validation can fail *after* credentials were already
/// saved. The daemon must still hear about the renewed login (so it clears the
/// runtime cooldown), and the CLI must still surface the validation error.
#[tokio::test]
async fn direct_key_login_notifies_daemon_even_when_validation_fails() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = ScopedLoginTestHome::new(temp.path());
    let fake = FakeDaemonSocket::start().await;

    // A provider whose validation cannot succeed inside the test (no
    // endpoint), so `run_post_login_validation_quiet` returns `Err`.
    let provider = crate::provider_catalog::resolve_login_provider("openai-compatible")
        .expect("resolve openai-compatible");
    let options = LoginOptions {
        json: true,
        ..Default::default()
    };

    let outcome = finish_direct_key_login(provider, &options, Ok(())).await;

    assert!(
        outcome.is_err(),
        "validation failure must still be reported to the caller"
    );
    assert!(
        fake.notified(),
        "daemon must be told about the saved credentials before validation runs"
    );
}

struct ScopedEnvVar {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl ScopedEnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = jcode_env::var_os(key);
        crate::env::set_var(key, value);
        Self { key, previous }
    }

    fn clear(key: &'static str) -> Self {
        let previous = jcode_env::var_os(key);
        crate::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for ScopedEnvVar {
    fn drop(&mut self) {
        set_or_clear_env(self.key, self.previous.take());
    }
}

/// A failed post-login validation must not leave the provider saved as the
/// default. `maybe_persist_default_provider_after_login` returns early once a
/// default exists, so a mistyped key would otherwise stick as the saved choice
/// and a later good login could not replace it.
#[tokio::test]
async fn failed_post_login_validation_does_not_save_default_provider() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = ScopedLoginTestHome::new(temp.path());
    let fake = FakeDaemonSocket::start().await;
    // Point the native OpenAI Responses API at a closed port so validation
    // fails fast without touching the network. Override `JCODE_OPENAI_API_BASE`
    // as well because `resolve_api_base` checks it before `OPENAI_BASE_URL`,
    // and clear `JCODE_DEFAULT_PROVIDER` so `Config::load()` only sees the file.
    let _jcode_base = ScopedEnvVar::set("JCODE_OPENAI_API_BASE", "http://127.0.0.1:1/v1");
    let _openai_base = ScopedEnvVar::set("OPENAI_BASE_URL", "http://127.0.0.1:1/v1");
    let _openai_api_base = ScopedEnvVar::clear("OPENAI_API_BASE");
    let _default_provider = ScopedEnvVar::clear("JCODE_DEFAULT_PROVIDER");

    let provider = crate::provider_catalog::resolve_login_provider("openai-api")
        .expect("resolve openai-api");
    let options = LoginOptions {
        json: true,
        openai_compatible_api_key: Some("sk-not-a-real-key".into()),
        ..Default::default()
    };

    let outcome = run_login_provider(provider, None, options).await;

    assert!(
        outcome.is_err(),
        "validation against a closed endpoint must fail: {outcome:?}"
    );
    assert!(
        fake.notified(),
        "the daemon must still hear about the saved credentials"
    );
    let config = crate::config::Config::load();
    assert_eq!(
        config.provider.default_provider, None,
        "a login whose validation failed must not become the saved default"
    );
}
