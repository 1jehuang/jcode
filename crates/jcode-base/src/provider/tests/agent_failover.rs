fn agent_failover_set_default_model(model: &str) -> anyhow::Result<()> {
    crate::config::Config::set_default_model_only((!model.trim().is_empty()).then_some(model))
}

fn agent_failover_catalog(provider: &MultiProvider, routes: Vec<ModelRoute>) {
    *provider.routes_memo.lock().unwrap() = Some(Arc::new(RoutesMemoEntry {
        built_at: std::time::Instant::now(),
        scope_key: provider.routes_memo_key(),
        auth_generation: pricing::auth_pricing_generation(),
        catalog_generation: catalog_generation(),
        listable_models: listable_model_names_from_routes(&routes),
        routes,
    }));
}

fn agent_failover_fixture(models: &[&str]) -> MultiProvider {
    crate::env::set_var("OPENAI_API_KEY", "sk-test-failover");
    let provider = test_multi_provider_with_openai();
    let source = test_anthropic_runtime();
    source.set_credential_mode(CredentialMode::OAuth).unwrap();
    source.set_oauth_account(Some("claude-otter")).unwrap();
    *provider.anthropic.write().unwrap() = Some(source);
    *provider.active.write().unwrap() = ActiveProvider::Claude;
    crate::auth::account_pool::AccountPool {
        members: vec!["claude:claude-otter".into(), "openai-api".into()],
        excluded: vec![],
        ..Default::default()
    }
    .save()
    .unwrap();
    agent_failover_catalog(
        &provider,
        models
            .iter()
            .map(|model| build_openai_api_key_route(model, true, ""))
            .collect(),
    );
    provider
}

fn agent_failover_target(provider: &MultiProvider, tokens: usize, reason: &str) -> Option<String> {
    // Changing the configured default bumps the config generation, which is
    // part of the memo key. Re-key the fixture catalog so the test keeps
    // measuring its own routes instead of the real built-in catalog.
    let routes = provider
        .routes_memo
        .lock()
        .unwrap()
        .as_ref()
        .map(|entry| entry.routes.clone());
    if let Some(routes) = routes {
        agent_failover_catalog(provider, routes);
    }
    provider
        .cross_provider_pool_prompt(
            ActiveProvider::Claude,
            ActiveProvider::OpenAI,
            reason.into(),
            tokens.saturating_mul(4),
            tokens,
        )
        .and_then(|prompt| prompt.target_route)
}

#[test]
fn automatic_reset_request_routes_first_for_live_and_cached_failures() {
    for cached in [false, true] {
        for split in [false, true] {
            with_clean_provider_test_env(|| {
                enter_test_runtime().block_on(async {
                    let mut config = crate::config::Config::load();
                    config.provider.openai_auto_banked_reset = true;
                    config.save().unwrap();
                    let (provider, attempts, _cleanup) =
                        account_routing_fixture(&[("openai-otter", "usage exhausted")]);
                    if cached {
                        models::record_provider_unavailable_for_account_label(
                            "openai",
                            Some("openai-otter"),
                            "usage exhausted",
                        );
                    }
                    let result = if split {
                        provider
                            .complete_split(&[], &[], "static", "dynamic", None)
                            .await
                    } else {
                        provider.complete(&[], &[], "system", None).await
                    };
                    let error = result
                        .err()
                        .expect("alternate route must precede reset spending");
                    let prompt = parse_failover_prompt_message(&error.to_string())
                        .expect("preserve exact structured prompt");
                    assert_eq!(
                        prompt.target_route.as_deref(),
                        Some("openai-oauth@openai-fox:gpt-5.4")
                    );
                    assert!(prompt.reason.starts_with("usage exhausted"));
                    assert!(
                        !prompt.reason.contains("[jcode-provider-failover]"),
                        "do not nest a routing prompt"
                    );
                    assert_eq!(attempts.lock().unwrap().len(), usize::from(!cached));
                    assert_eq!(
                        auth::codex::active_account_label().as_deref(),
                        Some("openai-otter")
                    );
                });
            });
        }
    }
}

#[test]
fn automatic_reset_defers_to_ready_pool_route_before_any_redemption() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let mut config = crate::config::Config::load();
        config.provider.anthropic_auto_fable_reset = true;
        config.save().unwrap();
        let provider = agent_failover_fixture(&["gpt-5.4"]);
        let error = rt
            .block_on(provider.try_auto_banked_reset(
                ActiveProvider::Claude,
                "usage exhausted",
                &[],
                &[],
                CompletionMode::Unified { system: "" },
            ))
            .err()
            .expect("ready alternate must route, not redeem");
        assert!(error.to_string().contains("openai-api:gpt-5.4"));
        assert!(
            models::provider_unavailability_detail_for_account_label(
                "claude",
                Some("claude-otter"),
            )
            .is_some(),
            "failed source must not immediately route back"
        );
        models::clear_claude_provider_unavailability_for_account_label(Some("claude-otter"));
    });
}

#[test]
fn automatic_reset_route_guard_respects_pool_cooldown_and_override() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&["gpt-5.4"]);
        let guard = || {
            provider.auto_reset_route_prompt(
                ActiveProvider::Claude,
                "usage exhausted",
                &[],
                &[],
                CompletionMode::Unified { system: "" },
            )
        };
        assert!(guard().is_some());

        record_provider_unavailable_for_account("openai-api", "usage exhausted");
        // Invalidate the fixture memo after changing account availability.
        agent_failover_catalog(
            &provider,
            vec![build_openai_api_key_route("gpt-5.4", true, "")],
        );
        assert!(
            guard().is_none(),
            "cooling-down routes must not block recovery"
        );
        clear_provider_unavailable_for_account("openai-api");
        agent_failover_catalog(
            &provider,
            vec![build_openai_api_key_route("gpt-5.4", true, "")],
        );

        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.excluded.push("openai-api".into());
        pool.save().unwrap();
        assert!(guard().is_none(), "excluded routes must not block recovery");
        pool.excluded.clear();
        pool.save().unwrap();
        assert!(guard().is_some());

        let mut config = crate::config::Config::load();
        config.provider.auto_reset_only_when_no_routes = false;
        config.save().unwrap();
        agent_failover_catalog(
            &provider,
            vec![build_openai_api_key_route("gpt-5.4", true, "")],
        );
        assert!(guard().is_none(), "explicit reset-first override wins");
        config.provider.auto_reset_before_priority = Some(4);
        config.save().unwrap();
        agent_failover_catalog(
            &provider,
            vec![build_openai_api_key_route("gpt-5.4", true, "")],
        );
        for (priority, route_first) in [(3, true), (4, false), (5, false)] {
            pool.set_priority("openai-api", priority);
            pool.save().unwrap();
            assert_eq!(guard().is_some(), route_first, "priority {priority}");
            assert!(agent_failover_target(&provider, 0, "usage exhausted").is_some());
        }
    });
}

#[test]
fn automatic_reset_route_guard_preserves_same_provider_account_rotation() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let (provider, _attempts, _cleanup) = account_routing_fixture(&[]);
        let prompt = provider
            .auto_reset_route_prompt(
                ActiveProvider::OpenAI,
                "usage exhausted",
                &[],
                &[],
                CompletionMode::Unified { system: "" },
            )
            .expect("another saved login should preserve the earned reset");
        assert!(
            prompt
                .target_route
                .unwrap()
                .starts_with("openai-oauth@openai-fox:")
        );
    });
}

#[test]
fn agent_failover_rejects_incident_sora_escape_after_oversized_oauth_failure() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        for models in [["gpt-6-astra", "sora-2-pro"], ["sora-2-pro", "gpt-6-astra"]] {
            let provider = agent_failover_fixture(&models);
            assert_eq!(
                agent_failover_target(
                    &provider,
                    1_376_145,
                    "Claude OAuth refresh token was previously rejected by Anthropic and cannot be refreshed"
                ),
                None,
                "no fitting agent route is safer than an unknown-window video model"
            );
            assert_eq!(
                agent_failover_target(&provider, 1_376_145, "context length exceeded"),
                None
            );
        }
    });
}

#[test]
fn agent_failover_prefers_curated_model_independent_of_catalog_order() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        for models in [
            ["sora-2-pro", "gpt-5.4", "gpt-6-astra"],
            ["gpt-6-astra", "sora-2-pro", "gpt-5.4"],
            ["gpt-5.4", "gpt-6-astra", "sora-2-pro"],
        ] {
            let provider = agent_failover_fixture(&models);
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some("openai-api:gpt-6-astra".into())
            );
        }
    });
}

#[test]
fn agent_failover_curated_order_beats_larger_context_window() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        for models in [["gpt-5.4", "gpt-5.5"], ["gpt-5.5", "gpt-5.4"]] {
            let provider = agent_failover_fixture(&models);
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some("openai-api:gpt-5.5".into()),
                "272K preferred model outranks a 1M less-preferred model when both fit"
            );
        }
    });
}

#[test]
fn agent_failover_api_capacity_does_not_inherit_codex_limits() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&["gpt-5.4", "gpt-6.1-sol"]);
        models::persist_openai_model_catalog_for_scope(
            "openai-fox",
            &models::OpenAIModelCatalog {
                available_models: vec!["gpt-6.1-sol".into()],
                context_limits: HashMap::from([("gpt-6.1-sol".into(), 500_000)]),
                ..Default::default()
            },
        );
        assert_eq!(
            agent_failover_target(&provider, 625_657, "429 rate limit exceeded"),
            Some("openai-api:gpt-6.1-sol".into()),
            "a Codex catalog must not cap the platform API route"
        );

        let scope = models::openai_catalog_scope_for_credential(
            false,
            &jcode_env::var("OPENAI_API_KEY").unwrap(),
        );
        models::persist_openai_model_catalog_for_scope(
            &scope,
            &models::OpenAIModelCatalog {
                available_models: vec!["gpt-6.1-sol".into(), "gpt-5.4".into()],
                context_limits: HashMap::from([("gpt-6.1-sol".into(), 128_000)]),
                ..Default::default()
            },
        );
        assert_eq!(
            agent_failover_target(&provider, 625_657, "429 rate limit exceeded"),
            Some("openai-api:gpt-5.4".into()),
            "capacity advertised by this API credential remains authoritative"
        );
    });
}

#[test]
fn agent_failover_context_limits_follow_exact_saved_account() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&[]);
        let mut pool = crate::auth::account_pool::AccountPool::load();
        for (account, limit) in [("openai-2", 500_000), ("openai-1", 900_000)] {
            auth::codex::upsert_account_from_tokens(account, "fresh", "refresh", None, None)
                .unwrap();
            pool.members.push(format!("openai:{account}"));
            models::persist_openai_model_catalog_for_scope(
                account,
                &models::OpenAIModelCatalog {
                    available_models: vec!["gpt-6.1-sol".into()],
                    context_limits: HashMap::from([("gpt-6.1-sol".into(), limit)]),
                    ..Default::default()
                },
            );
        }
        pool.save().unwrap();
        agent_failover_catalog(
            &provider,
            ["openai-2", "openai-1"]
                .into_iter()
                .map(|account| ModelRoute {
                    api_method: format!("openai-oauth@{account}"),
                    ..build_openai_oauth_route("gpt-6.1-sol", true, "")
                })
                .collect(),
        );
        assert_eq!(
            agent_failover_target(&provider, 625_657, "429 rate limit exceeded"),
            Some("openai-oauth@openai-1:gpt-6.1-sol".into()),
            "do not borrow a larger or smaller window from another login"
        );
        let messages = [Message::user_with_images(
            "Run the benchmark",
            vec![
                ("image/png".into(), "a".repeat(844_300)),
                ("image/png".into(), "b".repeat(908_712)),
            ],
        )];
        let tools = [ToolDefinition::new(
            "unloaded_catalog_tool",
            "x".repeat(700_000),
            serde_json::json!({"type": "object"}),
        )
        .deferred()];
        let (_, tokens) = MultiProvider::estimate_request_input(
            &messages,
            &tools,
            CompletionMode::Unified { system: "" },
        );
        assert!(tokens < 10_000, "images and unloaded schemas are not text");
        assert_eq!(
            agent_failover_target(&provider, tokens, "429 rate limit exceeded"),
            Some("openai-oauth@openai-2:gpt-6.1-sol".into()),
            "the screenshot-shaped request must fit the preferred modern OAuth route"
        );
    });
}

#[test]
fn agent_failover_configured_unknown_context_cannot_bypass_capacity_check() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        agent_failover_set_default_model("openai-api:gpt-7-sol").unwrap();
        let provider = agent_failover_fixture(&["gpt-7-sol"]);
        assert!(super::models::is_agent_model_for_failover(
            "gpt-7-sol",
            "openai"
        ));
        assert_eq!(
            super::models::context_limit_for_model_with_provider("gpt-7-sol", Some("openai")),
            None
        );
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            None
        );
    });
}

#[test]
fn agent_failover_configured_model_beats_larger_curated_model_when_both_fit() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        agent_failover_set_default_model("openai-api:gpt-5.5").unwrap();
        let provider = agent_failover_fixture(&["gpt-6-astra", "gpt-5.5", "sora-2-pro"]);
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            Some("openai-api:gpt-5.5".into())
        );
        assert_eq!(
            agent_failover_target(&provider, 300_000, "401 unauthorized"),
            Some("openai-api:gpt-6-astra".into()),
            "configured model cannot bypass sufficient-context eligibility"
        );
    });
}

#[test]
fn agent_failover_skips_unavailable_configured_model_and_never_prefers_media() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&["gpt-6-astra", "gpt-5.5", "sora-2-pro"]);
        for configured in ["openai-api:gpt-5.5", "openai-api:sora-2-pro"] {
            agent_failover_set_default_model(configured).unwrap();
            agent_failover_catalog(
                &provider,
                vec![
                    build_openai_api_key_route("sora-2-pro", true, ""),
                    build_openai_api_key_route("gpt-5.5", false, "model access denied"),
                    build_openai_api_key_route("gpt-6-astra", true, ""),
                ],
            );
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some("openai-api:gpt-6-astra".into())
            );
        }
    });
}

#[test]
fn agent_failover_media_only_catalog_and_countdown_targets_are_rejected() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let models = [
            "sora-2-pro",
            "dall-e-3",
            "gpt-image-1",
            "gpt-4o-audio-preview",
            "gpt-4o-realtime-preview",
            "gpt-4o-mini-tts",
            "gpt-4o-transcribe",
            "gpt-4o-search-preview",
            "gpt-3.5-turbo-instruct",
            "text-embedding-3-large",
            "omni-moderation-latest",
            "davinci-002",
            "babbage-002",
            "gpt-5.6-pro[web]",
        ];
        let provider = agent_failover_fixture(&models);
        for model in models {
            agent_failover_set_default_model(&format!("openai-api:{model}")).unwrap();
            assert!(!MultiProvider::is_failover_route_pool_approved(&format!(
                "openai-api:{model}"
            )));
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                None
            );
        }
        assert!(MultiProvider::is_failover_route_pool_approved(
            "openai-api:gpt-6-astra"
        ));
    });
}

#[test]
fn agent_failover_ranks_general_named_profiles_below_the_bundled_maximum() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&["gpt-6.1-terra", "gpt-6.2-aurora", "gpt-7-mini"]);
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            Some("openai-api:gpt-6.2-aurora".into())
        );
    });
}

#[test]
fn agent_failover_unranked_models_have_no_catalog_or_context_tiebreak_fallback() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        for models in [
            ["gpt-6.1-terra-mini", "gpt-6.1-luna-mini"],
            ["gpt-6.1-luna-mini", "gpt-6.1-terra-mini"],
        ] {
            let provider = agent_failover_fixture(&models);
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                None
            );
            agent_failover_set_default_model("openai-api:gpt-6.1-terra-mini").unwrap();
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some("openai-api:gpt-6.1-terra-mini".into()),
                "an explicitly configured eligible new GPT variant is supported"
            );
            agent_failover_set_default_model("").unwrap();
        }
    });
}

#[test]
fn agent_failover_configured_oauth_model_does_not_override_api_identity() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&["gpt-6.1-sol", "gpt-6-astra", "gpt-5.5"]);
        for configured in ["openai-oauth:gpt-5.5", "openai-oauth@openai-fox:gpt-5.5"] {
            agent_failover_set_default_model(configured).unwrap();
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some("openai-api:gpt-6.1-sol".into())
            );
        }
        for configured in ["openai-api-key:gpt-5.5", "gpt-5.5"] {
            agent_failover_set_default_model(configured).unwrap();
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some("openai-api:gpt-5.5".into())
            );
        }
    });
}

#[test]
fn agent_failover_pool_order_beats_global_model_quality_and_configured_identity() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&["gpt-6-astra"]);
        agent_failover_set_default_model("openai-api:gpt-6-astra").unwrap();
        crate::auth::account_pool::AccountPool {
            members: vec![
                "claude:claude-otter".into(),
                "anthropic-api".into(),
                "openai-api".into(),
            ],
            excluded: vec![],
            ..Default::default()
        }
        .save()
        .unwrap();
        agent_failover_catalog(
            &provider,
            vec![
                build_openai_api_key_route("gpt-6-astra", true, ""),
                ModelRoute {
                    model: "claude-sonnet-4-6".into(),
                    provider: "Anthropic".into(),
                    api_method: "anthropic-api-key".into(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
            ],
        );
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            Some("claude-api:claude-sonnet-4-6".into())
        );
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.excluded.push("anthropic-api".into());
        pool.save().unwrap();
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            Some("openai-api:gpt-6-astra".into())
        );
        pool.members.retain(|key| key != "openai-api");
        pool.save().unwrap();
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            None
        );
    });
}

#[test]
fn agent_failover_never_targets_obscurify_ai_routes() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        crate::env::set_var("OBSCURIFY_API_KEY", "sk-obs1_test");
        let provider = agent_failover_fixture(&["gpt-6-astra"]);
        let obscurify_route = |model: &str| ModelRoute {
            model: model.into(),
            provider: "Obscurify.ai".into(),
            api_method: "openai-compatible:obscurify-ai".into(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        };
        let models = ["deepseek/deepseek-v4-flash", "gpt-6-astra"];
        let routes = || models.map(obscurify_route).to_vec();

        for model in models {
            assert!(!MultiProvider::is_failover_route_pool_approved(&format!(
                "obscurify-ai:{model}"
            )));
        }

        agent_failover_catalog(&provider, routes());
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            None
        );

        // Control: the same catalog plus a pool member fails over to that member.
        let mut with_openai = routes();
        with_openai.push(build_openai_api_key_route("gpt-6-astra", true, ""));
        agent_failover_catalog(&provider, with_openai);
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            Some("openai-api:gpt-6-astra".into())
        );

        // Adding the key to the pool by hand does not make the route a target.
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.members.retain(|key| key != "openai-api");
        pool.members.push("obscurify-ai".into());
        pool.save().unwrap();
        agent_failover_catalog(&provider, routes());
        assert_eq!(
            agent_failover_target(&provider, 128, "401 unauthorized"),
            None
        );
    });
}

#[test]
fn agent_failover_same_model_rotation_precedes_config_and_respects_context() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let (provider, _attempts, _cleanup) = account_routing_fixture(&[]);
        agent_failover_set_default_model("openai-oauth:gpt-6-astra").unwrap();
        let preserved = provider
            .cross_provider_pool_prompt(
                ActiveProvider::OpenAI,
                ActiveProvider::OpenAI,
                "401 unauthorized".into(),
                512,
                128,
            )
            .unwrap();
        assert_eq!(
            preserved.target_route.as_deref(),
            Some("openai-oauth@openai-fox:gpt-5.4")
        );
        assert!(
            provider
                .cross_provider_pool_prompt(
                    ActiveProvider::OpenAI,
                    ActiveProvider::OpenAI,
                    "401 unauthorized".into(),
                    5_504_580,
                    1_376_145,
                )
                .is_none(),
            "synthetic preserved-model candidates must also fit the input"
        );
    });
}

#[test]
fn agent_failover_configured_account_pin_matches_only_exact_target_login() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = agent_failover_fixture(&[]);
        auth::codex::upsert_account_from_tokens("openai-2", "fresh", "refresh", None, None)
            .unwrap();
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.members.insert(1, "openai:openai-2".into());
        pool.save().unwrap();
        for (configured, expected) in [
            ("openai-oauth@openai-3:gpt-5.5", "gpt-6-astra"),
            ("openai-api:gpt-5.5", "gpt-6-astra"),
            ("openai-oauth@openai-2:gpt-5.5", "gpt-5.5"),
            ("openai-oauth:gpt-5.5", "gpt-5.5"),
        ] {
            agent_failover_set_default_model(configured).unwrap();
            agent_failover_catalog(
                &provider,
                ["gpt-6-astra", "gpt-5.5"]
                    .into_iter()
                    .map(|model| ModelRoute {
                        api_method: "openai-oauth@openai-2".into(),
                        ..build_openai_oauth_route(model, true, "")
                    })
                    .collect(),
            );
            assert_eq!(
                agent_failover_target(&provider, 128, "401 unauthorized"),
                Some(format!("openai-oauth@openai-2:{expected}"))
            );
        }
    });
}

#[test]
fn agent_failover_bedrock_without_tools_is_rejected_at_countdown_recheck() {
    with_clean_provider_test_env(|| {
        let _region = jcode_env::EnvVarGuard::set("JCODE_BEDROCK_REGION", "us-east-1");
        crate::auth::account_pool::AccountPool {
            members: vec!["bedrock".into()],
            excluded: vec![],
            ..Default::default()
        }
        .save()
        .unwrap();
        for model in [
            "meta.llama3-1-405b-instruct",
            "mistral.mistral-large",
            "global.anthropic.claude-opus-5-6",
            "eu.anthropic.claude-opus-5-5",
        ] {
            assert!(!MultiProvider::is_failover_route_pool_approved(&format!(
                "bedrock:{model}"
            )));
        }
        assert!(MultiProvider::is_failover_route_pool_approved(
            "bedrock:us.anthropic.claude-sonnet-4-6"
        ));
    });
}
