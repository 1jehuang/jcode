use super::*;

#[test]
fn claude_code_choice_ignores_ambient_browser_suppression() {
    let _guard = crate::storage::lock_test_env();
    let old_no_browser = std::env::var_os("NO_BROWSER");
    crate::env::set_var("NO_BROWSER", "1");
    let claude = login_provider_for_choice(&ProviderChoice::Claude).unwrap();
    assert_eq!(
        auto_scriptable_flow_reason(claude, &LoginOptions::default(), true),
        Some("no_browser_requested")
    );
    assert_eq!(
        auto_scriptable_flow_reason(
            claude,
            &LoginOptions {
                claude_code: true,
                ..LoginOptions::default()
            },
            true,
        ),
        None
    );
    set_or_clear_env("NO_BROWSER", old_no_browser);
}

#[test]
fn unchanged_configured_file_with_native_credentials_cannot_claim_new_login() {
    let temp = tempfile::TempDir::new().unwrap();
    let file = temp.path().join(".credentials.json");
    std::fs::write(&file, "old synthetic credentials").unwrap();
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();

    let error =
        configured_claude_file_is_unambiguous(&file, true, Some(modified), true).unwrap_err();
    assert!(error.to_string().contains("cannot tell which account"));
    assert!(configured_claude_file_is_unambiguous(&file, true, Some(modified), false).is_ok());
    assert!(configured_claude_file_is_unambiguous(&file, false, None, true).is_ok());
    assert!(
        configured_claude_file_is_unambiguous(
            &file,
            true,
            Some(std::time::SystemTime::UNIX_EPOCH),
            true,
        )
        .is_ok()
    );
}

#[test]
fn claude_code_method_rejects_other_provider_account_and_noninteractive_options() {
    let claude = login_provider_for_choice(&ProviderChoice::Claude).unwrap();
    let openai = login_provider_for_choice(&ProviderChoice::Openai).unwrap();
    let selected = LoginOptions {
        claude_code: true,
        ..LoginOptions::default()
    };
    assert!(
        validate_claude_code_method(openai, None, &selected)
            .unwrap_err()
            .to_string()
            .contains("only available with --provider claude")
    );
    assert!(
        validate_claude_code_method(claude, Some("work"), &selected)
            .unwrap_err()
            .to_string()
            .contains("cannot select a Jcode account label")
    );

    for incompatible in [
        LoginOptions {
            no_browser: true,
            ..selected.clone()
        },
        LoginOptions {
            json: true,
            ..selected.clone()
        },
        LoginOptions {
            print_auth_url: true,
            ..selected.clone()
        },
        LoginOptions {
            callback_url: Some("test-callback".into()),
            ..selected.clone()
        },
        LoginOptions {
            auth_code: Some("test-code".into()),
            ..selected.clone()
        },
        LoginOptions {
            complete: true,
            ..selected.clone()
        },
        LoginOptions {
            flow_id: Some("test-flow".into()),
            ..selected.clone()
        },
        LoginOptions {
            cancel: true,
            ..selected
        },
    ] {
        assert!(
            validate_claude_code_method(claude, None, &incompatible)
                .unwrap_err()
                .to_string()
                .contains("requires an interactive terminal")
        );
    }
}

#[test]
fn claude_code_native_import_refuses_previously_trusted_file_shadow() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("JCODE_HOME");
    let old_config = std::env::var_os("CLAUDE_CONFIG_DIR");
    let old_native = std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN");
    crate::env::set_var("JCODE_HOME", temp.path());
    let config_dir = temp.path().join("claude-config");
    crate::env::set_var("CLAUDE_CONFIG_DIR", &config_dir);
    crate::env::set_var(
        "CLAUDE_CODE_OAUTH_TOKEN",
        r#"{"claudeAiOauth":{"accessToken":"native-token","refreshToken":"native-refresh","expiresAt":4102444800000}}"#,
    );
    std::fs::create_dir_all(&config_dir).unwrap();
    let file = config_dir.join(".credentials.json");
    std::fs::write(&file, r#"{"claudeAiOauth":{"accessToken":"file-token","refreshToken":"file-refresh","expiresAt":4102444800000}}"#).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &file,
    )
    .unwrap();
    crate::config::Config::allow_external_auth_source(
        auth::claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
    )
    .unwrap();

    let error = reuse_claude_code_native(&file).unwrap_err();
    assert!(error.to_string().contains("takes precedence"));
    assert!(auth::claude::list_accounts().unwrap().is_empty());
    assert_eq!(
        auth::claude::load_credentials().unwrap().access_token,
        "file-token"
    );

    set_or_clear_env("CLAUDE_CODE_OAUTH_TOKEN", old_native);
    set_or_clear_env("CLAUDE_CONFIG_DIR", old_config);
    set_or_clear_env("JCODE_HOME", old_home);
}

#[test]
fn expired_claude_code_file_does_not_shadow_fresh_native_login() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("JCODE_HOME");
    let old_config = std::env::var_os("CLAUDE_CONFIG_DIR");
    let old_native = std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN");
    crate::env::set_var("JCODE_HOME", temp.path());
    let config_dir = temp.path().join("claude-config");
    crate::env::set_var("CLAUDE_CONFIG_DIR", &config_dir);
    crate::env::set_var(
        "CLAUDE_CODE_OAUTH_TOKEN",
        r#"{"claudeAiOauth":{"accessToken":"native-token","refreshToken":"native-refresh","expiresAt":4102444800000}}"#,
    );
    std::fs::create_dir_all(&config_dir).unwrap();
    let file = config_dir.join(".credentials.json");
    std::fs::write(&file, r#"{"claudeAiOauth":{"accessToken":"old-file-token","refreshToken":"old-file-refresh","expiresAt":1}}"#).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &file,
    )
    .unwrap();
    crate::config::Config::allow_external_auth_source(
        auth::claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
    )
    .unwrap();

    assert!(reuse_claude_code_native(&file).unwrap());
    assert_eq!(
        auth::claude::load_credentials().unwrap().access_token,
        "native-token"
    );

    set_or_clear_env("CLAUDE_CODE_OAUTH_TOKEN", old_native);
    set_or_clear_env("CLAUDE_CONFIG_DIR", old_config);
    set_or_clear_env("JCODE_HOME", old_home);
}

#[test]
fn shadowed_claude_code_file_login_does_not_keep_new_trust() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("JCODE_HOME");
    let old_config = std::env::var_os("CLAUDE_CONFIG_DIR");
    let old_native = std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
    let config_dir = temp.path().join("claude-config");
    crate::env::set_var("CLAUDE_CONFIG_DIR", &config_dir);
    std::fs::create_dir_all(&config_dir).unwrap();
    let file = config_dir.join(".credentials.json");
    // Expired access token with a refresh token: usable, but a valid saved
    // Jcode credential takes precedence when Jcode selects credentials.
    std::fs::write(&file, r#"{"claudeAiOauth":{"accessToken":"file-token","refreshToken":"file-refresh","expiresAt":1}}"#).unwrap();
    auth::claude::set_active_account_override(None);
    auth::claude::upsert_account(auth::claude::AnthropicAccount {
        label: "saved".to_string(),
        access: "saved-token".to_string(),
        refresh: "saved-refresh".to_string(),
        expires: 4_102_444_800_000,
        email: None,
        subscription_type: None,
        scopes: Vec::new(),
    })
    .unwrap();

    CLAUDE_CODE_REUSE_TEST_APPROVAL.with(|approval| approval.set(Some(true)));
    let result = reuse_claude_code_file(auth::claude::ExternalClaudeAuthSource::ClaudeCode, &file);
    CLAUDE_CODE_REUSE_TEST_APPROVAL.with(|approval| approval.set(None));
    let error = result.unwrap_err();
    assert!(error.to_string().contains("taking precedence"));
    assert!(
        !crate::config::Config::external_auth_source_allowed_for_path(
            auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
            &file,
        ),
        "a failed login must not leave the Claude Code file trusted"
    );

    auth::claude::set_active_account_override(None);
    set_or_clear_env("CLAUDE_CODE_OAUTH_TOKEN", old_native);
    set_or_clear_env("CLAUDE_CONFIG_DIR", old_config);
    set_or_clear_env("JCODE_HOME", old_home);
}

#[test]
fn unusable_claude_code_file_falls_back_to_native_snapshot() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let old_home = std::env::var_os("JCODE_HOME");
    let old_config = std::env::var_os("CLAUDE_CONFIG_DIR");
    let old_native = std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN");
    crate::env::set_var("JCODE_HOME", temp.path());
    let config_dir = temp.path().join("claude-config");
    crate::env::set_var("CLAUDE_CONFIG_DIR", &config_dir);
    crate::env::set_var(
        "CLAUDE_CODE_OAUTH_TOKEN",
        r#"{"claudeAiOauth":{"accessToken":"native-token","refreshToken":"native-refresh","expiresAt":4102444800000}}"#,
    );
    std::fs::create_dir_all(&config_dir).unwrap();
    let file = config_dir.join(".credentials.json");
    std::fs::write(&file, "not an OAuth credential").unwrap();
    crate::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &file,
    )
    .unwrap();
    crate::config::Config::allow_external_auth_source(
        auth::claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
    )
    .unwrap();

    assert!(
        !reuse_claude_code_file(auth::claude::ExternalClaudeAuthSource::ClaudeCode, &file).unwrap()
    );
    assert!(reuse_claude_code_native(&file).unwrap());
    crate::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
    auth::claude::set_active_account_override(None);
    assert_eq!(
        auth::claude::load_credentials().unwrap().access_token,
        "native-token"
    );

    set_or_clear_env("CLAUDE_CODE_OAUTH_TOKEN", old_native);
    set_or_clear_env("CLAUDE_CONFIG_DIR", old_config);
    set_or_clear_env("JCODE_HOME", old_home);
}

#[test]
fn should_normalize_enterprise_login_hostname() {
    assert_eq!(
        copilot_host::normalize_login_host(" https://EXAMPLE.GHE.COM/ ").unwrap(),
        Some("example.ghe.com".into())
    );
}

#[test]
fn should_select_public_github_without_enterprise_override() {
    assert_eq!(
        copilot_host::normalize_login_host("github.com").unwrap(),
        None
    );
}

#[test]
fn should_reject_proxy_url_as_enterprise_login_hostname() {
    assert!(copilot_host::normalize_login_host("http://localhost:4141/v1").is_err());
}

#[test]
fn should_persist_native_enterprise_login_without_changing_default_model() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let previous = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::set_default_model(Some("gpt-6.1-sol"), Some("copilot")).unwrap();
    let provider = crate::provider_catalog::resolve_login_provider("copilot").unwrap();
    copilot_host::configure_login_host(
        provider,
        &LoginOptions {
            copilot_enterprise_url: Some("example.ghe.com".into()),
            ..LoginOptions::default()
        },
    )
    .unwrap();
    let config = crate::config::Config::load_strict().unwrap();
    set_or_clear_env("JCODE_HOME", previous);

    assert_eq!(
        (
            config.provider.copilot_enterprise_url.as_deref(),
            config.provider.default_model.as_deref()
        ),
        (Some("example.ghe.com"), Some("gpt-6.1-sol"))
    );
}

#[test]
fn novita_login_saves_private_key_and_rejects_empty_replacement() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let prev_home = std::env::var_os("JCODE_HOME");
    let prev_key = std::env::var_os("NOVITA_API_KEY");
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
    assert_eq!(std::env::var_os("NOVITA_API_KEY"), prev_key);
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
    let prev_home = std::env::var_os("JCODE_HOME");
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
    let prev_home = std::env::var_os("JCODE_HOME");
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
        let previous = std::env::var_os("JCODE_HOME");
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

#[test]
fn claude_code_login_command_resolves_instance_homes() {
    let settings = crate::config::ClaudeCodeConfig {
        binary: "/opt/claude".to_string(),
        default_instance: "work".to_string(),
        instances: vec![
            crate::config::ClaudeCodeInstanceConfig {
                id: "work".to_string(),
                ..Default::default()
            },
            crate::config::ClaudeCodeInstanceConfig {
                id: "personal".to_string(),
                home: Some("/tmp/claude-personal-home".to_string()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let _guard = crate::storage::lock_test_env();
    let previous = std::env::var_os(crate::config::CLAUDE_CODE_BIN_ENV);
    crate::env::remove_var(crate::config::CLAUDE_CODE_BIN_ENV);

    let (binary, home, id) = claude_code_login_command(&settings, None).unwrap();
    assert_eq!(binary, "/opt/claude");
    assert_eq!(home, None, "default instance uses the CLI default login");
    assert_eq!(id, "work");

    let (_, home, id) = claude_code_login_command(&settings, Some("personal")).unwrap();
    assert_eq!(
        home,
        Some(std::path::PathBuf::from("/tmp/claude-personal-home"))
    );
    assert_eq!(id, "personal");

    let err = claude_code_login_command(&settings, Some("ghost")).unwrap_err();
    assert!(err.to_string().contains("work, personal"), "{err}");

    if let Some(previous) = previous {
        crate::env::set_var(crate::config::CLAUDE_CODE_BIN_ENV, previous);
    }
}

#[tokio::test]
async fn complete_saved_muse_subscription_login_uses_code_only_path() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let prev_home = std::env::var_os("JCODE_HOME");
    let prev_opt_in = std::env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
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
    let prev_home = std::env::var_os("JCODE_HOME");
    let prev_opt_in = std::env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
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
    let prev_home = std::env::var_os("JCODE_HOME");
    let prev_opt_in = std::env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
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
    let prev_home = std::env::var_os("JCODE_HOME");
    let prev_opt_in = std::env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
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
    let prev_opt_in = std::env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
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
    let prev_opt_in = std::env::var_os(auth::muse::EXPERIMENTAL_ENV_VAR);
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
    unsafe { std::env::set_var(var, " sk-env ") };
    let options = LoginOptions {
        openai_compatible_api_key_env: Some(var.into()),
        ..Default::default()
    };
    assert_eq!(obtain_api_key(&options, "Test").unwrap(), "sk-env");
    unsafe { std::env::remove_var(var) };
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
