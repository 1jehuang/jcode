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
        record_id: None,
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
    assert!(
        provider.get_access_token().await.is_err(),
        "an unknown replacement needs an explicit account choice"
    );
    provider.set_oauth_account(Some(&label)).unwrap();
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
    provider.get_access_token().await.unwrap();
    auth::claude::set_active_account(&work).unwrap();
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
        provider.oauth_account_label().as_deref(),
        Some(personal.as_str())
    );

    // Another request already rotated personal's refresh token. Forced refresh
    // must join that account's transaction, not the globally active work login.
    auth::claude::update_account_tokens(
        &personal,
        "personal-access-rotated",
        "personal-refresh-new",
        chrono::Utc::now().timestamp_millis() + 3_600_000,
    )
    .unwrap();
    let token = force_refresh_oauth_token(
        Arc::clone(&provider.credentials),
        &provider.oauth_account_scope(),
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

#[test]
fn completed_login_verification_uses_selected_grant_and_preserves_failed_runtime() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let previous = save_account("verify-previous", "previous-access", "previous-refresh");
    let selected = save_account("verify-selected", "selected-access", "selected-refresh");
    let provider = AnthropicProvider::new();
    provider.set_oauth_account(Some(&previous)).unwrap();
    provider
        .set_credential_mode(AnthropicCredentialMode::OAuth)
        .unwrap();
    let selected_credentials = auth::claude::load_credentials_for_account(&selected).unwrap();
    let fingerprint = auth::claude_cli_completion::fingerprint(&selected_credentials);
    let route = jcode_provider_core::RouteSelection {
        model: "claude-sonnet-4-6".into(),
        runtime_key: jcode_provider_core::RuntimeKey::ClaudeOAuth,
        api_method: format!("claude-oauth@{selected}"),
        provider_label: "Claude".into(),
        detail: String::new(),
    };
    let original = provider.model();
    assert!(
        provider
            .set_route_selection_verified(&route, &fingerprint)
            .is_err()
    );
    assert_eq!(provider.model(), original);
    assert_eq!(provider.oauth_account_label(), Some(previous));
    let replacement = provider.fork();
    replacement.set_oauth_account(Some(&selected)).unwrap();
    replacement
        .set_route_selection_verified(&route, &fingerprint)
        .unwrap();
    assert_eq!(replacement.model(), route.model);
    assert_eq!(replacement.oauth_account_label(), Some(selected));
    auth::claude::update_account_tokens(
        replacement.oauth_account_label().as_deref().unwrap(),
        "replacement-access",
        "replacement-refresh",
        i64::MAX,
    )
    .unwrap();
    assert!(
        replacement
            .set_route_selection_verified(&route, &fingerprint)
            .is_err()
    );
}

#[path = "external_source_tests.rs"]
mod external_source;

#[test]
fn refresh_witness_preserves_default_legacy_and_pinned_selection() {
    use auth::claude::ClaudeRefreshSource;
    use jcode_provider_core::AccountScope;
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let first = save_account("first", "default-access", "default-refresh");
    let second = save_account("second", "legacy-access", "legacy-refresh");
    auth::claude::set_active_account(&second).unwrap();
    auth::claude::set_default_account(&first).unwrap();
    let first_pin = auth::account_pins::claude_pin(&first).unwrap();
    let second_pin = auth::account_pins::claude_pin(&second).unwrap();
    for (scope, expected, access) in [
        (AccountScope::Default, &first_pin, "default-access"),
        (AccountScope::Legacy, &second_pin, "legacy-access"),
        (
            AccountScope::Pinned(first_pin.clone()),
            &first_pin,
            "default-access",
        ),
    ] {
        let (credentials, source) =
            oauth_credentials::load_scoped_claude_credentials(&scope).unwrap();
        assert_eq!(credentials.access_token, access);
        let ClaudeRefreshSource::Account(pin) = source else {
            panic!("a saved selection must retain its captured record proof");
        };
        assert_eq!(pin.record_id, expected.record_id);
    }
    auth::claude::remove_account(&second).unwrap();
    auth::claude::set_active_account_override(Some(second));
    assert!(oauth_credentials::load_scoped_claude_credentials(&AccountScope::Legacy).is_err());
    assert!(
        oauth_credentials::load_scoped_claude_credentials(&AccountScope::Pinned(second_pin))
            .is_err()
    );
    assert_eq!(
        oauth_credentials::load_scoped_claude_credentials(&AccountScope::Default)
            .unwrap()
            .0
            .access_token,
        "default-access"
    );
}
