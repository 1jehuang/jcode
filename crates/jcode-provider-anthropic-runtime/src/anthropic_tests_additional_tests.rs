use super::*;

#[test]
fn direct_api_url_supports_standard_and_profile_overrides() {
    let _lock = jcode_base::storage::lock_test_env();
    let _standard = EnvVarGuard::set("ANTHROPIC_BASE_URL", "https://proxy.example/v1/");
    assert_eq!(direct_api_url(), "https://proxy.example/v1/messages");

    let _profile = EnvVarGuard::set(
        "JCODE_ANTHROPIC_API_BASE",
        "https://gateway.example/anthropic/v1/messages",
    );
    assert_eq!(
        direct_api_url(),
        "https://gateway.example/anthropic/v1/messages"
    );
}

#[test]
fn configured_direct_headers_parse_and_reject_invalid_values() {
    let _lock = jcode_base::storage::lock_test_env();
    let _headers = EnvVarGuard::set(
        "JCODE_ANTHROPIC_HEADERS",
        r#"{"x-tenant":"alpha","x-route":"claude"}"#,
    );
    let parsed = configured_direct_headers().expect("valid custom headers");
    assert_eq!(parsed.get("x-tenant").unwrap(), "alpha");
    assert_eq!(parsed.get("x-route").unwrap(), "claude");

    let _invalid = EnvVarGuard::set("JCODE_ANTHROPIC_HEADERS", r#"{"bad header":"x"}"#);
    assert!(configured_direct_headers().is_err());
}

#[test]
fn anthropic_auth_token_selects_bearer_without_affecting_explicit_profile_auth() {
    let _lock = jcode_base::storage::lock_test_env();
    let _token = EnvVarGuard::set("ANTHROPIC_AUTH_TOKEN", "gateway-token");
    assert_eq!(direct_auth_mode(), "bearer");

    let _explicit = EnvVarGuard::set("JCODE_ANTHROPIC_AUTH", "header");
    assert_eq!(direct_auth_mode(), "header");
}

#[test]
fn named_profile_runtime_captures_transport_and_credential_immutably() {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _base = EnvVarGuard::set("JCODE_ANTHROPIC_API_BASE", "https://one.example/v1");
    let _auth = EnvVarGuard::set("JCODE_ANTHROPIC_AUTH", "bearer");
    let _key_name = EnvVarGuard::set("JCODE_ANTHROPIC_API_KEY_NAME", "PROFILE_ONE_KEY");
    let _key = EnvVarGuard::set("PROFILE_ONE_KEY", "one-secret");
    let provider = AnthropicProvider::new();
    let original = jcode_base::provider::anthropic_catalog_scope_for_route(false);

    let _changed_base = EnvVarGuard::set("JCODE_ANTHROPIC_API_BASE", "https://two.example/v1");
    assert_eq!(provider.catalog_scope_for_route(false), original);
    let _changed_key = EnvVarGuard::set("PROFILE_ONE_KEY", "two-secret");
    assert_eq!(provider.catalog_scope_for_route(false), original);
    assert_ne!(
        AnthropicProvider::new().catalog_scope_for_route(false),
        original
    );
    assert_eq!(
        provider.direct_transport.api_url,
        "https://one.example/v1/messages"
    );
    assert_eq!(provider.direct_transport.auth_mode, "bearer");
    assert_eq!(
        provider.profile_api_key.as_ref().unwrap().as_ref().unwrap(),
        "one-secret"
    );
}

const DEFAULT_ENDPOINT_ONLY: &str = "claude-default-endpoint-only";
const NOT_ON_DEFAULT_ENDPOINT: &str = "claude-haiku-4-5";

/// The default endpoint has a cached catalog for the key every route shares.
fn with_default_endpoint_catalog(config: &str, test: impl FnOnce()) {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    {
        let _home = ["HOME", "JCODE_HOME"].map(|key| EnvVarGuard::set(key, home.path()));
        let _clean = [
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "JCODE_ACTIVE_PROVIDER",
            "JCODE_ANTHROPIC_API_BASE",
            "JCODE_ANTHROPIC_API_KEY_NAME",
            "JCODE_ANTHROPIC_AUTH",
            "JCODE_ANTHROPIC_AUTH_HEADER",
            "JCODE_ANTHROPIC_ENV_FILE",
            "JCODE_ANTHROPIC_HEADERS",
            "JCODE_ANTHROPIC_MODEL",
            "JCODE_NAMED_PROVIDER_PROFILE",
            "JCODE_PROVIDER_PROFILE_ACTIVE",
            "JCODE_PROVIDER_PROFILE_NAME",
            "JCODE_RUNTIME_PROVIDER",
        ]
        .map(EnvVarGuard::remove);
        let _keys =
            ["ANTHROPIC_API_KEY", "GATE_KEY"].map(|key| EnvVarGuard::set(key, "shared-key"));
        std::fs::write(home.path().join("config.toml"), config).unwrap();
        jcode_base::config::Config::invalidate_cache();
        jcode_base::provider::models::reset_model_catalog_services_for_tests();
        // Tests that run without the lock select other bundled models meanwhile.
        let available_models = jcode_provider_core::ALL_CLAUDE_MODELS
            .iter()
            .copied()
            .filter(|model| *model != NOT_ON_DEFAULT_ENDPOINT)
            .chain([DEFAULT_ENDPOINT_ONLY])
            .map(str::to_owned)
            .collect();
        jcode_base::provider::persist_anthropic_model_catalog(
            &jcode_base::provider::AnthropicModelCatalog {
                available_models,
                ..Default::default()
            },
        );
        jcode_base::provider::external::register_external_provider(
            jcode_base::provider::external::ANTHROPIC_RUNTIME,
            || Arc::new(AnthropicProvider::new()),
        );
        // Entered but never driven, so no spawned refresh reaches the network.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        test();
        jcode_base::provider::models::reset_model_catalog_services_for_tests();
    }
    jcode_base::config::Config::invalidate_cache();
}

fn lists_default_endpoint_model(provider: &dyn Provider) -> bool {
    provider
        .model_routes()
        .iter()
        .any(|route| route.model == DEFAULT_ENDPOINT_ONLY)
        || provider
            .available_models_for_switching()
            .iter()
            .any(|model| model == DEFAULT_ENDPOINT_ONLY)
}

/// Bundled, but absent from the default endpoint's catalog.
fn quick_picker_offers_other_endpoint_model(provider: &dyn Provider) -> bool {
    jcode_base::provider::simplified_model_routes_for_picker(
        provider.name(),
        &provider.model(),
        provider.available_models_display(),
        provider.custom_endpoint_catalog_scope().as_deref(),
    )
    .iter()
    .any(|route| {
        route.model == NOT_ON_DEFAULT_ENDPOINT
            && route.api_method == "claude-api"
            && route.available
    })
}

#[test]
fn gateway_keeps_its_catalog_after_a_saved_default_clears_the_environment() {
    let config = "[provider]\ndefault_model = \"claude-sonnet-4-6\"\n";
    with_default_endpoint_catalog(config, || {
        let _base = EnvVarGuard::set("JCODE_ANTHROPIC_API_BASE", "https://gate.example/v1");
        let router = jcode_base::provider::MultiProvider::from_auth_status(Default::default());
        assert_eq!(router.model(), "claude-sonnet-4-6");
        assert!(jcode_env::var_os("JCODE_ANTHROPIC_API_BASE").is_none());
        assert!(!lists_default_endpoint_model(&router));

        let hidden = format!("claude-api:{DEFAULT_ENDPOINT_ONLY}");
        assert!(router.set_model(&hidden).is_err());
        router
            .set_model(&format!("claude-api:{NOT_ON_DEFAULT_ENDPOINT}"))
            .unwrap();
        assert!(!lists_default_endpoint_model(&router));
        assert!(quick_picker_offers_other_endpoint_model(&router));
    });
}

#[test]
fn named_profile_lists_the_endpoint_that_a_selection_would_use() {
    // The profile differs from the default route in its endpoint or in its key.
    check_named_profile_catalog("https://gate.example/v1", "shared-key");
    check_named_profile_catalog("https://api.anthropic.com/v1", "gate-only-key");
}

fn check_named_profile_catalog(base_url: &str, gate_key: &str) {
    let config = format!(
        r#"
        [providers.gate]
        type = "anthropic-compatible"
        base_url = "{base_url}"
        api_key_env = "GATE_KEY"
        default_model = "claude-sonnet-4-6"
    "#
    );
    with_default_endpoint_catalog(&config, || {
        let _key = EnvVarGuard::set("GATE_KEY", gate_key);
        let official_url = base_url.starts_with("https://api.anthropic.com/");
        let router = jcode_base::provider::MultiProvider::from_auth_status(Default::default());
        router.set_model("claude-api:claude-sonnet-4-6").unwrap();
        let gateway = router.fork();
        gateway.set_model("gate:claude-sonnet-4-6").unwrap();
        // Only the official endpoint supports deferred tools.
        assert_eq!(gateway.supports_deferred_tools(), official_url);
        assert_eq!(gateway.model(), router.model());
        assert_eq!(gateway.credential_mode(), router.credential_mode());

        // Selecting a Claude row leaves an active profile for the official endpoint.
        assert!(lists_default_endpoint_model(gateway.as_ref()));
        let hidden = format!("claude-api:{DEFAULT_ENDPOINT_ONLY}");
        let other = gateway.fork();
        other.set_model(&hidden).unwrap();
        assert!(other.supports_deferred_tools());

        // That cleared the process-wide profile, so this session now stays on it.
        assert!(jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE").is_none());
        assert!(lists_default_endpoint_model(&router));
        assert!(!lists_default_endpoint_model(gateway.as_ref()));
        assert!(gateway.set_model(&hidden).is_err());
        assert_eq!(gateway.supports_deferred_tools(), official_url);
        assert!(!quick_picker_offers_other_endpoint_model(&router));
        assert!(quick_picker_offers_other_endpoint_model(gateway.as_ref()));
    });
}

#[test]
fn named_anthropic_profile_accepts_its_configured_custom_model() {
    let _lock = jcode_base::storage::lock_test_env();
    let _home = tempfile::TempDir::new().expect("temp home");
    let _home_guard = EnvVarGuard::set("JCODE_HOME", _home.path());
    std::fs::write(
        _home.path().join("config.toml"),
        r#"
        [providers.custom]
        type = "anthropic-compatible"
        base_url = "http://localhost:12345/v1"
        default_model = "claude-private"
        "#,
    )
    .expect("write config");
    jcode_base::config::Config::invalidate_cache();
    let _profile = EnvVarGuard::set("JCODE_NAMED_PROVIDER_PROFILE", "custom");
    let models = active_anthropic_profile_models().expect("active profile models");
    assert!(models.iter().any(|model| model == "claude-private"));
    assert!(!models.iter().any(|model| model == "not-configured"));
    drop(_profile);
    drop(_home_guard);
    jcode_base::config::Config::invalidate_cache();
}
