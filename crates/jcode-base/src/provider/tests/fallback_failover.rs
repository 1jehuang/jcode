include!("agent_failover.rs");

#[test]
fn test_fallback_sequence_includes_all_providers() {
    assert_eq!(
        MultiProvider::fallback_sequence(ActiveProvider::Claude),
        vec![
            ActiveProvider::Claude,
            ActiveProvider::OpenAI,
            ActiveProvider::Copilot,
            ActiveProvider::Gemini,
            ActiveProvider::Cursor,
            ActiveProvider::Bedrock,
            ActiveProvider::OpenRouter,
        ]
    );
    assert_eq!(
        MultiProvider::fallback_sequence(ActiveProvider::OpenAI),
        vec![
            ActiveProvider::OpenAI,
            ActiveProvider::Claude,
            ActiveProvider::Copilot,
            ActiveProvider::Gemini,
            ActiveProvider::Cursor,
            ActiveProvider::Bedrock,
            ActiveProvider::OpenRouter,
        ]
    );
    assert_eq!(
        MultiProvider::fallback_sequence(ActiveProvider::Copilot),
        vec![
            ActiveProvider::Copilot,
            ActiveProvider::Claude,
            ActiveProvider::OpenAI,
            ActiveProvider::Antigravity,
            ActiveProvider::Gemini,
            ActiveProvider::Cursor,
            ActiveProvider::Bedrock,
            ActiveProvider::OpenRouter,
        ]
    );
    assert_eq!(
        MultiProvider::fallback_sequence(ActiveProvider::Gemini),
        vec![
            ActiveProvider::Gemini,
            ActiveProvider::Claude,
            ActiveProvider::OpenAI,
            ActiveProvider::Antigravity,
            ActiveProvider::Copilot,
            ActiveProvider::Cursor,
            ActiveProvider::Bedrock,
            ActiveProvider::OpenRouter,
        ]
    );
    assert_eq!(
        MultiProvider::fallback_sequence(ActiveProvider::OpenRouter),
        vec![
            ActiveProvider::OpenRouter,
            ActiveProvider::Claude,
            ActiveProvider::OpenAI,
            ActiveProvider::Copilot,
            ActiveProvider::Antigravity,
            ActiveProvider::Gemini,
            ActiveProvider::Cursor,
        ]
    );
}

#[test]
fn test_parse_provider_hint_supports_known_values() {
    assert_eq!(
        MultiProvider::parse_provider_hint("claude"),
        Some(ActiveProvider::Claude)
    );
    assert_eq!(
        MultiProvider::parse_provider_hint("Anthropic"),
        Some(ActiveProvider::Claude)
    );
    assert_eq!(
        MultiProvider::parse_provider_hint("openai"),
        Some(ActiveProvider::OpenAI)
    );
    assert_eq!(
        MultiProvider::parse_provider_hint("copilot"),
        Some(ActiveProvider::Copilot)
    );
    assert_eq!(
        MultiProvider::parse_provider_hint("gemini"),
        Some(ActiveProvider::Gemini)
    );
    assert_eq!(
        MultiProvider::parse_provider_hint("openrouter"),
        Some(ActiveProvider::OpenRouter)
    );
    assert_eq!(
        MultiProvider::parse_provider_hint("cursor"),
        Some(ActiveProvider::Cursor)
    );
}

#[test]
fn test_active_provider_env_only_seeds_sessions_when_explicitly_selected() {
    with_clean_provider_test_env(|| {
        crate::env::set_var("JCODE_ACTIVE_PROVIDER", "openai");
        assert_eq!(MultiProvider::initial_provider_from_env(), None);

        crate::provider::activation::select_initial_runtime_provider_key("openai");
        assert_eq!(
            MultiProvider::initial_provider_from_env(),
            Some(ActiveProvider::OpenAI)
        );

        crate::provider::activation::clear_initial_runtime_provider();
        assert_eq!(MultiProvider::initial_provider_from_env(), None);
    });
}

#[test]
fn test_cursor_models_are_included_in_available_models_display_when_configured() {
    with_clean_provider_test_env(|| {
        let provider = test_multi_provider_with_cursor();
        let models = provider.available_models_display();
        assert!(models.iter().any(|model| model == "composer-2-fast"));
        assert!(models.iter().any(|model| model == "composer-2"));
    });
}

#[test]
fn test_cursor_models_are_included_in_model_routes_when_configured() {
    with_clean_provider_test_env(|| {
        let provider = test_multi_provider_with_cursor();
        let routes = provider.model_routes();
        assert!(routes.iter().any(|route| {
            route.model == "composer-2-fast"
                && route.provider == "Cursor"
                && route.api_method == "cursor"
                && route.available
        }));
    });
}

#[test]
fn test_set_model_switches_to_cursor_for_cursor_models() {
    with_clean_provider_test_env(|| {
        let provider = test_multi_provider_with_cursor();
        *provider.active.write().unwrap() = ActiveProvider::Claude;

        provider
            .set_model("composer-2-fast")
            .expect("cursor model should route to Cursor");

        assert_eq!(provider.active_provider(), ActiveProvider::Cursor);
        assert_eq!(provider.model(), "composer-2-fast");
    });
}

#[test]
fn test_set_model_supports_explicit_cursor_prefix() {
    with_clean_provider_test_env(|| {
        let provider = test_multi_provider_with_cursor();
        *provider.active.write().unwrap() = ActiveProvider::OpenAI;

        provider
            .set_model("cursor:gpt-5")
            .expect("explicit cursor prefix should force Cursor route");

        assert_eq!(provider.active_provider(), ActiveProvider::Cursor);
        assert_eq!(provider.model(), "gpt-5");
    });
}

#[test]
fn test_initial_provider_allows_cross_provider_switch_and_reports_target_credentials() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();
        let provider = MultiProvider {
            anthropic: RwLock::new(None),
            openai: RwLock::new(None),
            copilot_api: RwLock::new(None),
            antigravity: RwLock::new(None),
            gemini: RwLock::new(None),
            cursor: RwLock::new(None),
            bedrock: RwLock::new(None),
            openrouter: RwLock::new(None),
            openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
            active_openai_compatible_profile: RwLock::new(None),
            session_id: RwLock::new(None),
            active: RwLock::new(ActiveProvider::OpenAI),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::OpenAI),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        let err = provider
            .set_model("claude:claude-sonnet-4-6")
            .expect_err("the target provider should report its missing credentials");
        assert!(
            err.to_string().contains("Claude credentials not available"),
            "expected target-provider credential error, got: {}",
            err
        );
    });
}

#[test]
fn test_auto_default_prefers_claude_over_openai_when_both_available() {
    let active = MultiProvider::auto_default_provider(ProviderAvailability {
        openai: true,
        claude: true,
        copilot: false,
        antigravity: false,
        gemini: false,
        cursor: false,
        bedrock: false,
        openrouter: false,
        copilot_premium_zero: false,
    });
    assert_eq!(active, ActiveProvider::Claude);
}

#[test]
fn test_auto_default_prefers_copilot_when_zero_premium_mode_enabled() {
    let active = MultiProvider::auto_default_provider(ProviderAvailability {
        openai: true,
        claude: true,
        copilot: true,
        antigravity: true,
        gemini: true,
        cursor: true,
        bedrock: false,
        openrouter: true,
        copilot_premium_zero: true,
    });
    assert_eq!(active, ActiveProvider::Copilot);
}

#[test]
fn nested_terminal_cause_blocks_account_rotation_and_usage_reset() {
    for cause in [
        jcode_provider_core::recovery::INFERENCE_NO_REPLAY,
        jcode_tool_types::UnknownToolOutcome::MARKER,
    ] {
        let error = anyhow::anyhow!(cause).context("429 Too Many Requests: quota exhausted");
        assert_eq!(
            MultiProvider::classify_failover_error(&error),
            FailoverDecision::None
        );
    }
}

#[test]
fn test_should_failover_on_403_forbidden() {
    let err = anyhow::anyhow!(
        "Copilot token exchange failed (HTTP 403 Forbidden): not accessible by integration"
    );
    assert!(MultiProvider::classify_failover_error(&err).should_failover());
}

#[test]
fn test_should_failover_on_token_exchange_failed() {
    let msg = r#"Copilot token exchange failed (HTTP 403 Forbidden): {"error_details":{"title":"Contact Support"}}"#;
    let err = anyhow::anyhow!("{}", msg);
    assert!(MultiProvider::classify_failover_error(&err).should_failover());
}

#[test]
fn test_should_failover_on_access_denied() {
    let err = anyhow::anyhow!("Access denied: account suspended");
    assert!(MultiProvider::classify_failover_error(&err).should_failover());
}

#[test]
fn test_should_failover_when_status_code_starts_message() {
    let err = anyhow::anyhow!("401 unauthorized");
    assert!(MultiProvider::classify_failover_error(&err).should_failover());
    assert_eq!(
        MultiProvider::classify_failover_error(&err),
        FailoverDecision::RetryAndMarkUnavailable
    );
}

#[test]
fn test_should_not_failover_on_non_independent_status_digits() {
    let err = anyhow::anyhow!("backend returned code 14290");
    assert!(!MultiProvider::classify_failover_error(&err).should_failover());
}

#[test]
fn test_context_limit_error_fails_over_without_marking_provider_unavailable() {
    let err = anyhow::anyhow!("Context length exceeded maximum context window");
    assert!(MultiProvider::classify_failover_error(&err).should_failover());
    assert_eq!(
        MultiProvider::classify_failover_error(&err),
        FailoverDecision::RetryNextProvider
    );
}

#[test]
fn test_should_not_failover_on_generic_error() {
    let err = anyhow::anyhow!("Connection timed out");
    assert!(!MultiProvider::classify_failover_error(&err).should_failover());
}

#[test]
fn test_no_provider_error_mentions_tokens_and_details() {
    let provider = MultiProvider {
        anthropic: RwLock::new(None),
        openai: RwLock::new(None),
        copilot_api: RwLock::new(None),
        antigravity: RwLock::new(None),
        gemini: RwLock::new(None),
        cursor: RwLock::new(None),
        bedrock: RwLock::new(None),
        openrouter: RwLock::new(None),
        openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
        active_openai_compatible_profile: RwLock::new(None),
        session_id: RwLock::new(None),
        active: RwLock::new(ActiveProvider::OpenAI),
        startup_notices: RwLock::new(Vec::new()),
        initial_provider: None,
        catalog_scope: next_catalog_scope(),
        routes_memo: std::sync::Mutex::new(None),
        post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let err = provider.no_provider_available_error(&[
        "OpenAI: rate limited".to_string(),
        "GitHub Copilot: not configured".to_string(),
    ]);
    let text = err.to_string();
    assert!(text.contains("No tokens/providers left"));
    assert!(text.contains("OpenAI: rate limited"));
    assert!(text.contains("GitHub Copilot: not configured"));
}

/// A MultiProvider with no runtime installed on any slot, for exercising the
/// slot-agnostic reporting paths.
fn bare_multi_provider(active: ActiveProvider) -> MultiProvider {
    MultiProvider {
        anthropic: RwLock::new(None),
        openai: RwLock::new(None),
        copilot_api: RwLock::new(None),
        antigravity: RwLock::new(None),
        gemini: RwLock::new(None),
        cursor: RwLock::new(None),
        bedrock: RwLock::new(None),
        openrouter: RwLock::new(None),
        openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
        active_openai_compatible_profile: RwLock::new(None),
        session_id: RwLock::new(None),
        active: RwLock::new(active),
        startup_notices: RwLock::new(Vec::new()),
        initial_provider: None,
        catalog_scope: next_catalog_scope(),
        routes_memo: std::sync::Mutex::new(None),
        post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    }
}

/// The OpenRouter slot is shared by the aggregator and every direct
/// OpenAI-compatible profile, so notes that name the slot describe a provider
/// the user never selected. The profile behind the slot must be named instead.
#[test]
fn test_failover_note_label_names_profile_behind_openrouter_slot() {
    with_clean_provider_test_env(|| {
        let provider = bare_multi_provider(ActiveProvider::OpenRouter);
        assert_eq!(
            provider.failover_note_label(ActiveProvider::OpenRouter),
            "OpenRouter",
            "an empty slot keeps the aggregator label"
        );
        assert_eq!(
            provider.failover_note_label(ActiveProvider::Copilot),
            "GitHub Copilot",
            "other providers keep their own label"
        );
    });

    with_clean_provider_test_env(|| {
        with_env_var("DEEPSEEK_API_KEY", "test-deepseek-key", || {
            let provider = bare_multi_provider(ActiveProvider::OpenAI);
            provider
                .set_model("deepseek:deepseek-v4-flash")
                .expect("compat profile switch should succeed with profile key set");
            assert_eq!(
                provider.active_provider(),
                ActiveProvider::OpenRouter,
                "the profile must be reached through the OpenRouter slot"
            );
            assert_eq!(
                provider.failover_note_label(ActiveProvider::OpenRouter),
                "DeepSeek",
                "the profile behind the slot must be named, not the slot"
            );
        })
    });
}

/// A dead profile is not an Anthropic/OpenAI/Copilot story. The failover order
/// never visits another profile, so saying subscription usage "may be exhausted"
/// sends the user off to check accounts they are not using, while the actual
/// action (switch off the broken profile) goes unmentioned.
#[test]
fn test_no_provider_error_names_active_compat_profile() {
    with_clean_provider_test_env(|| {
        with_env_var("DEEPSEEK_API_KEY", "test-deepseek-key", || {
            let provider = bare_multi_provider(ActiveProvider::OpenAI);
            provider
                .set_model("deepseek:deepseek-v4-flash")
                .expect("compat profile switch should succeed with profile key set");
            let text = provider
                .no_provider_available_error(&[
                    "DeepSeek: OpenAI-compatible chat request failed".to_string()
                ])
                .to_string();
            assert!(
                text.contains("DeepSeek: OpenAI-compatible chat request failed"),
                "the failing note must survive: {text}"
            );
            assert!(
                text.contains(
                    "Automatic failover never switches between OpenAI-compatible endpoints"
                ),
                "the message must say why no other endpoint was tried: {text}"
            );
            assert!(
                text.contains("Switch to another provider or model with `/model`"),
                "the message must give the action that unstucks the turn: {text}"
            );
            assert!(
                !text.contains("GitHub Copilot is not authenticated"),
                "unconfigured subscription providers must not be blamed: {text}"
            );
        })
    });
}

/// The subscription-provider wording stays as-is: there the Anthropic/OpenAI/
/// Copilot story is the right one, and existing scripts match on it.
#[test]
fn test_no_provider_error_keeps_subscription_wording_without_compat_profile() {
    let provider = bare_multi_provider(ActiveProvider::OpenAI);
    let text = provider
        .no_provider_available_error(&["OpenAI: rate limited".to_string()])
        .to_string();
    assert!(
        text.contains("No tokens/providers left"),
        "generic wording preserved: {text}"
    );
    assert!(
        !text.contains("Automatic failover never switches between OpenAI-compatible endpoints"),
        "profile-specific wording must not leak here: {text}"
    );
}

/// Regression for issue #358: after switching to a direct OpenAI-compatible
/// profile (e.g. `minimax:MiniMax-M3`), the OpenRouter slot's configured check
/// must see the *active profile runtime*, not just the real-OpenRouter slot.
/// With no OPENROUTER_API_KEY, the old check reported "not configured" and the
/// failover loop silently rerouted the request to another provider (the user
/// saw an OpenAI token refresh against api.openai.com).
#[test]
fn test_active_compat_profile_counts_as_configured_openrouter_slot() {
    with_clean_provider_test_env(|| {
        with_env_var("DEEPSEEK_API_KEY", "test-deepseek-key", || {
            crate::env::remove_var("OPENROUTER_API_KEY");
            let provider = MultiProvider {
                anthropic: RwLock::new(None),
                openai: RwLock::new(None),
                copilot_api: RwLock::new(None),
                antigravity: RwLock::new(None),
                gemini: RwLock::new(None),
                cursor: RwLock::new(None),
                bedrock: RwLock::new(None),
                openrouter: RwLock::new(None),
                openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
                active_openai_compatible_profile: RwLock::new(None),
                session_id: RwLock::new(None),
                active: RwLock::new(ActiveProvider::OpenRouter),
                startup_notices: RwLock::new(Vec::new()),
                initial_provider: None,
                catalog_scope: next_catalog_scope(),
                routes_memo: std::sync::Mutex::new(None),
                post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            };

            // Activate a direct compat profile exactly like
            // `set_model("deepseek:<model>")` does.
            provider
                .set_model("deepseek:deepseek-v4-flash")
                .expect("compat profile switch should succeed with profile key set");
            assert_eq!(provider.active_provider(), ActiveProvider::OpenRouter);
            assert_eq!(provider.model(), "deepseek-v4-flash");

            // The real OpenRouter slot is still empty...
            assert!(provider.openrouter_provider().is_none());
            // ...but the slot check (used by the dispatch "not configured"
            // precheck) must consider the slot available through the active
            // compat profile runtime. `provider_slot_available` is asserted
            // directly because `provider_is_configured` would reconcile auth
            // from disk and could hot-install a real OpenRouter runtime from
            // ambient developer credentials, masking the regression.
            assert!(
                provider.provider_slot_available(ActiveProvider::OpenRouter),
                "active OpenAI-compatible profile must count as a configured OpenRouter slot"
            );
        })
    });
}

/// Selecting a profile through `default_provider` at startup installs its
/// runtime directly in the OpenRouter slot and leaves the registry slot empty,
/// so a label lookup that only reads the registry still calls the profile
/// "OpenRouter" and blames subscription providers the user never connected.
#[test]
fn test_failover_note_label_names_startup_selected_compat_profile() {
    with_clean_provider_test_env(|| {
        with_env_var("DEEPSEEK_API_KEY", "test-deepseek-key", || {
            crate::config::Config::set_default_model(None, Some("deepseek"))
                .expect("save startup default provider");
            crate::config::invalidate_config_cache();
            let provider =
                MultiProvider::new_with_auth_status(crate::auth::AuthStatus::default());
            assert_eq!(
                provider.active_provider(),
                ActiveProvider::OpenRouter,
                "startup must route the catalog profile through the OpenRouter slot"
            );
            assert_eq!(
                ProviderRegistry::new(&provider).active_compatible_profile_id(),
                None,
                "startup binds the runtime directly, not through the registry slot"
            );
            assert_eq!(
                provider.failover_note_label(ActiveProvider::OpenRouter),
                "DeepSeek",
                "the startup-selected profile must be named, not the shared slot"
            );
            let text = provider
                .no_provider_available_error(&[
                    "DeepSeek: OpenAI-compatible chat request failed".to_string()
                ])
                .to_string();
            assert!(
                text.contains("DeepSeek: OpenAI-compatible chat request failed"),
                "the failing note must survive: {text}"
            );
            assert!(
                !text.contains("GitHub Copilot is not authenticated"),
                "unconnected subscription providers must not be blamed: {text}"
            );
            assert!(
                text.contains("Switch to another provider or model with `/model`"),
                "the message must give the action that unstucks the turn: {text}"
            );
        })
    });
}

/// A named `[providers.<name>]` block selected as the startup default is also
/// bound directly in the slot, and the profile id is the only display name it
/// has.
#[test]
fn test_failover_note_label_names_startup_named_provider_profile() {
    with_clean_provider_test_env(|| {
        let path = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap())
            .join("config.toml");
        std::fs::write(
            &path,
            r#"
[providers.gateway]
type = "openai-compatible"
base_url = "https://gateway.example.com/v1"
auth = "none"
[[providers.gateway.models]]
id = "gpt-5.5"
"#,
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        crate::config::Config::set_default_model(None, Some("gateway"))
            .expect("save startup default provider");
        crate::config::invalidate_config_cache();
        let provider = MultiProvider::new_with_auth_status(crate::auth::AuthStatus::default());
        assert_eq!(provider.active_provider(), ActiveProvider::OpenRouter);
        assert_eq!(
            ProviderRegistry::new(&provider).active_compatible_profile_id(),
            None,
            "startup binds the runtime directly, not through the registry slot"
        );
        assert_eq!(
            provider.failover_note_label(ActiveProvider::OpenRouter),
            "gateway",
            "a named profile has no catalog display name; its id is the label"
        );
    });
}

/// The public aggregator also lives in the shared slot. Its runtime reports no
/// direct-endpoint route parts, so the fallback must keep the `OpenRouter`
/// label instead of inventing an OpenAI-compatible endpoint.
#[test]
fn test_failover_note_label_keeps_aggregator_label_at_startup() {
    with_clean_provider_test_env(|| {
        with_env_var("OPENROUTER_API_KEY", "test-openrouter-key", || {
            crate::config::invalidate_config_cache();
            let provider =
                MultiProvider::new_with_auth_status(crate::auth::AuthStatus::default());
            assert_eq!(provider.active_provider(), ActiveProvider::OpenRouter);
            assert_eq!(
                ProviderRegistry::new(&provider).active_compatible_profile_id(),
                None
            );
            assert_eq!(
                provider.failover_note_label(ActiveProvider::OpenRouter),
                "OpenRouter",
                "the aggregator must keep its own label"
            );
        })
    });
}

/// The jcode subscription runtime shares the slot but is not an
/// OpenAI-compatible profile: its failure must keep the subscription wording
/// rather than be reported as a dead direct endpoint.
#[test]
fn test_failover_note_label_keeps_aggregator_label_for_subscription_runtime() {
    with_clean_provider_test_env(|| {
        with_env_var("JCODE_API_KEY", "test-subscription-key", || {
            crate::subscription_catalog::apply_runtime_env();
            let provider =
                MultiProvider::new_with_auth_status(crate::auth::AuthStatus::default());
            assert_eq!(provider.active_provider(), ActiveProvider::OpenRouter);
            assert_eq!(
                provider.failover_note_label(ActiveProvider::OpenRouter),
                "OpenRouter",
                "the subscription runtime must not be named as a direct endpoint"
            );
            let text = provider
                .no_provider_available_error(&["OpenRouter: request failed".to_string()])
                .to_string();
            assert!(
                text.contains("No tokens/providers left"),
                "subscription wording preserved: {text}"
            );
        })
    });
}
