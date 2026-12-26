use super::*;

struct AccountSandbox {
    _home: tempfile::TempDir,
    previous_home: Option<std::ffi::OsString>,
    previous_runtime: Option<std::ffi::OsString>,
    previous_account: Option<String>,
}

impl AccountSandbox {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let previous_runtime = jcode_env::var_os("JCODE_RUNTIME_PROVIDER");
        let previous_account = auth::claude::get_active_account_override();
        jcode_base::env::set_var("JCODE_HOME", home.path());
        jcode_base::env::set_var("JCODE_RUNTIME_PROVIDER", "claude-oauth");
        auth::claude::set_active_account_override(None);
        Self {
            _home: home,
            previous_home,
            previous_runtime,
            previous_account,
        }
    }
}

impl Drop for AccountSandbox {
    fn drop(&mut self) {
        auth::claude::set_active_account_override(self.previous_account.take());
        for (key, value) in [
            ("JCODE_HOME", self.previous_home.take()),
            ("JCODE_RUNTIME_PROVIDER", self.previous_runtime.take()),
        ] {
            match value {
                Some(value) => jcode_base::env::set_var(key, value),
                None => jcode_base::env::remove_var(key),
            }
        }
    }
}

fn save_account(label: &str, token: &str, refresh: &str) -> String {
    auth::claude::upsert_account(auth::claude::AnthropicAccount {
        label: label.into(),
        access: token.into(),
        refresh: refresh.into(),
        expires: chrono::Utc::now().timestamp_millis() + 3_600_000,
        email: None,
        subscription_type: Some("max".into()),
        scopes: vec!["user:inference".into()],
    })
    .unwrap()
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn cloud_import_replaces_live_daemon_cached_bearer() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let label = save_account("cloud-account", "old-access", "old-refresh");
    let provider = AnthropicProvider::new();
    provider.set_oauth_account(Some(&label)).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    assert_eq!(provider.get_access_token().await.unwrap().0, "old-access");
    save_account(&label, "imported-access", "imported-refresh");
    assert_eq!(
        provider.get_access_token().await.unwrap().0,
        "imported-access"
    );
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn active_oauth_email_follows_cached_unbound_credentials_not_global_account() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let personal = save_account("new-personal", "personal-access", "personal-refresh");
    let work = save_account("new-work", "work-access", "work-refresh");
    auth::claude::update_account_profile(&personal, Some("personal@example.com".into())).unwrap();
    auth::claude::update_account_profile(&work, Some("work@example.com".into())).unwrap();
    auth::claude::set_active_account(&personal).unwrap();
    let provider = AnthropicProvider::new();
    provider
        .set_credential_mode(AnthropicCredentialMode::Auto)
        .unwrap();
    assert_eq!(provider.oauth_account_label(), None);
    assert_eq!(provider.active_oauth_account_email(), None);
    assert_eq!(
        provider.implicit_oauth_account_label().as_ref(),
        Some(&personal)
    );
    provider.get_access_token().await.unwrap();
    auth::claude::set_active_account(&work).unwrap();
    assert_eq!(
        provider.implicit_oauth_account_label().as_ref(),
        Some(&personal)
    );
    assert_eq!(
        provider.active_oauth_account_email().as_deref(),
        Some("personal@example.com")
    );

    // A concurrently rotated access token still matches the held refresh identity.
    auth::claude::update_account_tokens(
        &personal,
        "rotated-access",
        "personal-refresh",
        chrono::Utc::now().timestamp_millis() + 3_600_000,
    )
    .unwrap();
    assert_eq!(
        provider.active_oauth_account_email().as_deref(),
        Some("personal@example.com")
    );

    // Auto falling back to a direct key must not expose the old OAuth cache.
    provider.request_credential.store(2, Ordering::Release);
    assert_eq!(provider.active_oauth_account_email(), None);
    provider.request_credential.store(0, Ordering::Release);
    assert_eq!(provider.active_oauth_account_email(), None);

    // A cached external token wins over the global login until it expires.
    // Never switch it based on the saved login's quota or mark that login spent.
    {
        let mut cached = provider.credentials.write().await;
        let creds = cached.as_mut().unwrap();
        creds.access_token = "external".into();
        creds.refresh_token.clear();
    }
    assert_eq!(provider.implicit_oauth_account_label(), None);
    assert_eq!(provider.get_access_token().await.unwrap().0, "external");
    provider
        .credentials
        .write()
        .await
        .as_mut()
        .unwrap()
        .expires_at = 0;
    assert_eq!(
        provider.implicit_oauth_account_label().as_ref(),
        Some(&work)
    );
}

#[test]
fn context_window_follows_the_bound_account_and_credential_route() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let _key = jcode_env::EnvVarGuard::set("ANTHROPIC_API_KEY", "direct-key");
    let personal = save_account("new-personal", "personal-access", "personal-refresh");
    let work = save_account("new-work", "work-access", "work-refresh");
    auth::claude::set_active_account(&personal).unwrap();
    let model = "claude-future-bound";
    let direct = jcode_base::provider::anthropic_catalog_scope_for_route(false);
    for (scope, limit) in [
        (format!("oauth::{work}"), Some(1_000_000)),
        (format!("oauth::{personal}"), Some(64_000)),
        (direct, None),
    ] {
        jcode_base::provider::persist_anthropic_model_catalog_for_scope(
            &scope,
            &jcode_base::provider::AnthropicModelCatalog {
                available_models: vec![model.into()],
                context_limits: limit
                    .map(|limit| (model.into(), limit))
                    .into_iter()
                    .collect(),
            },
        );
    }
    // Start from the saved catalogs, as a new process does.
    jcode_base::provider::models::reset_model_catalog_services_for_tests();

    let provider = AnthropicProvider::new();
    *provider.model.write().unwrap() = model.into();
    provider.set_oauth_account(Some(&work)).unwrap();
    for mode in [
        AnthropicCredentialMode::OAuth,
        AnthropicCredentialMode::Auto,
    ] {
        provider.set_credential_mode(mode).unwrap();
        assert_eq!(provider.context_window(), 1_000_000, "{mode:?}");
    }
    // Auto fell back to the direct key for its last request.
    provider.request_credential.store(2, Ordering::Release);
    assert_eq!(
        provider.context_window(),
        jcode_provider_core::DEFAULT_CONTEXT_LIMIT
    );
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    provider.set_oauth_account(None).unwrap();
    assert_eq!(provider.context_window(), 64_000);
    jcode_base::provider::models::reset_model_catalog_services_for_tests();
}

#[test]
fn profile_session_keeps_its_configured_window_over_a_catalog() {
    use jcode_base::{config::Config, provider as base, provider_catalog};
    let _lock = jcode_base::storage::lock_test_env();
    let sandbox = AccountSandbox::new();
    let _clean = [
        "ANTHROPIC_AUTH_TOKEN",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_ENV_FILE",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_NAMED_PROVIDER_PROFILE",
    ]
    .map(jcode_env::EnvVarGuard::remove);
    let _keys = ["ANTHROPIC_API_KEY", "GATE_KEY"].map(|key| jcode_env::EnvVarGuard::set(key, key));
    let model = "claude-opus-7";
    std::fs::write(
        sandbox._home.path().join("config.toml"),
        r#"
        [providers.gate]
        type = "anthropic-compatible"
        base_url = "https://gate.example/v1"
        api_key_env = "GATE_KEY"

        [[providers.gate.models]]
        id = "claude-opus-7"
        context_window = 32000
        "#,
    )
    .unwrap();
    Config::invalidate_cache();
    base::models::reset_model_catalog_services_for_tests();
    base::populate_context_limits_from_config();
    let login = save_account("login", "login-access", "login-refresh");
    for (scope, limit) in [
        (base::anthropic_catalog_scope_for_route(false), 1_000_000),
        (format!("oauth::{login}"), 64_000),
    ] {
        base::persist_anthropic_model_catalog_for_scope(
            &scope,
            &base::AnthropicModelCatalog {
                available_models: vec![model.into()],
                context_limits: [(model.into(), limit)].into(),
            },
        );
    }

    // Selecting a profile clears its environment after building the runtime.
    provider_catalog::apply_named_provider_profile_env("gate").unwrap();
    let profile = AnthropicProvider::new();
    provider_catalog::clear_anthropic_profile_env();
    profile.set_model(model).unwrap();
    assert_eq!(profile.context_window(), 32_000);

    // Other sessions still follow the catalog of their key or login.
    let direct = AnthropicProvider::new();
    direct.set_model(model).unwrap();
    assert_eq!(direct.context_window(), 1_000_000);
    profile
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    assert_eq!(profile.context_window(), 64_000);

    base::models::reset_model_catalog_services_for_tests();
    drop(sandbox);
    Config::invalidate_cache();
}

/// Switching to a saved account must identify it immediately, before the
/// first request repopulates the token cache.
#[test]
fn active_oauth_email_is_known_right_after_binding_an_account() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let personal = save_account("new-personal", "personal-access", "personal-refresh");
    let work = save_account("new-work", "work-access", "work-refresh");
    auth::claude::update_account_profile(&personal, Some("personal@example.com".into())).unwrap();
    auth::claude::update_account_profile(&work, Some("work@example.com".into())).unwrap();
    auth::claude::set_active_account(&personal).unwrap();
    let provider = AnthropicProvider::new();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    provider.set_oauth_account(Some(&work)).unwrap();
    assert_eq!(
        provider.active_oauth_account_email().as_deref(),
        Some("work@example.com")
    );
    // Unbinding returns to unknown rather than the global active account.
    provider.set_oauth_account(None).unwrap();
    assert_eq!(provider.active_oauth_account_email(), None);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn oauth_account_binding_survives_global_switch_refresh_and_fork() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let personal = save_account("new-personal", "personal-access", "personal-refresh-old");
    let work = save_account("new-work", "work-access", "work-refresh");
    auth::claude::set_active_account(&personal).unwrap();
    let provider = AnthropicProvider::new();
    provider.set_oauth_account(Some(&personal)).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("personal-access".into(), true)
    );

    auth::claude::set_active_account(&work).unwrap();
    provider.invalidate_credentials().await;
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("personal-access".into(), true)
    );
    assert_eq!(
        provider.catalog_scope_for_route(true),
        format!("oauth::{personal}")
    );
    assert_eq!(
        provider.oauth_refresh_label().as_deref(),
        Some(personal.as_str())
    );

    // Another request already rotated personal's refresh token. Forced refresh
    // must join that account's transaction, not the globally active work login.
    save_account(&personal, "personal-access-rotated", "personal-refresh-new");
    let token = force_refresh_oauth_token(
        Arc::clone(&provider.credentials),
        &provider.oauth_refresh_label(),
    )
    .await
    .unwrap();
    assert_eq!(token, "personal-access-rotated");
    assert_eq!(
        auth::claude::load_credentials_for_account(&work)
            .unwrap()
            .access_token,
        "work-access"
    );
    assert_eq!(
        auth::claude::active_account_label().as_deref(),
        Some(work.as_str())
    );

    let fork = provider.fork();
    assert_eq!(
        fork.oauth_account_label().as_deref(),
        Some(personal.as_str())
    );
    fork.set_oauth_account(Some(&work)).unwrap();
    assert_eq!(
        provider.oauth_account_label().as_deref(),
        Some(personal.as_str())
    );
    assert_eq!(fork.oauth_account_label().as_deref(), Some(work.as_str()));
    assert!(fork.set_oauth_account(Some("missing-account")).is_err());
    assert_eq!(fork.oauth_account_label().as_deref(), Some(work.as_str()));

    provider.invalidate_credentials().await;
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("personal-access-rotated".into(), true)
    );
    provider.set_oauth_account(Some(&work)).unwrap();
    assert_eq!(
        provider.get_access_token().await.unwrap(),
        ("work-access".into(), true)
    );
    auth::claude::remove_account(&work).unwrap();
    assert!(
        provider.get_access_token().await.is_err(),
        "removed pinned account must not use cached bearer"
    );
}
