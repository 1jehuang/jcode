//! Auto fallback, explicit credential pins and rejected refresh handling.
use super::*;

// Run synchronously to keep AnthropicProvider::new's usage prewarm offline.
fn with_local_catalogs(test: impl FnOnce(&str, &str)) {
    let _guard = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _clean = [
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ]
    .map(EnvVarGuard::remove);
    let _key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-scoped-default-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "auto");
    auth::claude::upsert_account(auth::claude::AnthropicAccount {
        label: "claude-1".into(),
        access: "test-scoped-default-token".into(),
        refresh: String::new(),
        expires: chrono::Utc::now().timestamp_millis() + 3_600_000,
        email: None,
        subscription_type: Some("max".into()),
        scopes: vec!["user:inference".into()],
    })
    .unwrap();
    // Reset before resolving scopes: the reset also drops a transport-published
    // catalog scope, so both fixture scopes must be computed from this test's
    // own environment, not whatever an earlier test published.
    jcode_base::provider::models::reset_model_catalog_services_for_tests();
    let oauth = jcode_base::provider::anthropic_catalog_scope_for_route(true);
    let api = jcode_base::provider::anthropic_catalog_scope_for_route(false);
    test(&oauth, &api);
    jcode_base::provider::models::reset_model_catalog_services_for_tests();
}

fn cache_models(scope: &str, models: &[&str]) {
    jcode_base::provider::populate_anthropic_models_for_scope(
        scope,
        models.iter().map(|model| model.to_string()).collect(),
    );
}

#[test]
fn local_default_uses_only_the_selected_credential_catalog() {
    with_local_catalogs(|oauth, api| {
        assert_eq!(AnthropicProvider::new().model(), DEFAULT_MODEL);
        cache_models(
            api,
            &["claude-opus-5-10", "claude-opus-5-9", "claude-opus-5-6"],
        );
        // OAuth is configured, but only the metered route has a catalog.
        assert_eq!(AnthropicProvider::new().model(), DEFAULT_MODEL);
        cache_models(oauth, &["claude-mythos-9", "claude-opus-6-mini"]);
        assert_eq!(AnthropicProvider::new().model(), DEFAULT_MODEL);
        cache_models(
            oauth,
            &[
                "claude-haiku-4-5",
                "claude-opus-5-5",
                "claude-opus-5-6-20261201",
                "claude-opus-6-mini",
                "claude-mythos-9",
            ],
        );
        for route in ["auto", "claude"] {
            let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", route);
            assert_eq!(AnthropicProvider::new().model(), "claude-opus-5-6-20261201");
        }
        let _api = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "claude-api");
        assert_eq!(AnthropicProvider::new().model(), "claude-opus-5-10");
        let _rotated = EnvVarGuard::set("ANTHROPIC_API_KEY", "different-test-key");
        assert_eq!(AnthropicProvider::new().model(), DEFAULT_MODEL);
    });
}

#[test]
fn first_submission_consumes_only_the_serving_catalog_once() {
    with_local_catalogs(|oauth, api| {
        cache_models(oauth, &[DEFAULT_MODEL]);
        let automatic = AnthropicProvider::new();
        let switched = AnthropicProvider::new();
        let pinned = AnthropicProvider::new();
        pinned.set_model(DEFAULT_MODEL).unwrap();
        let resumed = AnthropicProvider::new();
        let continued = AnthropicProvider::new();
        let child = automatic.fork();
        child.set_model(DEFAULT_MODEL).unwrap();
        assert!(!child.catalog_default_pending());
        assert!(automatic.catalog_default_pending());
        cache_models(
            oauth,
            &[DEFAULT_MODEL, "claude-opus-70-10", "claude-opus-71-mini"],
        );
        cache_models(api, &[DEFAULT_MODEL, "claude-opus-72-2"]);
        let first = &[Message::user("hello")];
        let history = &[Message::assistant_text("hello"), Message::user("again")];
        assert_eq!(
            automatic.model_for_submission(true, first, None),
            "claude-opus-70-10"
        );
        assert_eq!(
            switched.model_for_submission(false, first, None),
            "claude-opus-72-2"
        );
        assert_eq!(
            pinned.model_for_submission(true, first, None),
            DEFAULT_MODEL
        );
        assert_eq!(
            resumed.model_for_submission(true, first, Some("id")),
            DEFAULT_MODEL
        );
        assert_eq!(
            continued.model_for_submission(true, history, None),
            DEFAULT_MODEL
        );
        cache_models(oauth, &["claude-opus-73-1"]);
        assert_eq!(
            automatic.model_for_submission(true, first, None),
            "claude-opus-70-10"
        );
        assert_eq!(automatic.model(), "claude-opus-70-10");
        assert_eq!(
            resumed.model_for_submission(true, first, None),
            DEFAULT_MODEL
        );
        assert_eq!(
            continued.model_for_submission(true, first, None),
            DEFAULT_MODEL
        );
    });
}

#[test]
fn auto_default_uses_api_catalog_when_oauth_cannot_be_refreshed() {
    with_local_catalogs(|oauth, api| {
        cache_models(oauth, &["claude-opus-5-5"]);
        cache_models(api, &["claude-opus-5-9"]);
        let label = auth::claude::active_account_label().unwrap();
        let refresh = "test-scoped-default-refresh";
        auth::claude::update_account_tokens(&label, "expired", refresh, 0).unwrap();
        assert_eq!(AnthropicProvider::new().model(), "claude-opus-5-5");
        auth::refresh_state::record_permanent_rejection("claude", refresh, "invalid_grant")
            .unwrap();
        assert_eq!(AnthropicProvider::new().model(), "claude-opus-5-9");
        let _pin = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "claude");
        assert_eq!(AnthropicProvider::new().model(), "claude-opus-5-5");
    });
}

#[test]
fn automatic_discovery_respects_explicit_models_and_custom_gateways() {
    with_local_catalogs(|oauth, api| {
        for scope in [oauth, api] {
            cache_models(scope, &["claude-opus-5-5", "claude-opus-5-9"]);
        }
        let provider = AnthropicProvider::new();
        assert_eq!(provider.model(), "claude-opus-5-9");
        provider.set_model("claude-opus-5-5").unwrap();
        assert_eq!(provider.fork().model(), "claude-opus-5-5");
        {
            let _pin = EnvVarGuard::set("JCODE_ANTHROPIC_MODEL", "claude-opus-5-5");
            let explicit = AnthropicProvider::new();
            explicit.mark_catalog_default_for("claude-opus-5-5");
            assert_eq!(
                explicit.model_for_submission(true, &[], None),
                "claude-opus-5-5"
            );
        }
        let _api = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "claude-api");
        for name in ["JCODE_ANTHROPIC_API_BASE", "ANTHROPIC_BASE_URL"] {
            let _gateway = EnvVarGuard::set(name, "https://gateway.example/v1");
            let provider = AnthropicProvider::new();
            assert_eq!(provider.model(), DEFAULT_MODEL);
            provider.mark_catalog_default_for(DEFAULT_MODEL);
            assert!(!provider.catalog_default_pending());
            assert_eq!(
                provider.direct_transport.api_url,
                "https://gateway.example/v1/messages"
            );
        }
    });
}

#[test]
fn recovery_ranks_new_releases_only_within_the_request_scope() {
    with_local_catalogs(|oauth, api| {
        cache_models(
            oauth,
            &["claude-opus-5-6", "claude-opus-5-9", "claude-opus-5-10"],
        );
        cache_models(api, &["claude-opus-6", "claude-sonnet-5"]);
        assert_eq!(
            anthropic_fallback_model(&[], "", oauth).as_deref(),
            Some("claude-opus-5-10")
        );
        assert_eq!(
            anthropic_fallback_model(&["claude-opus-5-10".into()], "", oauth).as_deref(),
            Some("claude-opus-5-9")
        );
        assert_eq!(
            anthropic_fallback_model(&[], "", api).as_deref(),
            Some("claude-opus-6")
        );
        assert_eq!(
            AnthropicProvider::best_available_opus_model("claude-fable-5", oauth).as_deref(),
            Some("claude-opus-5-10")
        );
    });
}

#[tokio::test]
async fn auto_mode_falls_back_to_api_key_when_oauth_is_expired() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "auto");

    jcode_base::auth::claude::upsert_account(jcode_base::auth::claude::AnthropicAccount {
        label: "claude-1".to_string(),
        access: "expired-oauth-access".to_string(),
        refresh: String::new(),
        expires: 0,
        email: None,
        subscription_type: Some("max".to_string()),
        scopes: vec!["user:inference".to_string()],
    })
    .unwrap();

    let provider = AnthropicProvider::new();
    assert_eq!(
        provider.credential_mode_snapshot(),
        AnthropicCredentialMode::Auto
    );
    assert_eq!(provider.active_resolved_credential(), None);

    let (token, is_oauth) = provider.get_access_token().await.unwrap();
    assert_eq!(token, "test-anthropic-api-key");
    assert!(
        !is_oauth,
        "automatic fallback must use API-key request semantics"
    );
    assert_eq!(
        provider.active_resolved_credential(),
        Some(jcode_provider_core::ResolvedCredential::ApiKey),
        "Auto must expose the actual API fallback rather than credential presence"
    );
    assert_eq!(provider.fork().active_resolved_credential(), None);
    provider.invalidate_credentials().await;
    assert_eq!(provider.active_resolved_credential(), None);
}

#[tokio::test]
async fn explicit_oauth_mode_does_not_silently_fall_back_to_api_key() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _api_key = EnvVarGuard::set("ANTHROPIC_API_KEY", "test-anthropic-api-key");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "claude");

    jcode_base::auth::claude::upsert_account(jcode_base::auth::claude::AnthropicAccount {
        label: "claude-1".to_string(),
        access: "expired-oauth-access".to_string(),
        refresh: String::new(),
        expires: 0,
        email: None,
        subscription_type: Some("max".to_string()),
        scopes: vec!["user:inference".to_string()],
    })
    .unwrap();

    let provider = AnthropicProvider::new();
    assert_eq!(
        provider.credential_mode_snapshot(),
        AnthropicCredentialMode::OAuth
    );
    assert_eq!(
        provider.active_resolved_credential(),
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    );

    let error = provider.get_access_token().await.unwrap_err().to_string();
    assert!(error.contains("expired"), "unexpected error: {error}");
}

#[tokio::test]
async fn rejected_refresh_preserves_access_until_real_expiry() {
    let _guard = jcode_base::storage::lock_test_env();
    let temp = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "claude");
    let refresh = "test-permanently-rejected-refresh";
    jcode_base::auth::refresh_state::record_permanent_rejection("claude", refresh, "invalid_grant")
        .unwrap();
    // The store assigns a numbered label on insertion. Reuse that label to
    // expire the active account, not a new, inactive second account.
    let mut label = String::new();
    for expired in [false, true] {
        label =
            jcode_base::auth::claude::upsert_account(jcode_base::auth::claude::AnthropicAccount {
                label,
                access: "test-live-access".into(),
                refresh: refresh.into(),
                expires: chrono::Utc::now().timestamp_millis()
                    + if expired { -60_000 } else { 120_000 },
                email: None,
                subscription_type: Some("max".into()),
                scopes: vec!["user:inference".into()],
            })
            .unwrap();
        let provider = AnthropicProvider::new();
        let result = provider.get_oauth_access_token().await;
        if expired {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("previously rejected")
            );
        } else {
            assert_eq!(result.unwrap(), ("test-live-access".into(), true));
        }
    }
}
