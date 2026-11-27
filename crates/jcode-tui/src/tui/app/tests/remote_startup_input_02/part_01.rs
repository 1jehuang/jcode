#[test]
fn test_model_picker_cursor_models_have_cursor_route() {
    let mut app = create_test_app();
    configure_test_remote_models_with_cursor(&mut app);

    app.open_model_picker();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("model picker should be open");

    let composer_entry = picker
        .entries
        .iter()
        .find(|m| m.name == "composer-2-fast")
        .expect("composer-2-fast should be in picker");

    assert!(
        composer_entry
            .options
            .iter()
            .any(|r| r.api_method == "cursor"),
        "composer-2-fast should have a cursor route, got: {:?}",
        composer_entry.options
    );
}

#[test]
fn test_model_picker_cursor_selection_prefixes_model() {
    let mut app = create_test_app();
    configure_test_remote_models_with_cursor(&mut app);

    app.open_model_picker();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("model picker should be open");

    let composer_idx = picker
        .entries
        .iter()
        .position(|m| m.name == "composer-2-fast")
        .expect("composer-2-fast should be in picker");

    let filtered_pos = picker
        .filtered
        .iter()
        .position(|&i| i == composer_idx)
        .expect("composer-2-fast should be in filtered list");

    app.inline_interactive_state.as_mut().unwrap().selected = filtered_pos;

    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();

    assert_eq!(
        app.pending_model_switch.as_deref(),
        Some("cursor:composer-2-fast")
    );
    assert!(app.inline_interactive_state.is_none());
}

#[test]
fn test_model_picker_bedrock_selection_prefixes_model() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_available_entries = vec!["amazon.nova-pro-v1:0".to_string()];
    app.remote_model_options = vec![crate::provider::ModelRoute {
        model: "amazon.nova-pro-v1:0".to_string(),
        provider: "AWS Bedrock".to_string(),
        api_method: "bedrock".to_string(),
        available: true,
        detail: String::new(),
        usage: None,
        cheapness: None,
    }];

    app.open_model_picker();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("model picker should be open");
    let model_idx = picker
        .entries
        .iter()
        .position(|m| m.name == "amazon.nova-pro-v1:0")
        .expect("Bedrock model should be in picker");
    let filtered_pos = picker
        .filtered
        .iter()
        .position(|&i| i == model_idx)
        .expect("Bedrock model should be in filtered list");

    app.inline_interactive_state.as_mut().unwrap().selected = filtered_pos;
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();

    assert_eq!(
        app.pending_model_switch.as_deref(),
        Some("bedrock:amazon.nova-pro-v1:0")
    );
    assert!(app.inline_interactive_state.is_none());
}

#[test]
fn test_model_picker_bedrock_arn_selection_prefixes_model() {
    let mut app = create_test_app();
    app.is_remote = true;
    let model = "arn:aws:bedrock:us-east-2:302154194530:inference-profile/us.deepseek.r1-v1:0";
    app.remote_available_entries = vec![model.to_string()];
    app.remote_model_options = vec![crate::provider::ModelRoute {
        model: model.to_string(),
        provider: "AWS Bedrock".to_string(),
        api_method: "bedrock".to_string(),
        available: true,
        detail: String::new(),
        usage: None,
        cheapness: None,
    }];

    app.open_model_picker();

    let picker = app
        .inline_interactive_state
        .as_ref()
        .expect("model picker should be open");
    let model_idx = picker
        .entries
        .iter()
        .position(|m| m.name == model)
        .expect("Bedrock ARN should be in picker");
    let filtered_pos = picker
        .filtered
        .iter()
        .position(|&i| i == model_idx)
        .expect("Bedrock ARN should be in filtered list");

    app.inline_interactive_state.as_mut().unwrap().selected = filtered_pos;
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();

    let expected = format!("bedrock:{model}");
    assert_eq!(app.pending_model_switch.as_deref(), Some(expected.as_str()));
    assert!(app.inline_interactive_state.is_none());
}

#[test]
fn test_remote_fallback_bedrock_arn_does_not_create_openrouter_route() {
    let mut app = create_test_app();
    app.is_remote = true;
    let model = "arn:aws:bedrock:us-east-2:302154194530:inference-profile/us.deepseek.r1-v1:0";
    app.remote_available_entries = vec![model.to_string()];
    app.remote_model_options.clear();

    let routes = app.build_remote_model_routes_fallback();

    assert!(routes.iter().any(|route| {
        route.model == model && route.api_method == "bedrock" && route.provider == "AWS Bedrock"
    }));
    assert!(
        !routes
            .iter()
            .any(|route| route.model == model && route.api_method == "openrouter")
    );
}

#[test]
fn test_remote_placeholder_only_openai_routes_are_replaced_with_real_routes() {
    // A poisoned persisted catalog can pin OpenAI models to placeholder
    // "remote-catalog" routes (provider "OpenAI", detail "refreshing route
    // details…"). Opening the picker must re-synthesize the model's real
    // routes (OpenAI OAuth/API key) instead of showing the placeholder as
    // the only option.
    with_temp_jcode_home(|| {
        crate::env::set_var("OPENAI_API_KEY", "sk-test-openai-key");
        crate::auth::AuthStatus::invalidate_cache();

        let model = "gpt-5.5";
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_available_entries = vec![model.to_string()];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: model.to_string(),
            provider: "OpenAI".to_string(),
            api_method: "remote-catalog".to_string(),
            available: true,
            detail: "refreshing route details…".to_string(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();

        crate::env::remove_var("OPENAI_API_KEY");
        crate::auth::AuthStatus::invalidate_cache();

        assert!(
            app.remote_model_options.iter().any(|route| {
                route.model == model
                    && crate::provider::ModelRouteApiMethod::parse(&route.api_method)
                        .is_openai_credential_route()
            }),
            "expected a real OpenAI credential route for {model}, got {:?}",
            app.remote_model_options
        );
    });
}

#[test]
fn test_remote_hydrated_catalog_restores_missing_direct_bedrock_route() {
    with_temp_jcode_home(|| {
        let previous_enable = std::env::var_os("JCODE_BEDROCK_ENABLE");
        crate::env::set_var("JCODE_BEDROCK_ENABLE", "1");
        crate::auth::AuthStatus::invalidate_cache();

        let model = "amazon.nova-pro-v1:0";
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_available_entries = vec![model.to_string()];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: model.to_string(),
            provider: "OpenAI".to_string(),
            api_method: "remote-catalog".to_string(),
            available: true,
            detail: "compacted route snapshot".to_string(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();

        match previous_enable {
            Some(value) => crate::env::set_var("JCODE_BEDROCK_ENABLE", value),
            None => crate::env::remove_var("JCODE_BEDROCK_ENABLE"),
        }
        crate::auth::AuthStatus::invalidate_cache();

        assert!(app.remote_model_options.iter().any(|route| {
            route.model == model
                && route.provider == "AWS Bedrock"
                && route.api_method == "bedrock"
                && route.available
        }));
        assert!(app.remote_model_options.iter().any(|route| {
            route.model == model
                && route.provider == "OpenAI"
                && route.api_method == "remote-catalog"
        }));
    });
}

#[test]
fn test_remote_current_fpt_live_model_uses_fpt_route_not_copilot_without_cache() {
    with_temp_jcode_home(|| {
        crate::env::set_var("FPT_API_KEY", "test-fpt-key");

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("FPT AI Marketplace".to_string());
        app.remote_available_entries = vec!["GLM-5.1".to_string()];
        app.remote_model_options.clear();

        let routes = app.build_remote_model_routes_fallback();

        assert!(
            routes.iter().any(|route| {
                route.model == "GLM-5.1"
                    && route.provider == "FPT AI Marketplace"
                    && route.api_method == "openai-compatible:fpt"
            }),
            "FPT current-provider live model should use FPT route, got {routes:?}"
        );
        assert!(
            !routes
                .iter()
                .any(|route| route.model == "GLM-5.1" && route.api_method == "copilot"),
            "FPT current-provider live model must not be guessed as Copilot: {routes:?}"
        );

        crate::env::remove_var("FPT_API_KEY");
    });
}

#[test]
fn test_remote_fallback_claude_model_gets_api_key_route_without_oauth() {
    // A newly released Claude model can reach the picker via the names-only
    // catalog fallback (oversized route frames are downgraded to model names).
    // With only ANTHROPIC_API_KEY configured, the fallback must synthesize a
    // claude-api route; previously it only ever emitted claude-oauth routes.
    with_temp_jcode_home(|| {
        crate::env::set_var("ANTHROPIC_API_KEY", "sk-ant-test-key");
        crate::auth::AuthStatus::invalidate_cache();

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_available_entries = vec!["claude-fable-5".to_string()];
        app.remote_model_options.clear();

        let routes = app.build_remote_model_routes_fallback();

        assert!(
            routes.iter().any(|route| {
                route.model == "claude-fable-5"
                    && route.provider == "Anthropic"
                    && route.api_method == "claude-api"
                    && route.available
            }),
            "claude model with only an API key should get a claude-api fallback route, got {routes:?}"
        );

        crate::env::remove_var("ANTHROPIC_API_KEY");
        crate::auth::AuthStatus::invalidate_cache();
    });
}

#[test]
fn test_remote_cached_oauth_only_claude_route_gains_api_key_route_in_picker() {
    struct AnthropicApiKeyGuard(Option<String>);

    impl Drop for AnthropicApiKeyGuard {
        fn drop(&mut self) {
            if let Some(value) = self.0.take() {
                crate::env::set_var("ANTHROPIC_API_KEY", value);
            } else {
                crate::env::remove_var("ANTHROPIC_API_KEY");
            }
            crate::auth::AuthStatus::invalidate_cache();
        }
    }

    // A stale persisted catalog can carry an OAuth-only route for a newly
    // released Claude model. When an Anthropic API key is configured, opening
    // the picker must add the claude-api route instead of trusting the stale
    // single-route cache forever.
    with_temp_jcode_home(|| {
        let _api_key_guard = AnthropicApiKeyGuard(std::env::var("ANTHROPIC_API_KEY").ok());
        crate::env::set_var("ANTHROPIC_API_KEY", "sk-ant-test-key");
        crate::auth::AuthStatus::invalidate_cache();

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_available_entries = vec!["claude-fable-5".to_string()];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: "claude-fable-5".to_string(),
            provider: "Anthropic".to_string(),
            api_method: "claude-oauth".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("model picker should be open");
        let fable_entries = picker
            .entries
            .iter()
            .filter(|entry| {
                entry.name == "claude-fable-5" || entry.name.starts_with("claude-fable-5 (")
            })
            .collect::<Vec<_>>();
        assert!(!fable_entries.is_empty(), "fable should be in the picker");
        assert!(
            fable_entries.iter().any(|entry| entry
                .options
                .iter()
                .any(|option| option.api_method == "claude-api" && option.available)),
            "stale oauth-only cached route should be augmented with claude-api, got {:?}",
            fable_entries
        );
    });
}

#[test]
fn test_remote_jcode_subscription_catalog_is_not_augmented_with_local_auth_routes() {
    with_temp_jcode_home(|| {
        let previous_anthropic_key = std::env::var_os("ANTHROPIC_API_KEY");
        crate::env::set_var("ANTHROPIC_API_KEY", "sk-ant-test-key");
        crate::auth::AuthStatus::invalidate_cache();

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name =
            Some(crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string());
        app.remote_available_entries = vec![
            "claude-opus-4-8".to_string(),
            "gpt-5.5".to_string(),
            "gpt-5.6-sol".to_string(),
        ];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: "claude-opus-4-8".to_string(),
            provider: "Anthropic".to_string(),
            api_method: "claude-api".to_string(),
            available: true,
            detail: "stale cached route".to_string(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();

        match previous_anthropic_key {
            Some(value) => crate::env::set_var("ANTHROPIC_API_KEY", value),
            None => crate::env::remove_var("ANTHROPIC_API_KEY"),
        }
        crate::auth::AuthStatus::invalidate_cache();

        let expected = crate::subscription_catalog::curated_models()
            .iter()
            .filter(|model| crate::subscription_catalog::JcodeTier::Plus.allows(model.min_tier))
            .map(|model| model.id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            expected,
            std::collections::BTreeSet::from([
                "claude-opus-5-5",
                "claude-sonnet-5-5",
                "claude-sonnet-4-6",
                "claude-haiku-5-5",
                "gpt-6.1-sol",
            ])
        );
        assert_eq!(app.remote_model_options.len(), expected.len());
        assert!(app.remote_model_options.iter().all(|route| {
            route.provider == crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                && route.api_method == crate::subscription_catalog::JCODE_ROUTE_API_METHOD
                && route.available
        }));
        assert_eq!(
            app.remote_model_options
                .iter()
                .map(|route| route.model.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            expected
        );
    });
}

#[test]
fn test_remote_mixed_catalog_keeps_jcode_subscription_separate_from_other_providers() {
    // The route count asserted here depends on `AuthStatus::check_fast()`,
    // which reads real credentials from the environment. Without isolation the
    // test observes whatever auth state a concurrently running test happens to
    // have set, so it intermittently found extra provider routes (20 not 5).
    // `with_temp_jcode_home` takes the shared env lock and points auth at an
    // empty home, which is what the sibling subscription-catalog test already
    // does for exactly this reason.
    with_temp_jcode_home(|| {
        crate::auth::AuthStatus::invalidate_cache();
        clear_persisted_test_ui_state();
        crate::tui::ui::clear_test_render_state_for_tests();

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("Claude".to_string());
        app.remote_available_entries = vec![
            "claude-fable-5".to_string(),
            "claude-opus-4-8".to_string(),
            "gpt-5.5".to_string(),
            "gpt-5.6-sol".to_string(),
            "deepseek/deepseek-v4-pro".to_string(),
        ];
        app.remote_model_options = vec![
            crate::provider::ModelRoute {
                model: "claude-fable-5".to_string(),
                provider: "Anthropic".to_string(),
                api_method: "claude-oauth".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "claude-opus-4-8".to_string(),
                provider: crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
                api_method: crate::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string(),
                available: true,
                detail: "managed subscription route".to_string(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-5.5".to_string(),
                provider: crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
                api_method: crate::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string(),
                available: true,
                detail: "managed subscription route".to_string(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-5.6-sol".to_string(),
                provider: crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
                api_method: crate::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string(),
                available: true,
                detail: "managed subscription route".to_string(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "deepseek/deepseek-v4-pro".to_string(),
                provider: "auto".to_string(),
                api_method: "openrouter".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
        ];

        app.open_model_picker();

        assert_eq!(app.remote_model_options.len(), 5);
        let jcode_routes = app
            .remote_model_options
            .iter()
            .filter(|route| {
                route.provider == crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                    && route.api_method == crate::subscription_catalog::JCODE_ROUTE_API_METHOD
            })
            .collect::<Vec<_>>();
        assert_eq!(jcode_routes.len(), 3);
        assert_eq!(
            jcode_routes
                .iter()
                .map(|route| route.model.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from(["claude-opus-4-8", "gpt-5.5", "gpt-5.6-sol",])
        );
        assert!(app.remote_model_options.iter().any(|route| {
            route.model == "claude-fable-5"
                && route.provider == "Anthropic"
                && route.api_method == "claude-oauth"
        }));
        assert!(app.remote_model_options.iter().any(|route| {
            route.model == "deepseek/deepseek-v4-pro"
                && route.provider == "auto"
                && route.api_method == "openrouter"
        }));
        assert!(app.remote_model_options.iter().all(|route| {
            route.provider != crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                || matches!(
                    route.model.as_str(),
                    "claude-opus-4-8" | "gpt-5.5" | "gpt-5.6-sol"
                )
        }));
    });
}

#[test]
fn test_remote_hydrated_catalog_adds_entitled_jcode_subscription_routes() {
    with_temp_jcode_home(|| {
        let previous_key = std::env::var_os(crate::subscription_catalog::JCODE_API_KEY_ENV);
        let previous_tier = std::env::var_os(crate::subscription_catalog::JCODE_TIER_ENV);
        crate::env::set_var(
            crate::subscription_catalog::JCODE_API_KEY_ENV,
            "jcode_test_subscription_key",
        );
        crate::env::set_var(crate::subscription_catalog::JCODE_TIER_ENV, "plus");

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_available_entries = vec![
            "claude-fable-5".to_string(),
            "claude-opus-4-8".to_string(),
            "gpt-5.5".to_string(),
            "gpt-5.6-sol".to_string(),
            "deepseek/deepseek-v4-pro".to_string(),
        ];
        app.remote_model_options = vec![
            crate::provider::ModelRoute {
                model: "claude-opus-4-8".to_string(),
                provider: "Anthropic".to_string(),
                api_method: "claude-api".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-5.5".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openai-oauth".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-5.6-sol".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openai-oauth".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "deepseek/deepseek-v4-pro".to_string(),
                provider: "auto".to_string(),
                api_method: "openrouter".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
        ];

        app.open_model_picker();

        match previous_key {
            Some(value) => {
                crate::env::set_var(crate::subscription_catalog::JCODE_API_KEY_ENV, value)
            }
            None => crate::env::remove_var(crate::subscription_catalog::JCODE_API_KEY_ENV),
        }
        match previous_tier {
            Some(value) => crate::env::set_var(crate::subscription_catalog::JCODE_TIER_ENV, value),
            None => crate::env::remove_var(crate::subscription_catalog::JCODE_TIER_ENV),
        }

        let jcode_routes = app
            .remote_model_options
            .iter()
            .filter(|route| {
                route.provider == crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                    && route.api_method == crate::subscription_catalog::JCODE_ROUTE_API_METHOD
            })
            .collect::<Vec<_>>();
        let expected = crate::subscription_catalog::curated_models()
            .iter()
            .filter(|model| crate::subscription_catalog::JcodeTier::Plus.allows(model.min_tier))
            .map(|model| model.id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(jcode_routes.len(), expected.len());
        assert_eq!(
            jcode_routes
                .iter()
                .map(|route| route.model.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            expected
        );
        assert!(app.remote_model_options.iter().any(|route| {
            route.model == "claude-opus-4-8"
                && route.provider == "Anthropic"
                && route.api_method == "claude-api"
        }));
        assert!(app.remote_model_options.iter().any(|route| {
            route.model == "deepseek/deepseek-v4-pro"
                && route.provider == "auto"
                && route.api_method == "openrouter"
        }));
        assert!(app.remote_model_options.iter().all(|route| {
            route.provider != crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                || crate::subscription_catalog::find_curated_model(&route.model).is_some_and(
                    |model| crate::subscription_catalog::JcodeTier::Plus.allows(model.min_tier),
                )
        }));
    });
}

#[test]
fn test_remote_non_jcode_catalog_repairs_poisoned_all_jcode_routes() {
    with_temp_jcode_home(|| {
        let previous_tier = std::env::var_os(crate::subscription_catalog::JCODE_TIER_ENV);
        crate::env::set_var(crate::subscription_catalog::JCODE_TIER_ENV, "plus");

        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_available_entries = vec![
            "claude-haiku-5-5".to_string(),
            "claude-opus-5-5".to_string(),
            "claude-sonnet-5-5".to_string(),
            "gpt-6.1-sol".to_string(),
            "deepseek/deepseek-v4-pro".to_string(),
        ];
        app.remote_model_options = app
            .remote_available_entries
            .iter()
            .map(|model| crate::provider::ModelRoute {
                model: model.clone(),
                provider: crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
                api_method: crate::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string(),
                available: true,
                detail: "poisoned version 1 cache".to_string(),
                usage: None,
                cheapness: None,
            })
            .collect();

        app.open_model_picker();

        match previous_tier {
            Some(value) => crate::env::set_var(crate::subscription_catalog::JCODE_TIER_ENV, value),
            None => crate::env::remove_var(crate::subscription_catalog::JCODE_TIER_ENV),
        }

        let jcode_routes = app
            .remote_model_options
            .iter()
            .filter(|route| {
                route.provider == crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                    && route.api_method == crate::subscription_catalog::JCODE_ROUTE_API_METHOD
            })
            .collect::<Vec<_>>();
        assert_eq!(
            jcode_routes
                .iter()
                .map(|route| route.model.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([
                "claude-opus-5-5",
                "claude-haiku-5-5",
                "claude-sonnet-5-5",
                "gpt-6.1-sol",
            ])
        );
        assert!(app.remote_model_options.iter().any(|route| {
            route.model == "deepseek/deepseek-v4-pro"
                && route.provider != crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
        }));
        assert!(app.remote_model_options.iter().all(|route| {
            route.provider != crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
                || matches!(
                    route.model.as_str(),
                    "claude-haiku-5-5" | "claude-opus-5-5" | "claude-sonnet-5-5" | "gpt-6.1-sol"
                )
        }));
    });
}

#[test]
fn test_model_picker_ctrl_b_bedrock_selection_saves_bedrock_default() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_available_entries = vec!["amazon.nova-pro-v1:0".to_string()];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: "amazon.nova-pro-v1:0".to_string(),
            provider: "AWS Bedrock".to_string(),
            api_method: "bedrock".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();

        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("model picker should be open");
        let model_idx = picker
            .entries
            .iter()
            .position(|m| m.name == "amazon.nova-pro-v1:0")
            .expect("Bedrock model should be in picker");
        let filtered_pos = picker
            .filtered
            .iter()
            .position(|&i| i == model_idx)
            .expect("Bedrock model should be in filtered list");
        app.inline_interactive_state.as_mut().unwrap().selected = filtered_pos;

        // Ctrl+O replaced Ctrl+B so the picker no longer steals tmux's prefix.
        app.handle_key(KeyCode::Char('o'), KeyModifiers::CONTROL)
            .unwrap();

        let cfg = crate::config::Config::load();
        assert_eq!(
            cfg.provider.default_model.as_deref(),
            Some("bedrock:amazon.nova-pro-v1:0")
        );
        assert_eq!(cfg.provider.default_provider.as_deref(), Some("bedrock"));
    });
}

#[test]
fn test_handle_key_cursor_movement() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('c'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.cursor_pos(), 3);

    app.handle_key(KeyCode::Left, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.cursor_pos(), 2);

    app.handle_key(KeyCode::Home, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.cursor_pos(), 0);

    app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
    assert_eq!(app.cursor_pos(), 3);
}

#[test]
fn test_handle_key_ctrl_word_movement_and_delete() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.cursor_pos(), "hello world ".len());

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Right, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.cursor_pos(), "hello world ".len());

    app.handle_key(KeyCode::Backspace, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "hello again");
    assert_eq!(app.cursor_pos(), "hello ".len());
}

#[test]
fn test_handle_key_ctrl_backspace_csi_u_char_fallback_deletes_word() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Char('\u{8}'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello world ");
    assert_eq!(app.cursor_pos(), "hello world ".len());
}

#[test]
fn test_handle_key_super_backspace_deletes_previous_word() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    app.handle_key(KeyCode::Backspace, KeyModifiers::SUPER)
        .unwrap();

    // Cmd+Backspace deletes the previous word, leaving the cursor at the new boundary.
    assert_eq!(app.input(), "hello again");
    assert_eq!(app.cursor_pos(), "hello ".len());
}

#[test]
fn test_handle_key_super_delete_aliases_delete_previous_word() {
    for code in [KeyCode::Delete, KeyCode::Char('\u{7f}')] {
        let mut app = create_test_app();
        app.set_input_for_test("hello world again");

        app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
            .unwrap();
        app.handle_key(code, KeyModifiers::SUPER).unwrap();

        assert_eq!(app.input(), "hello again");
        assert_eq!(app.cursor_pos(), "hello ".len());
    }
}

#[test]
fn test_handle_key_alt_delete_aliases_delete_previous_word() {
    for code in [KeyCode::Backspace, KeyCode::Delete, KeyCode::Char('\u{7f}')] {
        let mut app = create_test_app();
        app.set_input_for_test("hello world again");

        app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
            .unwrap();
        app.handle_key(code, KeyModifiers::ALT).unwrap();

        assert_eq!(app.input(), "hello again");
        assert_eq!(app.cursor_pos(), "hello ".len());
    }
}

#[test]
fn test_remote_super_backspace_deletes_previous_word() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    rt.block_on(app.handle_remote_key(KeyCode::Backspace, KeyModifiers::SUPER, &mut remote))
        .unwrap();

    assert_eq!(app.input(), "hello again");
    assert_eq!(app.cursor_pos(), "hello ".len());
}

#[test]
fn test_handle_key_ctrl_k_deletes_to_end() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    app.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello world ");
    assert_eq!(app.cursor_pos(), "hello world ".len());
}

#[test]
fn test_handle_key_super_left_right_move_to_edges() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world");

    if cfg!(target_os = "macos") {
        // On macOS, Cmd+Left/Right default to effort cycling, so the cursor
        // must NOT move; Home/End still jump to the edges.
        let before = app.cursor_pos();
        app.handle_key(KeyCode::Left, KeyModifiers::SUPER).unwrap();
        assert_eq!(app.cursor_pos(), before);

        app.handle_key(KeyCode::Home, KeyModifiers::empty())
            .unwrap();
        assert_eq!(app.cursor_pos(), 0);

        app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
        assert_eq!(app.cursor_pos(), "hello world".len());
    } else {
        app.handle_key(KeyCode::Left, KeyModifiers::SUPER).unwrap();
        assert_eq!(app.cursor_pos(), 0);

        app.handle_key(KeyCode::Right, KeyModifiers::SUPER).unwrap();
        assert_eq!(app.cursor_pos(), "hello world".len());
    }
}

#[test]
fn test_handle_key_alt_left_right_move_by_word() {
    // On non-macOS platforms Alt+Left/Right default to effort cycling, so the
    // word-move behavior only applies where Cmd+Left/Right own effort cycling.
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut app = create_test_app();
    app.set_input_for_test("hello world");

    app.handle_key(KeyCode::Left, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Left, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), 0);

    // Forward lands at the start of the next word, matching Alt+F.
    app.handle_key(KeyCode::Right, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Right, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), "hello world".len());
}

#[test]
fn test_handle_key_super_z_undoes_input_change() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();

    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);
}

#[test]
fn test_korean_typing_undo_groups_contiguous_syllables() {
    let mut app = create_test_app();
    for syllable in ['가', '나', '다'] {
        app.handle_key(KeyCode::Char(syllable), KeyModifiers::empty())
            .unwrap();
    }
    assert_eq!(app.input(), "가나다");
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);

    input::handle_text_input(&mut app, "가");
    input::handle_text_input(&mut app, "나다");
    assert_eq!(app.input(), "가나다");
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "");
}

#[test]
fn test_typing_undo_preserves_space_and_cursor_edit_boundaries() {
    let mut app = create_test_app();
    for c in ['가', '나', ' ', '다'] {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "가나 ");
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "가나");
    app.handle_key(KeyCode::Left, KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('다'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "가나");
}

#[test]
fn test_typing_undo_does_not_merge_paste_or_later_burst() {
    let mut app = create_test_app();
    app.handle_key(KeyCode::Char('가'), KeyModifiers::empty())
        .unwrap();
    input::insert_input_text(&mut app, "붙여넣기");
    app.handle_key(KeyCode::Char('나'), KeyModifiers::empty())
        .unwrap();
    app.undo_input_change();
    assert_eq!(app.input(), "가붙여넣기");
    app.undo_input_change();
    assert_eq!(app.input(), "가");

    app.input_typing_undo = Some((Instant::now() - Duration::from_secs(2), app.cursor_pos()));
    app.handle_key(KeyCode::Char('다'), KeyModifiers::empty())
        .unwrap();
    app.undo_input_change();
    assert_eq!(app.input(), "가");
}

#[test]
fn test_picker_swallowed_space_starts_new_typing_undo_step() {
    let mut app = create_test_app();
    for c in "/model".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    assert_eq!(app.input(), "/model ");
    app.handle_key(KeyCode::Char(' '), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('g'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input(), "/model g");
    app.undo_input_change();
    assert_eq!(app.input(), "/model ");
}

#[test]
fn test_handle_key_ctrl_h_does_not_insert_text() {
    let mut app = create_test_app();
    app.set_input_for_test("hello");

    app.handle_key(KeyCode::Char('h'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello");
    assert_eq!(app.cursor_pos(), "hello".len());
}

#[test]
fn test_handle_key_escape_clears_input() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.input(), "test");

    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();

    assert!(app.input().is_empty());
    assert_eq!(app.cursor_pos(), 0);
    assert_eq!(
        app.status_notice(),
        Some("Input cleared - Ctrl+Z to restore".to_string())
    );
}

#[test]
fn test_handle_key_ctrl_z_restores_escaped_input() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "test");
    assert_eq!(app.cursor_pos(), 4);
    assert_eq!(app.status_notice(), Some("↶ Input restored".to_string()));
}

#[test]
fn test_handle_key_ctrl_z_undoes_typing() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('c'), KeyModifiers::empty())
        .unwrap();

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);
}

#[test]
fn test_handle_key_ctrl_u_clears_input() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();

    app.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL)
        .unwrap();

    assert!(app.input().is_empty());
    assert_eq!(app.cursor_pos(), 0);
}

#[test]
fn test_submit_input_adds_message() {
    let mut app = create_test_app();

    // Type and submit
    app.handle_key(KeyCode::Char('h'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('i'), KeyModifiers::empty())
        .unwrap();
    app.submit_input();

    // Check message was added to display
    assert_eq!(app.display_messages().len(), 1);
    assert_eq!(app.display_messages()[0].role, "user");
    assert_eq!(app.display_messages()[0].content, "hi");

    // Check processing state
    assert!(app.is_processing());
    assert!(app.pending_turn);
    assert!(app.session_save_pending);
    assert!(matches!(app.status(), ProcessingStatus::Sending));
    assert!(app.elapsed().is_some());

    // Input should be cleared
    assert!(app.input().is_empty());
}

#[test]
fn test_submit_input_commits_pending_streaming_assistant_text_before_user_message() {
    let mut app = create_test_app();
    app.display_messages.push(DisplayMessage::tool(
        "file contents",
        crate::message::ToolCall {
            id: "tool_read".to_string(),
            name: "read".to_string(),
            input: serde_json::json!({"file_path": "src/main.rs"}),
            intent: None,
            thought_signature: None,
        },
    ));
    app.bump_display_messages_version();
    app.streaming.streaming_text = "Here is the final paragraph".to_string();
    // Mirror the real streaming caller: append any paced chunk the buffer reveals.
    // The paced StreamBuffer may reveal part of the text immediately, so commit
    // (below) must still flush the remainder.
    let ops = app.stream_buffer.push_text(" that was still buffered.");
    app.apply_stream_ops(ops);

    app.input = "follow up".to_string();
    app.cursor_pos = app.input.len();
    app.submit_input();

    assert_eq!(app.display_messages().len(), 3);
    assert_eq!(app.display_messages()[0].role, "tool");
    assert_eq!(app.display_messages()[1].role, "assistant");
    assert_eq!(
        app.display_messages()[1].content,
        "Here is the final paragraph that was still buffered."
    );
    assert_eq!(app.display_messages()[2].role, "user");
    assert_eq!(app.display_messages()[2].content, "follow up");
    assert!(app.streaming_text().is_empty());
    assert!(app.stream_buffer.is_empty());
}

#[test]
fn test_queue_message_while_processing() {
    let mut app = create_test_app();
    app.queue_mode = true;

    // Simulate processing state
    app.is_processing = true;

    // Type a message
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();

    // Press Enter should queue, not submit
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.queued_count(), 1);
    assert!(app.input().is_empty());

    // Queued messages are stored in queued_messages, not display_messages
    assert_eq!(app.queued_messages()[0], "test");
    assert!(app.display_messages().is_empty());
}

#[test]
fn test_ctrl_tab_toggles_queue_mode() {
    let mut app = create_test_app();

    assert!(!app.queue_mode);

    app.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.queue_mode);

    app.handle_key(KeyCode::Char('t'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(!app.queue_mode);
}

#[test]
fn test_auto_poke_starts_enabled_by_default() {
    // Hold the shared env lock with a clean home so a concurrent test that
    // saves `features.auto_poke = false` cannot leak into this app's config.
    with_temp_jcode_home(|| {
        let app = create_test_app();

        assert!(app.auto_poke_incomplete_todos);
    });
}

#[test]
fn test_ctrl_p_toggles_auto_poke_locally() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();

        assert!(app.auto_poke_incomplete_todos);

        app.handle_key(KeyCode::Char('p'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(!app.auto_poke_incomplete_todos);
        assert_eq!(app.status_notice(), Some("Poke: OFF".to_string()));

        app.handle_key(KeyCode::Char('p'), KeyModifiers::CONTROL)
            .unwrap();
        assert!(app.auto_poke_incomplete_todos);
        assert_eq!(app.status_notice(), Some("Poke: ON".to_string()));
        assert!(app.display_messages().iter().any(|msg| {
            msg.content
                .contains("Auto-poke enabled. Nothing unfinished right now")
        }));
    });
}

#[test]
fn test_transfer_command_queues_pause_while_processing_locally() {
    let mut app = create_test_app();
    app.is_processing = true;

    super::commands::handle_transfer_command_local(&mut app);

    assert!(app.pending_transfer_request);
    let pause_message = super::commands::transfer_pause_message();
    assert_eq!(
        app.interleave_message.as_deref(),
        Some(pause_message.as_str())
    );
    assert_eq!(
        app.status_notice(),
        Some("Transfer queued after current turn".to_string())
    );
}

#[test]
fn test_create_transfer_session_from_parent_copies_todos_and_uses_compacted_context_only() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.session.working_dir = Some("/tmp".to_string());
        app.session.model = Some("test-model".to_string());
        app.session.provider_key = Some("test-provider".to_string());
        app.session.system_prompt = Some("custom transfer prompt".to_string());
        app.session.messages.push(crate::session::StoredMessage {
            id: "msg-1".to_string(),
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "full transcript should not be copied".to_string(),
                cache_control: None,
            }]
            .into(),
            display_role: None,
            timestamp: None,
            tool_duration_ms: None,
            token_usage: None,
        });
        let transfer_compaction = crate::session::StoredCompactionState {
            summary_text: "Compacted handoff summary".to_string(),
            openai_encrypted_content: None,
            covers_up_to_turn: 1,
            original_turn_count: 1,
            compacted_count: 0,
        };
        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                lane_after: None,
                lane_owner: None,
                stage: None,
                details: None,
                group: None,
                id: "todo-1".to_string(),
                content: "Carry this forward".to_string(),
                status: "pending".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: None,
                completion_confidence: None,
                confidence_history: Vec::new(),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: vec!["parent-build-task".to_string()],
            }],
        )
        .expect("save todos");

        let (child_id, _) = super::commands::create_transfer_session_from_parent(
            &app.session.id,
            &app.session,
            Some(transfer_compaction.clone()),
        )
        .expect("create transfer session");
        let child = crate::session::Session::load(&child_id).expect("load child session");
        let child_todos = crate::todo::load_todos(&child_id).expect("load child todos");

        assert_eq!(child.parent_id.as_deref(), Some(app.session.id.as_str()));
        assert!(child.messages.is_empty());
        assert_eq!(child.compaction.as_deref(), Some(&transfer_compaction));
        assert_eq!(child.model.as_deref(), Some("test-model"));
        assert_eq!(child.provider_key.as_deref(), Some("test-provider"));
        assert_eq!(child.system_prompt, app.session.system_prompt);
        assert_eq!(child.working_dir.as_deref(), Some("/tmp"));
        assert_eq!(child_todos.len(), 1);
        assert_eq!(child_todos[0].content, "Carry this forward");
        assert!(child_todos[0].waiting_on.is_empty());
        assert_eq!(
            crate::todo::load_todos(&app.session.id).unwrap()[0].waiting_on,
            ["parent-build-task"]
        );
        for prompt in [None, Some("")] {
            app.session.system_prompt = prompt.map(str::to_string);
            let (child_id, _) = super::commands::create_transfer_session_from_parent(
                &app.session.id,
                &app.session,
                None,
            )
            .expect("create transfer session with optional prompt");
            let child = crate::session::Session::load(&child_id).expect("load child session");
            assert_eq!(child.system_prompt, app.session.system_prompt);
        }
    });
}

#[test]
fn test_shift_enter_inserts_newline() {
    let mut app = create_test_app();
    app.is_processing = true;

    app.handle_key(KeyCode::Char('h'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::SHIFT).unwrap();
    app.handle_key(KeyCode::Char('i'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.input(), "h\ni");
    assert_eq!(app.queued_count(), 0);
    assert_eq!(app.interleave_message.as_deref(), None);
}

#[test]
fn test_alt_enter_inserts_newline() {
    let mut app = create_test_app();
    app.is_processing = true;

    app.handle_key(KeyCode::Char('h'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::ALT).unwrap();
    app.handle_key(KeyCode::Char('i'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.input(), "h\ni");
    assert_eq!(app.queued_count(), 0);
    assert_eq!(app.interleave_message.as_deref(), None);
}
#[test]
fn test_ctrl_enter_opposite_send_mode() {
    let mut app = create_test_app();
    app.is_processing = true;

    // Default immediate mode: Ctrl+Enter should queue
    app.handle_key(KeyCode::Char('h'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('i'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.queued_count(), 1);
    assert_eq!(app.interleave_message.as_deref(), None);
    assert!(app.input().is_empty());

    // Queue mode: Ctrl+Enter should interleave (sets interleave_message, not queued)
    app.queue_mode = true;
    app.handle_key(KeyCode::Char('y'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('o'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::CONTROL)
        .unwrap();

    // Interleave now sets interleave_message instead of adding to queue
    assert_eq!(app.queued_count(), 1); // Still just "hi" in queue
    assert_eq!(app.interleave_message.as_deref(), Some("yo")); // "yo" is for interleave
}

#[test]
fn test_cmd_enter_opposite_send_mode() {
    let mut app = create_test_app();
    app.is_processing = true;

    // Default immediate mode: Cmd+Enter should queue, matching Ctrl+Enter
    app.handle_key(KeyCode::Char('h'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('i'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::SUPER).unwrap();

    assert_eq!(app.queued_count(), 1);
    assert_eq!(app.interleave_message.as_deref(), None);
    assert!(app.input().is_empty());

    // Queue mode: Cmd+Enter should interleave (sets interleave_message, not queued)
    app.queue_mode = true;
    app.handle_key(KeyCode::Char('y'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('o'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::SUPER).unwrap();

    assert_eq!(app.queued_count(), 1); // Still just "hi" in queue
    assert_eq!(app.interleave_message.as_deref(), Some("yo")); // "yo" is for interleave
}

#[test]
fn test_typing_during_processing() {
    let mut app = create_test_app();
    app.is_processing = true;

    // Should still be able to type
    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('c'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.input(), "abc");
}

#[test]
fn test_ctrl_c_requests_cancel_while_processing() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.interleave_message = Some("queued interrupt".to_string());
    app.pending_soft_interrupts
        .push("pending soft interrupt".to_string());

    app.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .unwrap();

    assert!(app.cancel_requested);
    assert!(app.interleave_message.is_none());
    assert!(app.pending_soft_interrupts.is_empty());
    assert_eq!(app.status_notice(), Some("Interrupting...".to_string()));
}

#[test]
fn test_escape_interrupt_disables_auto_poke_while_processing() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.auto_poke_incomplete_todos = true;
    app.queued_messages
        .push(super::commands::build_poke_message(&[
            crate::todo::TodoItem {
                lane_after: None,
                lane_owner: None,
                stage: None,
                details: None,
                group: None,
                id: "todo-1".to_string(),
                content: "keep going".to_string(),
                status: "pending".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: None,
                completion_confidence: None,
                confidence_history: Vec::new(),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
            },
        ]));

    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();

    assert!(app.cancel_requested);
    assert!(!app.auto_poke_incomplete_todos);
    assert!(app.queued_messages.is_empty());
    assert_eq!(
        app.status_notice(),
        Some("Interrupting... Auto-poke OFF".to_string())
    );
}

#[test]
fn test_ctrl_c_still_arms_quit_when_idle() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .unwrap();

    assert!(!app.cancel_requested);
    assert!(app.quit_pending.is_some());
    assert_eq!(
        app.status_notice(),
        Some("Press Ctrl+C again to quit".to_string())
    );
}

#[test]
fn test_ctrl_x_cuts_entire_input_line_to_clipboard() {
    let mut app = create_test_app();
    app.input = "hello world".to_string();
    app.cursor_pos = 5;

    let copied = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let copied_for_closure = copied.clone();

    let cut = super::input::cut_input_line_to_clipboard_with(&mut app, |text| {
        *copied_for_closure.lock().unwrap() = text.to_string();
        true
    });

    assert!(cut);
    assert_eq!(&*copied.lock().unwrap(), "hello world");
    assert!(app.input().is_empty());
    assert_eq!(app.cursor_pos(), 0);
    assert_eq!(app.status_notice(), Some("✂ Cut input line".to_string()));

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "hello world");
    assert_eq!(app.cursor_pos(), 5);
}

#[test]
fn test_ctrl_x_preserves_input_when_clipboard_copy_fails() {
    let mut app = create_test_app();
    app.input = "hello world".to_string();
    app.cursor_pos = 5;

    let cut = super::input::cut_input_line_to_clipboard_with(&mut app, |_text| false);

    assert!(!cut);
    assert_eq!(app.input(), "hello world");
    assert_eq!(app.cursor_pos(), 5);
    assert_eq!(
        app.status_notice(),
        Some("Failed to copy input line".to_string())
    );
}

#[test]
fn test_ctrl_a_keeps_home_behavior_when_input_present() {
    let mut app = create_test_app();
    app.input = "hello world".to_string();
    app.cursor_pos = app.input.len();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello world");
    assert_eq!(app.cursor_pos(), 0);
}

#[test]
fn test_retrieve_pending_message_edits_queued_message() {
    let mut app = create_test_app();
    app.queue_mode = true;
    app.is_processing = true;

    // Type and queue a message
    app.handle_key(KeyCode::Char('h'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('l'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('l'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('o'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.queued_count(), 1);
    assert!(app.input().is_empty());

    app.handle_key(KeyCode::Up, KeyModifiers::CONTROL).unwrap();

    assert_eq!(app.queued_count(), 0);
    assert_eq!(app.input(), "hello");
    assert_eq!(app.cursor_pos(), 5); // Cursor at end
}

#[test]
fn test_retrieve_pending_message_with_alt_and_super_up() {
    // Ctrl+Up, Alt(Option)+Up and Cmd(Super)+Up must all recall a queued message
    // so the gesture works regardless of which modifier the terminal forwards.
    // Alt+Up only recalls when the speed-tier keys are unbound.
    for modifier in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SUPER,
    ] {
        let mut app = create_test_app();
        app.speed_switch_keys = crate::tui::keybind::SpeedSwitchKeys::default();
        app.queue_mode = true;
        app.is_processing = true;

        for c in "hello".chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
                .unwrap();
        }
        app.handle_key(KeyCode::Enter, KeyModifiers::empty())
            .unwrap();

        assert_eq!(app.queued_count(), 1, "modifier {modifier:?}");
        assert!(app.input().is_empty(), "modifier {modifier:?}");

        app.handle_key(KeyCode::Up, modifier).unwrap();

        assert_eq!(app.queued_count(), 0, "modifier {modifier:?}");
        assert_eq!(app.input(), "hello", "modifier {modifier:?}");
        assert_eq!(app.cursor_pos(), 5, "modifier {modifier:?}");
    }
}

#[test]
fn test_alt_up_down_cycle_speed_tier_by_default() {
    use crate::tui::TuiState as _;
    let mut app = create_test_app();
    app.speed_switch_keys = crate::tui::keybind::SpeedSwitchKeys {
        increase: Some(crate::tui::keybind::KeyBinding {
            code: KeyCode::Up,
            modifiers: KeyModifiers::ALT,
        }),
        decrease: Some(crate::tui::keybind::KeyBinding {
            code: KeyCode::Down,
            modifiers: KeyModifiers::ALT,
        }),
    };
    app.set_input_for_test("draft");

    app.handle_key(KeyCode::Up, KeyModifiers::ALT).unwrap();

    // The speed key is consumed: no history recall, draft untouched, and a
    // speed notice (or an availability notice for the mock provider) shows.
    assert_eq!(app.input(), "draft");
    let notice = app.status_notice().unwrap_or_default();
    assert!(notice.starts_with("Speed"), "unexpected notice: {notice}");

    app.handle_key(KeyCode::Down, KeyModifiers::ALT).unwrap();
    assert_eq!(app.input(), "draft");
    let notice = app.status_notice().unwrap_or_default();
    assert!(notice.starts_with("Speed"), "unexpected notice: {notice}");
}

#[test]
fn test_local_speed_cycle_walks_standard_fast_ultrafast_and_clamps() {
    use crate::tui::TuiState as _;
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    #[derive(Clone)]
    struct UltraMock(
        StdArc<StdMutex<Option<String>>>,
        &'static str,
        Vec<&'static str>,
    );

    #[async_trait::async_trait]
    impl Provider for UltraMock {
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            unimplemented!("UltraMock")
        }
        fn name(&self) -> &str {
            "openai"
        }
        fn model(&self) -> String {
            self.1.to_string()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
        fn available_service_tiers(&self) -> Vec<&'static str> {
            self.2.clone()
        }
        fn service_tier(&self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
        fn set_service_tier(&self, tier: &str) -> anyhow::Result<()> {
            *self.0.lock().unwrap() = match tier {
                "off" => None,
                other => Some(other.to_string()),
            };
            Ok(())
        }
    }

    for model in ["gpt-6-astra", "gpt-6.1-sol"] {
        let tier = StdArc::new(StdMutex::new(None));
        let provider: Arc<dyn Provider> = Arc::new(UltraMock(
            tier.clone(),
            model,
            vec!["priority", "ultrafast", "flex"],
        ));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
        let mut app = App::new_for_test_harness(provider, registry);
        app.speed_switch_keys = crate::tui::keybind::SpeedSwitchKeys {
            increase: Some(crate::tui::keybind::KeyBinding {
                code: KeyCode::Up,
                modifiers: KeyModifiers::ALT,
            }),
            decrease: Some(crate::tui::keybind::KeyBinding {
                code: KeyCode::Down,
                modifiers: KeyModifiers::ALT,
            }),
        };

        let press = |app: &mut App, code| {
            app.handle_key(code, KeyModifiers::ALT).unwrap();
            (
                tier.lock().unwrap().clone(),
                app.status_notice().unwrap_or_default(),
            )
        };

        assert_eq!(
            press(&mut app, KeyCode::Up),
            (Some("priority".into()), "Speed: Fast ○●○".into())
        );
        assert_eq!(
            press(&mut app, KeyCode::Up),
            (Some("ultrafast".into()), "Speed: Ultrafast ○○●".into())
        );
        assert_eq!(
            press(&mut app, KeyCode::Up),
            (
                Some("ultrafast".into()),
                "Speed: Ultrafast ○○● (already at max)".into()
            )
        );
        assert_eq!(
            press(&mut app, KeyCode::Down),
            (Some("priority".into()), "Speed: Fast ○●○".into())
        );
        assert_eq!(
            press(&mut app, KeyCode::Down),
            (None, "Speed: Standard ●○○".into())
        );
        assert_eq!(
            press(&mut app, KeyCode::Down),
            (None, "Speed: Standard ●○○ (already at min)".into())
        );

        for (available, expected) in [(vec!["priority", "flex"], Some("priority")), (vec![], None)]
        {
            *tier.lock().unwrap() = None;
            app.provider = Arc::new(UltraMock(tier.clone(), model, available));
            app.handle_key(KeyCode::Up, KeyModifiers::ALT).unwrap();
            app.handle_key(KeyCode::Up, KeyModifiers::ALT).unwrap();
            assert_eq!(tier.lock().unwrap().as_deref(), expected);
        }
    }
}

#[test]
fn test_remote_speed_capabilities_skip_unavailable_rungs() {
    use tokio::io::AsyncBufReadExt;
    let rt = tokio::runtime::Runtime::new().unwrap();
    for (tiers, current, label) in [
        (
            vec!["priority".into(), "flex".into()],
            Some("priority"),
            "Fast",
        ),
        (vec![], None, "Standard"),
    ] {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("openai".into());
        app.remote_provider_model = Some("gpt-6-astra".into());
        app.remote_available_service_tiers = Some(tiers);
        app.remote_service_tier = current.map(str::to_string);
        app.speed_switch_keys = crate::tui::keybind::SpeedSwitchKeys {
            increase: Some(crate::tui::keybind::KeyBinding {
                code: KeyCode::Up,
                modifiers: KeyModifiers::ALT,
            }),
            decrease: None,
        };
        rt.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let peer = remote.take_dummy_peer().unwrap();
            let mut reader = tokio::io::BufReader::new(peer);
            app.handle_remote_key(KeyCode::Up, KeyModifiers::ALT, &mut remote)
                .await
                .unwrap();
            let notice = app.status_notice().unwrap();
            assert!(
                notice.contains(label) && notice.contains("already at max"),
                "{notice}"
            );
            let mut line = String::new();
            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(20),
                    reader.read_line(&mut line)
                )
                .await
                .is_err()
            );
        });
    }
}

#[test]
fn test_remote_alt_up_sends_next_speed_tier_over_the_wire() {
    use tokio::io::AsyncBufReadExt;

    let rt = tokio::runtime::Runtime::new().unwrap();
    for model in ["gpt-6-astra", "gpt-6.1-sol"] {
        for (current, expected) in [(None, "priority"), (Some("priority"), "ultrafast")] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.remote_provider_name = Some("openai".to_string());
            app.remote_provider_model = Some(model.to_string());
            app.remote_service_tier = current.map(str::to_string);
            app.speed_switch_keys = crate::tui::keybind::SpeedSwitchKeys {
                increase: Some(crate::tui::keybind::KeyBinding {
                    code: KeyCode::Up,
                    modifiers: KeyModifiers::ALT,
                }),
                decrease: None,
            };
            rt.block_on(async {
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                let peer = remote.take_dummy_peer().unwrap();
                let mut reader = tokio::io::BufReader::new(peer);
                app.handle_remote_key(KeyCode::Up, KeyModifiers::ALT, &mut remote)
                    .await
                    .unwrap();
                assert_eq!(app.remote_service_tier.as_deref(), current);
                assert_eq!(
                    app.status_notice(),
                    Some(format!(
                        "Speed: {} requested (waiting for server)",
                        service_tier_display_label(expected)
                    ))
                );
                let mut line = String::new();
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    reader.read_line(&mut line),
                )
                .await
                .expect("speed key must send a wire request")
                .unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["type"], "set_service_tier", "request: {line}");
                assert_eq!(
                    request["service_tier"], expected,
                    "model: {model}, request: {line}"
                );
            });
        }
    }
}

#[test]
fn test_retrieve_pending_message_prefers_pending_interleave_for_editing() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.queue_mode = false; // Enter=interleave, Ctrl+Enter=queue

    for c in "urgent".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();

    for c in "later".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    app.handle_key(KeyCode::Enter, KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.interleave_message.as_deref(), Some("urgent"));
    assert_eq!(app.queued_count(), 1);

    app.retrieve_pending_message_for_edit();

    assert_eq!(app.input(), "urgent\n\nlater");
    assert_eq!(app.interleave_message.as_deref(), None);
    assert_eq!(app.queued_count(), 0);
}

#[test]
fn test_send_action_modes() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.queue_mode = false;

    assert_eq!(app.send_action(false), SendAction::Interleave);
    assert_eq!(app.send_action(true), SendAction::Queue);

    app.queue_mode = true;
    assert_eq!(app.send_action(false), SendAction::Queue);
    assert_eq!(app.send_action(true), SendAction::Interleave);

    app.is_processing = false;
    assert_eq!(app.send_action(false), SendAction::Submit);
}

#[test]
fn test_interleave_submission_preserves_pending_images() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.queue_mode = false;
    app.input = "[image 1] describe this".to_string();
    app.cursor_pos = app.input.len();
    let images = vec![("image/png".to_string(), "ZmFrZQ==".to_string())];
    app.pending_images = images.clone();

    assert!(input::handle_enter(&mut app));

    assert_eq!(
        app.interleave_message.as_deref(),
        Some("[image 1] describe this")
    );
    assert_eq!(app.interleave_images, images);
    assert!(app.pending_images.is_empty());
}

#[test]
fn test_send_action_submits_bang_commands_while_processing() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.input = "!pwd".to_string();

    assert_eq!(app.send_action(false), SendAction::Submit);
    assert_eq!(app.send_action(true), SendAction::Submit);
}

#[test]
fn test_handle_input_shell_completed_renders_markdown_blocks() {
    let mut app = create_test_app();
    let event = BusEvent::InputShellCompleted(InputShellCompleted {
        session_id: app.session.id.clone(),
        result: crate::message::InputShellResult {
            command: "ls -la".to_string(),
            cwd: Some("/tmp/project".to_string()),
            output: "Cargo.toml\nsrc\n".to_string(),
            exit_code: Some(0),
            duration_ms: 42,
            truncated: false,
            failed_to_start: false,
        },
    });

    super::local::handle_bus_event(&mut app, Ok(event));

    let rendered = app.display_messages().last().expect("shell result message");
    assert_eq!(rendered.role, "system");
    assert!(rendered.content.contains("Shell command"));
    assert!(rendered.content.contains("ls -la"));
    assert!(rendered.content.contains("Cargo.toml"));
    assert_eq!(
        app.status_notice(),
        Some("Shell command completed".to_string())
    );
}

fn select_test_picker_route(app: &mut App, model: &str, method: &str) {
    let picker = app.inline_interactive_state.as_mut().unwrap();
    picker.selected = picker.filtered.iter().position(|&index| {
        let row = &picker.entries[index];
        row.name == model && row.active_option().is_some_and(|route| route.api_method == method)
    }).expect("expected filtered route");
}

#[test]
fn test_model_picker_two_step_keeps_routes_unique_and_confirms_only_after_enter() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models_with_openai_recommendations(&mut app);
        let extra = crate::provider::ModelRoute {
            model: "gpt-5.5".into(), provider: "OpenRouter".into(), api_method: "openrouter".into(),
            available: true, detail: String::new(), usage: None, cheapness: None,
        };
        app.remote_model_options.extend([extra.clone(), extra]);
        app.open_model_picker();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.entries.iter().filter(|e| e.name == "gpt-5.5").count(), 2);
        assert!(picker.entries.iter().all(|e| e.effort.is_none()));
        select_test_picker_route(&mut app, "gpt-5.5", "openai-oauth");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        let query = app.pending_model_effort_query().unwrap();
        assert_eq!(query.runtime_key, jcode_provider_core::RuntimeKey::OpenAIOAuth);
        assert_eq!(query.model, "gpt-5.5");
        assert!(app.pending_route_selection.is_none());
        app.mark_model_effort_query_sent(12);
        assert!(app.finish_model_effort_options(Some(12), jcode_provider_core::RouteReasoningOptions::new(["minimal", "medium", "high", "swarm"], Some("medium"))));
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.kind, crate::tui::PickerKind::Effort);
        assert_eq!(picker.entries.iter().filter_map(|e| e.effort.as_deref()).collect::<Vec<_>>(), ["minimal", "medium", "high"]);
        assert!(picker.entries[picker.selected].is_default);
        app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        assert!(app.inline_interactive_state.is_none());
        assert_eq!(app.pending_route_selection.as_ref(), Some(&query));
        assert_eq!(app.pending_reasoning_effort.as_deref(), Some("high"));

        // Remember the route's selection across new TUI state and don't reuse
        // it for a different provider carrying the same model ID.
        let mut reopened = create_test_app();
        configure_test_remote_models_with_openai_recommendations(&mut reopened);
        reopened.open_model_picker();
        select_test_picker_route(&mut reopened, "gpt-5.5", "openai-oauth");
        reopened.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        reopened.finish_model_effort_options(None, jcode_provider_core::RouteReasoningOptions::new(["minimal", "medium", "high"], Some("medium")));
        let picker = reopened.inline_interactive_state.as_ref().unwrap();
        assert_eq!(picker.entries[picker.selected].effort.as_deref(), Some("high"));
        assert!(picker.entries[1].is_default);
    });
}

#[test]
fn test_model_picker_effort_escape_preserves_filter_and_ignores_stale_reply() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models_with_openai_recommendations(&mut app);
        app.open_model_picker();
        for c in "gpt-5.5".chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::NONE).unwrap();
        }
        select_test_picker_route(&mut app, "gpt-5.5", "openai-oauth");
        let before = app.inline_interactive_state.as_ref().unwrap().clone();
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        app.mark_model_effort_query_sent(31);
        app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(!app.finish_model_effort_options(Some(31), Default::default()));
        let after = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(after.kind, before.kind);
        assert_eq!(after.filter, before.filter);
        assert_eq!(after.filtered, before.filtered);
        assert_eq!(after.selected, before.selected);
        assert!(app.pending_route_selection.is_none());
        assert!(app.pending_reasoning_effort.is_none());
    });
}

#[test]
fn test_model_picker_plain_selection_stages_no_effort_in_remote_mode() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models_with_openai_recommendations(&mut app);
        app.remote_model_options.push(crate::provider::ModelRoute {
            model: "claude-opus-4-8".into(), provider: "Copilot".into(), api_method: "copilot".into(),
            available: true, detail: String::new(), usage: None, cheapness: None,
        });
        app.open_model_picker();
        select_test_picker_route(&mut app, "claude-opus-4-8", "copilot");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        assert!(app.finish_model_effort_options(None, Default::default()));
        assert!(app.inline_interactive_state.is_none());
        assert!(app.pending_reasoning_effort.is_none());
        assert_eq!(app.pending_route_selection.unwrap().runtime_key, jcode_provider_core::RuntimeKey::Copilot);
    });
}

#[test]
fn test_model_picker_hides_unavailable_from_auto_selection_and_preserves_legacy_usage() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_provider_model = Some("unrelated".to_string());
        app.remote_available_entries = vec!["gpt-6-alpha".to_string(), "gpt-6-beta".to_string()];
        app.remote_model_options = vec![
            crate::provider::ModelRoute {
                model: "gpt-6-alpha".into(),
                provider: "OpenAI".into(),
                api_method: "openai-oauth".into(),
                available: false,
                detail: "not logged in".into(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-6-beta".into(),
                provider: "OpenAI".into(),
                api_method: "openai-oauth".into(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
        ];

        // Seed legacy effort-qualified usage for both models.
        let usage_path = crate::storage::app_config_dir()
            .unwrap()
            .join("model_picker_usage.json");
        std::fs::create_dir_all(usage_path.parent().unwrap()).unwrap();
        std::fs::write(
            &usage_path,
            serde_json::json!({
                "version": 1,
                "selections": {
                    "gpt-6-alpha\u{1f}OpenAI\u{1f}openai-oauth\u{1f}high": {
                        "count": 5,
                        "last_selected_unix_secs": 100
                    },
                    "gpt-6-beta\u{1f}OpenAI\u{1f}openai-oauth\u{1f}medium": {
                        "count": 2,
                        "last_selected_unix_secs": 100
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        app.open_model_picker();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        let alpha = picker.entries.iter().find(|e| e.name == "gpt-6-alpha").unwrap();
        let beta = picker.entries.iter().find(|e| e.name == "gpt-6-beta").unwrap();
        assert_eq!(alpha.usage_score, 550);
        assert_eq!(beta.usage_score, 250);
        // Unavailable model sorted first due to usage, but initial automatic
        // selection must land on the first available model instead.
        let selected_entry = &picker.entries[picker.filtered[picker.selected]];
        assert!(selected_entry.active_option().unwrap().available);
        assert_eq!(selected_entry.name, "gpt-6-beta");

        // Filtering must also avoid automatically selecting an unavailable entry
        // when an available match exists.
        for c in "gpt-6".chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::NONE).unwrap();
        }
        let picker = app.inline_interactive_state.as_ref().unwrap();
        let selected_after_filter = &picker.entries[picker.filtered[picker.selected]];
        assert!(selected_after_filter.active_option().unwrap().available);
        assert_eq!(selected_after_filter.name, "gpt-6-beta");
    });
}

#[test]
fn test_model_picker_antigravity_collapses_variants_and_expands_for_agents() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("Antigravity".to_string());
        app.remote_provider_model = Some("gemini-4-neon-low".to_string());
        app.remote_available_entries = vec![
            "gemini-4-neon-low".to_string(),
            "gemini-4-neon-medium".to_string(),
            "gemini-4-neon-high".to_string(),
        ];
        app.remote_model_options = vec![
            crate::provider::ModelRoute {
                model: "gemini-4-neon-low".into(),
                provider: "Antigravity".into(),
                api_method: "https".into(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gemini-4-neon-medium".into(),
                provider: "Antigravity".into(),
                api_method: "https".into(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gemini-4-neon-high".into(),
                provider: "Antigravity".into(),
                api_method: "https".into(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
        ];

        app.open_model_picker();
        let picker = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(
            picker
                .entries
                .iter()
                .filter(|e| e.name.starts_with("gemini-4-neon"))
                .count(),
            1,
            "Antigravity effort suffixes must collapse into a single Step 1 row"
        );

        select_test_picker_route(&mut app, "gemini-4-neon", "https");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();

        // Step 2 opens immediately without waiting on remote GetRouteReasoning.
        let step2 = app.inline_interactive_state.as_ref().unwrap();
        assert_eq!(step2.kind, crate::tui::PickerKind::Effort);
        assert!(app.pending_model_effort_query().is_none());
        assert_eq!(
            step2
                .entries
                .iter()
                .filter_map(|e| e.effort.as_deref())
                .collect::<Vec<_>>(),
            ["low", "medium", "high"]
        );
        assert!(step2.entries[0].is_default);
        assert!(step2.entries[0].is_current);

        // Navigate with End / j / k and confirm `high`.
        app.handle_key(KeyCode::End, KeyModifiers::NONE).unwrap();
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        assert!(app.inline_interactive_state.is_none());
        assert_eq!(
            app.pending_route_selection.as_ref().map(|r| r.model.as_str()),
            Some("gemini-4-neon-high")
        );
        assert!(app.pending_reasoning_effort.is_none());

        // Agent assignment picker expands collapsed variants back to exact model IDs.
        app.open_agent_model_picker(crate::tui::AgentModelTarget::Swarm);
        let agent_picker = app.inline_interactive_state.as_ref().unwrap();
        for variant in [
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
        ] {
            assert!(
                agent_picker.entries.iter().any(|e| e.name == variant),
                "expected {variant} in /agents picker"
            );
        }
    });
}

#[test]
fn test_model_picker_single_effort_skips_step2_and_applies_effort() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        configure_test_remote_models_with_openai_recommendations(&mut app);
        app.open_model_picker();
        select_test_picker_route(&mut app, "gpt-5.5", "openai-oauth");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        assert!(app.finish_model_effort_options(
            None,
            jcode_provider_core::RouteReasoningOptions::new(["high"], None),
        ));
        assert!(app.inline_interactive_state.is_none());
        assert_eq!(app.pending_reasoning_effort.as_deref(), Some("high"));
        assert!(app.pending_route_selection.is_some());
    });
}

#[test]
fn test_model_switch_notice_omits_placeholder_route_details() {
    // Selecting a model whose chosen row is a placeholder ("remote-catalog")
    // must not advertise a bogus provider/method or the "refreshing route
    // details…" text; those describe a catalog still being refreshed.
    with_temp_jcode_home(|| {
        let model = "placeholder-only-model";
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("Some Server".to_string());
        app.remote_provider_model = Some("other-model".to_string());
        app.remote_available_entries = vec![model.to_string()];
        app.remote_model_options = vec![crate::provider::ModelRoute {
            model: model.to_string(),
            provider: "Some Server".to_string(),
            api_method: "remote-catalog".to_string(),
            available: true,
            detail: "refreshing route details…".to_string(),
            usage: None,
            cheapness: None,
        }];

        app.open_model_picker();
        // Placeholder-only entries also get real routes synthesized, so locate
        // the entry/option pair that is still the placeholder and pick it.
        let (entry_idx, option_idx) = {
            let picker = app
                .inline_interactive_state
                .as_ref()
                .expect("model picker should be open");
            picker
                .entries
                .iter()
                .enumerate()
                .find_map(|(entry_idx, entry)| {
                    entry
                        .options
                        .iter()
                        .position(|route| route.api_method == "remote-catalog")
                        .map(|option_idx| (entry_idx, option_idx))
                })
                .expect("a placeholder route option should be present")
        };
        let filtered_pos = app
            .inline_interactive_state
            .as_ref()
            .unwrap()
            .filtered
            .iter()
            .position(|&i| i == entry_idx)
            .expect("placeholder entry should be in the filtered list");
        {
            let picker = app.inline_interactive_state.as_mut().unwrap();
            picker.selected = filtered_pos;
            picker.entries[entry_idx].selected_option = option_idx;
        }

        app.handle_key(KeyCode::Enter, KeyModifiers::empty())
            .unwrap();

        let notice = app
            .status_notice
            .as_ref()
            .map(|(text, _)| text.clone())
            .expect("a model switch notice should be set");
        assert!(!notice.contains("remote-catalog"), "got {notice}");
        assert!(!notice.contains("refreshing route details"), "got {notice}");
        assert!(notice.starts_with("Model → "), "got {notice}");
        assert!(!notice.contains(" via "), "got {notice}");
    });
}

include!("catalog_refresh.rs");

#[path = "part_01_additional_tests.rs"]
mod additional_test_model_picker_copilot_selection_prefixes_model;
