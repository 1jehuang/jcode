use super::*;

#[test]
fn test_info_widget_local_direct_api_runtime_shows_cost_based_usage() {
    let _guard = crate::storage::lock_test_env();
    let _provider_env = ProviderEnvGuard::clear();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    // Restore on unwind, not only on the success path: a mid-test assertion
    // panic used to leave these vars cleared, poisoning concurrently running
    // auth tests that read the same process env (openrouter/named-profile
    // state) and turning this test into a cross-suite flake source.
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                if let Some(value) = value {
                    crate::env::set_var(key, value);
                } else {
                    crate::env::remove_var(key);
                }
            }
            crate::auth::AuthStatus::invalidate_cache();
        }
    }
    let tracked_env = [
        "JCODE_RUNTIME_PROVIDER",
        "JCODE_OPENROUTER_ALLOW_NO_AUTH",
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_PROVIDER_FEATURES",
        "JCODE_OPENROUTER_TRANSPORT_STATE",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_PROVIDER_PROFILE_NAME",
    ];
    let _restore = RestoreEnv(
        tracked_env
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect(),
    );
    for key in tracked_env {
        crate::env::remove_var(key);
    }

    // Unknown rates are not spend. Give the non-native routes explicit prices.
    let rate = serde_json::json!({"input_usd_per_mtok":1.0, "output_usd_per_mtok":2.0});
    crate::storage::write_json(
        &home.path().join("cache/models_dev_pricing.json"),
        &serde_json::json!({
            "cached_at_unix_secs":u64::MAX,
            "providers":{
                "openrouter":{"anthropic/claude-sonnet-4":rate, "direct-compatible-model":rate},
                "cerebras":{"gpt-oss-120b":rate},
                "amazon-bedrock":{"anthropic.claude-3-5-sonnet-20241022-v2:0":rate}
            }
        }),
    )
    .unwrap();

    let cases = [
        (
            "claude-api",
            "anthropic",
            "claude-sonnet-4-6",
            crate::tui::info_widget::AuthMethod::AnthropicApiKey,
        ),
        (
            "openai-api",
            "openai",
            "gpt-5.4",
            crate::tui::info_widget::AuthMethod::OpenAIApiKey,
        ),
        (
            "openrouter",
            "openrouter",
            "anthropic/claude-sonnet-4",
            crate::tui::info_widget::AuthMethod::OpenRouterApiKey,
        ),
        (
            "openai-compatible",
            "openrouter",
            "direct-compatible-model",
            crate::tui::info_widget::AuthMethod::ApiKey,
        ),
        (
            "openai-compatible",
            "cerebras",
            "gpt-oss-120b",
            crate::tui::info_widget::AuthMethod::ApiKey,
        ),
        (
            "bedrock",
            "bedrock",
            "anthropic.claude-3-5-sonnet-20241022-v2:0",
            crate::tui::info_widget::AuthMethod::ApiKey,
        ),
    ];

    for (runtime_provider, provider_name, model, expected_auth) in cases {
        crate::env::set_var("JCODE_RUNTIME_PROVIDER", runtime_provider);
        crate::env::remove_var("JCODE_OPENROUTER_ALLOW_NO_AUTH");
        crate::auth::AuthStatus::invalidate_cache();

        let mut app = create_named_provider_test_app(provider_name, model);
        app.streaming.streaming_input_tokens = 1_000;
        app.streaming.streaming_output_tokens = 1_000;
        app.token_accounting.total_input_tokens = 12_000;
        app.token_accounting.total_output_tokens = 3_400;
        app.update_cost_impl();

        assert!(
            app.cost.total_cost > 0.0,
            "{runtime_provider} should accrue token cost"
        );

        let data = crate::tui::TuiState::info_widget_data(&app);
        assert_eq!(data.auth_method, expected_auth);
        let usage = data
            .usage_info
            .as_ref()
            .expect("direct API runtime usage info");
        assert_eq!(
            usage.provider,
            crate::tui::info_widget::UsageProvider::CostBased
        );
        assert_eq!(usage.input_tokens, 12_000);
        assert_eq!(usage.output_tokens, 3_400);
        assert!(usage.total_cost > 0.0);
        drop(app);
        assert!(
            !home.path().join("provider_activity.json").exists(),
            "{runtime_provider} clients must not write spend"
        );
    }

    crate::env::set_var("JCODE_RUNTIME_PROVIDER", "jcode");
    crate::env::remove_var("JCODE_OPENROUTER_ALLOW_NO_AUTH");
    let mut app = create_named_provider_test_app("openrouter", "subscription-model");
    app.streaming.streaming_input_tokens = 1_000;
    app.streaming.streaming_output_tokens = 1_000;
    app.token_accounting.total_input_tokens = 12_000;
    app.token_accounting.total_output_tokens = 3_400;
    app.update_cost_impl();
    assert_eq!(app.cost.total_cost, 0.0);

    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::Unknown
    );
    assert!(data.usage_info.is_none());

    crate::env::set_var("JCODE_RUNTIME_PROVIDER", "openai-compatible");
    crate::env::set_var("JCODE_OPENROUTER_ALLOW_NO_AUTH", "1");
    let mut app = create_named_provider_test_app("openrouter", "local-model");
    app.streaming.streaming_input_tokens = 1_000;
    app.streaming.streaming_output_tokens = 1_000;
    app.token_accounting.total_input_tokens = 12_000;
    app.token_accounting.total_output_tokens = 3_400;
    app.update_cost_impl();
    assert_eq!(app.cost.total_cost, 0.0);

    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::Unknown
    );
    assert!(data.usage_info.is_none());
}
