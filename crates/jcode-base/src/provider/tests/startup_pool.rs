use super::*;

#[test]
fn startup_pool_cold_openai_pair_skips_enforced_primary_until_recovery() {
    use crate::usage::{
        self, MultiAccountProviderKind::OpenAI, OpenAIUsageData, OpenAIUsageWindow,
    };
    const ROLE: &str = "JCODE_TEST_OPENAI_COLD_QUOTA_ROLE";
    let run = |role: &str| {
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args(["--exact", "provider::tests::startup_pool::startup_pool_cold_openai_pair_skips_enforced_primary_until_recovery", "--nocapture"])
            .env(ROLE, role)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{role}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    match jcode_env::var(ROLE).as_deref() {
        Ok(role @ ("spent" | "healthy")) => {
            let spent = role == "spent";
            usage::store_openai_usage(
                "label:openai-1".into(),
                OpenAIUsageData {
                    five_hour: Some(OpenAIUsageWindow {
                        name: "5-hour window".into(),
                        usage_ratio: if spent { 1.0 } else { 0.35 },
                        resets_at: Some("2099-01-02T03:04:05Z".into()),
                    }),
                    hard_limit_reached: spent,
                    fetched_at: Some(
                        std::time::Instant::now()
                            - std::time::Duration::from_secs(if spent { 3600 } else { 0 }),
                    ),
                    ..Default::default()
                },
            );
        }
        Ok("launch") => {
            register_test_external_runtimes();
            let runtime = enter_test_runtime();
            let _guard = runtime.enter();
            let pool = crate::auth::account_pool::AccountPool::load();
            assert!(!usage::account_known_exhausted(OpenAI, "openai-1"));
            let before = usage::routing_usage_generation();
            let router = MultiProvider::new_fast();
            assert_eq!(router.oauth_account_label().as_deref(), Some("openai-2"));
            assert!(usage::account_known_exhausted(OpenAI, "openai-1"));
            assert!(!usage::account_known_exhausted(OpenAI, "openai-2"));
            assert!(usage::cached_account_usage_snapshot(OpenAI, "openai-1").is_none());
            let hydrated = usage::routing_usage_generation();
            assert_ne!(before, hydrated);
            usage::hydrate_persisted_account_usage();
            assert_eq!(hydrated, usage::routing_usage_generation());
            assert!(usage::request_account_exhausted(OpenAI, "openai-1"));
            models::record_provider_unavailable_for_account_label(
                "openai",
                Some("openai-1"),
                "quota exhausted",
            );
            run("healthy");
            assert!(usage::account_known_exhausted(OpenAI, "openai-1"));
            assert!(models::request_unavailability("openai", Some("openai-1")).is_none());
            assert!(!usage::request_account_exhausted(OpenAI, "openai-1"));
            assert_ne!(hydrated, usage::routing_usage_generation());
            assert_eq!(
                router
                    .fork_for_new_session()
                    .oauth_account_label()
                    .as_deref(),
                Some("openai-1")
            );
            assert_eq!(
                auth::codex::active_account_label().as_deref(),
                Some("openai-1")
            );
            assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
            models::record_provider_unavailable_for_account_label(
                "openai",
                Some("openai-1"),
                "quota exhausted again",
            );
            assert!(models::request_unavailability("openai", Some("openai-1")).is_some());
            models::record_provider_unavailable_for_account_label(
                "openai",
                Some("openai-1"),
                "401 unauthorized",
            );
            run("healthy");
            usage::hydrate_openai_quota();
            assert!(
                models::request_unavailability("openai", Some("openai-1"))
                    .unwrap()
                    .starts_with("401 unauthorized")
            );
        }
        _ => with_clean_provider_test_env(|| {
            for label in ["openai-1", "openai-2"] {
                auth::codex::upsert_account_from_tokens(
                    label,
                    "fixture-access",
                    "fixture-refresh",
                    None,
                    None,
                )
                .unwrap();
            }
            auth::codex::set_active_account("openai-1").unwrap();
            crate::config::Config::set_default_model(None, None).unwrap();
            crate::auth::account_pool::AccountPool {
                members: vec!["openai:openai-1".into(), "openai:openai-2".into()],
                ..Default::default()
            }
            .save()
            .unwrap();
            run("spent");
            run("launch");
        }),
    }
}

#[test]
fn startup_pool_hydrates_disk_only_exhaustion_before_route_and_request_guards() {
    const WORKER: &str = "JCODE_TEST_COLD_QUOTA_ROUTING";
    if jcode_env::var_os(WORKER).is_none() {
        // Cold process is essential: other provider tests enable the TUI-only
        // remote usage mirror and populate the process-global quota caches.
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args(["--exact", "provider::tests::startup_pool::startup_pool_hydrates_disk_only_exhaustion_before_route_and_request_guards", "--nocapture"])
            .env(WORKER, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for label in ["claude-1", "claude-2"] {
                let saved = auth::claude::upsert_account(auth::claude::AnthropicAccount {
                    label: label.into(),
                    access: "fixture-access".into(),
                    refresh: "fixture-refresh".into(),
                    expires: chrono::Utc::now().timestamp_millis() + 86_400_000,
                    email: None,
                    subscription_type: Some("max".into()),
                    scopes: vec![],
                })
                .unwrap();
                assert_eq!(saved, label);
            }
            auth::claude::set_active_account_override(Some("claude-2".into()));
            crate::config::Config::set_default_model(None, None).unwrap();
            let pool = crate::auth::account_pool::AccountPool {
                members: vec!["claude:claude-2".into(), "claude:claude-1".into()],
                ..Default::default()
            };
            pool.save().unwrap();
            // The old sample is past the polling deadline, but its weekly
            // reset is still in the future. No usage endpoint may be needed.
            let persisted = serde_json::json!({"label:claude-2": {
                "last_good": {
                    "fetched_unix_ms": chrono::Utc::now().timestamp_millis() - 3_600_000,
                    "five_hour": 0.1, "five_hour_resets_at": null,
                    "seven_day": 1.0, "seven_day_resets_at": "2999-01-01T00:00:00Z",
                    "seven_day_opus": null, "model_scoped": [], "extra_usage_enabled": false
                }, "error": null, "error_unix_ms": null
            }});
            crate::usage::import_limits_snapshot(&serde_json::to_vec(&persisted).unwrap());
            let kind = crate::usage::MultiAccountProviderKind::Anthropic;
            assert!(!crate::usage::account_known_exhausted(kind, "claude-2"));
            let router = MultiProvider::new_fast();
            assert!(crate::usage::account_known_exhausted(kind, "claude-2"));
            assert!(!crate::usage::account_known_exhausted(kind, "claude-1"));
            assert_eq!(router.oauth_account_label().as_deref(), Some("claude-1"));
            assert_eq!(
                auth::claude::active_account_label().as_deref(),
                Some("claude-2")
            );
            assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
            let model = router.model();
            router
                .set_model(&format!("claude-oauth@claude-2:{model}"))
                .unwrap();
            for split in [false, true] {
                let result = if split {
                    router
                        .complete_split(&[], &[], "static", "dynamic", None)
                        .await
                } else {
                    router.complete(&[], &[], "system", None).await
                };
                let error = result
                    .err()
                    .expect("persisted spent pin must be stopped before the stub runtime");
                assert!(
                    error.to_string().contains("OAuth usage exhausted"),
                    "{error}"
                );
                assert!(!error.to_string().contains("does not stream"), "{error}");
                assert_eq!(router.oauth_account_label().as_deref(), Some("claude-2"));
            }
            // Desktop's separate usage process wrote a new reading while the
            // session was running. The next request must not use the old wall.
            let mut recovered = persisted;
            let good = &mut recovered["label:claude-2"]["last_good"];
            good["fetched_unix_ms"] = serde_json::json!(chrono::Utc::now().timestamp_millis());
            good["five_hour"] = serde_json::json!(0.31);
            good["seven_day"] = serde_json::json!(0.62);
            crate::usage::import_limits_snapshot(&serde_json::to_vec(&recovered).unwrap());
            assert!(crate::usage::account_known_exhausted(kind, "claude-2"));
            let error = router
                .complete(&[], &[], "system", None)
                .await
                .err()
                .expect("recovered request should reach the stub runtime");
            assert!(error.to_string().contains("does not stream"), "{error}");
            assert!(!crate::usage::account_known_exhausted(kind, "claude-2"));
        });
    });
}

#[test]
fn startup_pool_tiers_override_last_account_then_fall_back_when_exhausted() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let mut pool = startup_pool_fixture();
        // Last-used work login is first in the old saved order, but lower tier.
        pool.members = vec!["openai:openai-2".into(), "openai:openai-1".into()];
        pool.set_priority("openai:openai-2", 1);
        pool.set_priority("openai:openai-1", 0);
        crate::config::Config::set_default_model(
            Some("openai-oauth@openai-2:gpt-5.5"),
            Some("openai-oauth"),
        )
        .unwrap();
        pool.save().unwrap();
        let router = MultiProvider::new_fast();
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        assert_eq!(router.model(), "gpt-5.5");
        models::record_provider_unavailable_for_account_label(
            "openai",
            Some("openai-1"),
            "quota exhausted",
        );
        assert_eq!(
            router
                .fork_for_new_session()
                .oauth_account_label()
                .as_deref(),
            Some("openai-2")
        );
        models::clear_openai_provider_unavailability_for_account_label(Some("openai-1"));
        assert_eq!(
            router
                .fork_for_new_session()
                .oauth_account_label()
                .as_deref(),
            Some("openai-1")
        );
        assert_eq!(
            auth::codex::active_account_label().as_deref(),
            Some("openai-2")
        );
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
    });
}

#[test]
fn startup_pool_ready_priority_head_wins_over_saved_provider_default() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let mut pool = startup_pool_fixture();
        let label = auth::claude::upsert_account(auth::claude::AnthropicAccount {
            label: "claude-2".into(),
            access: "access".into(),
            refresh: "refresh".into(),
            expires: chrono::Utc::now().timestamp_millis() + 86_400_000,
            email: None,
            subscription_type: Some("max".into()),
            scopes: vec![],
        })
        .unwrap();
        pool.members.insert(0, format!("claude:{label}"));
        pool.save().unwrap();
        crate::config::Config::set_default_model(
            Some("openai-oauth:gpt-5.5"),
            Some("openai-oauth"),
        )
        .unwrap();
        pool.save().unwrap();
        models::clear_provider_unavailable_for_account("claude");
        let router = MultiProvider::new_fast();
        assert_eq!(router.active_provider(), ActiveProvider::Claude);
        assert!(router.model().starts_with("claude"));
        assert_eq!(router.credential_mode(), CredentialMode::OAuth);
        assert_eq!(router.fork().model(), router.model());
        let fresh = router.fork_for_new_session();
        assert_eq!(fresh.oauth_account_label().as_deref(), Some(label.as_str()));
        assert!(fresh.model().starts_with("claude"));
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
    });
}

#[test]
fn startup_pool_saved_account_does_not_pin_new_sessions() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let pool = startup_pool_fixture();
        crate::config::Config::set_default_model(
            Some("openai-oauth@openai-2:gpt-5.5"),
            Some("openai-oauth"),
        )
        .unwrap();
        // Keep the configured account behind the pool head intentionally.
        pool.save().unwrap();
        let config_before = crate::config::Config::load().provider;
        let router = MultiProvider::new_fast();
        for provider in [router.fork(), router.fork_for_new_session()] {
            assert_eq!(provider.model(), "gpt-5.5");
            assert_eq!(provider.oauth_account_label().as_deref(), Some("openai-1"));
            assert_eq!(provider.credential_mode(), CredentialMode::OAuth);
        }
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
        let config_after = crate::config::Config::load().provider;
        assert_eq!(config_after.default_model, config_before.default_model);
        assert_eq!(
            config_after.default_provider,
            config_before.default_provider
        );
    });
}

#[test]
fn startup_pool_head_binds_when_no_config_default_exists() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let mut pool = startup_pool_fixture();
        crate::config::Config::set_default_model(None, None).unwrap();
        let label = auth::claude::upsert_account(auth::claude::AnthropicAccount {
            label: "claude-2".into(),
            access: "access".into(),
            refresh: "refresh".into(),
            expires: chrono::Utc::now().timestamp_millis() + 86_400_000,
            email: None,
            subscription_type: Some("max".into()),
            scopes: vec![],
        })
        .unwrap();
        pool.members.insert(0, format!("claude:{label}"));
        pool.save().unwrap();
        models::clear_provider_unavailable_for_account("claude");
        let router = MultiProvider::new_fast();
        assert_eq!(router.active_provider(), ActiveProvider::Claude);
        assert_eq!(
            router.oauth_account_label().as_deref(),
            Some(label.as_str())
        );
        assert!(router.model().starts_with("claude"));
        models::record_provider_unavailable_for_account_label(
            "claude",
            Some(&label),
            "quota exhausted",
        );
        let fresh = router.fork_for_new_session();
        assert_eq!(fresh.oauth_account_label().as_deref(), Some("openai-1"));
        auth::claude::set_active_account_override(Some(label.clone()));
        models::clear_provider_unavailable_for_account("claude");
        let reset = router.fork_for_new_session();
        assert_eq!(reset.oauth_account_label().as_deref(), Some(label.as_str()));
        assert!(reset.model().starts_with("claude"));
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
    });
}

#[test]
fn startup_pool_head_binds_when_config_default_fails_to_apply() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let pool = startup_pool_fixture();
        crate::config::Config::set_default_model(
            Some("no-such-provider:no-such-model"),
            Some("no-such-provider"),
        )
        .unwrap();
        let router = MultiProvider::new_fast();
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        assert_eq!(router.credential_mode(), CredentialMode::OAuth);
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
    });
}

fn startup_pool_fixture() -> crate::auth::account_pool::AccountPool {
    crate::env::set_var("OPENAI_API_KEY", "sk-openai-3");
    for label in ["openai-1", "openai-2", "openai-3"] {
        auth::codex::upsert_account_from_tokens(label, "access", "refresh", None, None).unwrap();
        models::clear_openai_provider_unavailability_for_account_label(Some(label));
    }
    auth::codex::set_active_account("openai-2").unwrap();
    crate::config::Config::set_default_model(Some("gpt-5.5"), Some("openai-api")).unwrap();
    let pool = crate::auth::account_pool::AccountPool {
        members: vec!["openai:openai-1".into(), "openai:openai-2".into()],
        excluded: vec!["openai:openai-3".into()],
        ..Default::default()
    };
    pool.save().unwrap();
    pool
}

#[test]
fn startup_pool_all_exhausted_never_falls_through_to_manual_api_default() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let pool = startup_pool_fixture();
        crate::config::Config::set_default_model(None, None).unwrap();
        for label in ["openai-1", "openai-2"] {
            models::record_provider_unavailable_for_account_label(
                "openai",
                Some(label),
                "quota exhausted",
            );
        }
        let router = MultiProvider::new_fast();
        assert_eq!(router.credential_mode(), CredentialMode::OAuth);
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
        for label in ["openai-1", "openai-2"] {
            models::clear_openai_provider_unavailability_for_account_label(Some(label));
        }
    });
}

#[test]
fn startup_pool_priority_skips_cooldown_and_returns_after_reset_without_saving_fallback() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let pool = startup_pool_fixture();
        crate::config::Config::set_default_model(None, None).unwrap();
        let config_before = crate::config::Config::load().provider;
        let router = MultiProvider::new_fast();
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        router.set_session_id("existing-session");
        models::record_provider_unavailable_for_account_label(
            "openai",
            Some("openai-1"),
            "quota exhausted",
        );
        let fresh = router.fork_for_new_session();
        assert_eq!(fresh.oauth_account_label().as_deref(), Some("openai-2"));
        assert_eq!(
            router.fork().oauth_account_label().as_deref(),
            Some("openai-1")
        );
        models::clear_openai_provider_unavailability_for_account_label(Some("openai-1"));
        assert_eq!(
            router
                .fork_for_new_session()
                .oauth_account_label()
                .as_deref(),
            Some("openai-1")
        );
        assert_eq!(
            auth::codex::active_account_label().as_deref(),
            Some("openai-2")
        );
        assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
        let after = crate::config::Config::load().provider;
        assert_eq!(after.default_provider, config_before.default_provider);
        assert_eq!(after.default_model, config_before.default_model);
    });
}

#[test]
fn startup_pool_explicit_initial_provider_and_model_remain_authoritative() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        startup_pool_fixture();
        crate::env::set_var("JCODE_INITIAL_PROVIDER_EXPLICIT", "1");
        crate::env::set_var("JCODE_ACTIVE_PROVIDER", "openai");
        let router = MultiProvider::new_fast();
        router.set_model("openai-api:gpt-5.4").unwrap();
        let fresh = router.fork_for_new_session();
        assert_eq!(fresh.model(), "gpt-5.4");
        assert_eq!(fresh.credential_mode(), CredentialMode::ApiKey);
        assert_eq!(fresh.oauth_account_label(), None);
    });
}

#[test]
fn startup_pool_never_uses_excluded_or_unenrolled_metered_keys() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let mut pool = startup_pool_fixture();
        crate::config::Config::set_default_model(None, None).unwrap();
        // Conflicting persisted entries still must not authorize excluded billing.
        pool.members.insert(0, "openai:openai-3".into());
        pool.save().unwrap();
        let router = MultiProvider::new_fast();
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        assert_eq!(router.credential_mode(), CredentialMode::OAuth);
    });
}

#[test]
fn startup_pool_api_default_spellings_preserve_credential_pins() {
    for (model, hint) in [
        ("openai-api:gpt-5.5", Some("openai")),
        ("gpt-5.5", Some("openai-api")),
        ("gpt-5.5", Some("openai-api-key")),
        ("claude-api:claude-opus-4-6", Some("claude")),
        ("claude-opus-4-6", Some("anthropic-api-key")),
    ] {
        with_clean_provider_test_env(|| {
            let runtime = enter_test_runtime();
            let _guard = runtime.enter();
            let pool = startup_pool_fixture();
            crate::env::set_var("ANTHROPIC_API_KEY", "sk-anthropic-test");
            crate::config::Config::set_default_model(Some(model), hint).unwrap();
            pool.save().unwrap();
            let before = crate::config::Config::load().provider;
            let router = MultiProvider::new_fast();
            for provider in [router.fork(), router.fork_for_new_session()] {
                assert_eq!(
                    provider.credential_mode(),
                    CredentialMode::ApiKey,
                    "{model} {hint:?}"
                );
                assert_eq!(provider.oauth_account_label(), None);
                assert_eq!(provider.model(), router.model());
            }
            assert_eq!(router.credential_mode(), CredentialMode::ApiKey);
            assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
            let after = crate::config::Config::load().provider;
            assert_eq!(after.default_model, before.default_model);
            assert_eq!(after.default_provider, before.default_provider);
        });
    }
}

#[test]
fn startup_pool_named_defaults_are_preserved_but_unused_profiles_do_not_shadow_native() {
    for (name, kind, model, hint) in [
        ("gateway", "openai-compatible", "gateway:gpt-5.5", None),
        ("openai", "openai-compatible", "gpt-5.5", Some("openai")),
        (
            "gateway",
            "anthropic-compatible",
            "gateway:claude-opus-4-6",
            None,
        ),
        (
            "claude",
            "anthropic-compatible",
            "claude-opus-4-6",
            Some("claude"),
        ),
        ("openai", "openai-compatible", "gpt-5.5", None),
    ] {
        with_clean_provider_test_env(|| {
            let runtime = enter_test_runtime();
            let _guard = runtime.enter();
            let pool = startup_pool_fixture();
            let path = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap())
                .join("config.toml");
            std::fs::write(
                &path,
                format!(
                    r#"
[providers.{name}]
type = "{kind}"
base_url = "https://gateway.example.com/v1"
auth = "none"
[[providers.{name}.models]]
id = "gpt-5.5"
[[providers.{name}.models]]
id = "claude-opus-4-6"
"#
                ),
            )
            .unwrap();
            crate::config::invalidate_config_cache();
            crate::config::Config::set_default_model(Some(model), hint).unwrap();
            // Restore pool order after saving a deliberate default.
            pool.save().unwrap();
            let router = MultiProvider::new_fast();
            let native = name == "openai" && hint.is_none();
            for provider in [router.fork(), router.fork_for_new_session()] {
                assert_eq!(provider.model(), router.model());
                assert_eq!(
                    provider.oauth_account_label().as_deref(),
                    native.then_some("openai-1"),
                    "{name} {hint:?}"
                );
            }
            if native {
                assert_eq!(router.active_provider(), ActiveProvider::OpenAI);
                assert_eq!(router.credential_mode(), CredentialMode::OAuth);
            } else if kind == "openai-compatible" {
                assert_eq!(
                    ProviderRegistry::new(&router)
                        .active_compatible_profile_id()
                        .as_deref(),
                    Some(name)
                );
            } else {
                assert_eq!(router.active_provider(), ActiveProvider::Claude);
                assert_eq!(
                    jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE").unwrap(),
                    name
                );
            }
            assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
        });
    }
}

#[test]
fn fork_reuses_named_anthropic_runtime_without_rebuilding_it() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        write_anthropic_profile("gateway", "FORK_GATEWAY_TEST_KEY");
        crate::env::set_var("FORK_GATEWAY_TEST_KEY", "gateway-secret");
        crate::config::Config::set_default_model(Some("gateway:claude-opus-4-6"), None).unwrap();
        let built = record_anthropic_builds();
        let router = MultiProvider::new_fast();
        assert_eq!(router.active_provider(), ActiveProvider::Claude);
        assert_eq!(
            built.lock().unwrap().last().cloned(),
            Some((
                Some("https://gateway.example.com/v1".to_string()),
                Some("FORK_GATEWAY_TEST_KEY".to_string())
            ))
        );
        built.lock().unwrap().clear();

        let fork = router.fork();

        assert_eq!(fork.model(), "claude-opus-4-6");
        assert!(
            built.lock().unwrap().is_empty(),
            "fork rebuilt the Anthropic runtime: {:?}",
            built.lock().unwrap()
        );
        assert_eq!(
            jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
                .ok()
                .as_deref(),
            Some("gateway")
        );
        crate::env::remove_var("FORK_GATEWAY_TEST_KEY");
    });
}

fn write_anthropic_profile(name: &str, key_env: &str) {
    let path =
        std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap()).join("config.toml");
    std::fs::write(
        &path,
        format!(
            r#"
[providers.{name}]
type = "anthropic-compatible"
base_url = "https://gateway.example.com/v1"
auth = "bearer"
api_key_env = "{key_env}"
[[providers.{name}.models]]
id = "claude-opus-4-6"
"#
        ),
    )
    .unwrap();
    crate::config::invalidate_config_cache();
}

type AnthropicBuilds = Arc<std::sync::Mutex<Vec<(Option<String>, Option<String>)>>>;

fn record_anthropic_builds() -> AnthropicBuilds {
    let built = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = Arc::clone(&built);
    external::register_external_provider(external::ANTHROPIC_RUNTIME, move || {
        record.lock().unwrap().push((
            jcode_env::var("JCODE_ANTHROPIC_API_BASE").ok(),
            jcode_env::var("JCODE_ANTHROPIC_API_KEY_NAME").ok(),
        ));
        test_anthropic_runtime() as Arc<dyn Provider>
    });
    built
}

#[test]
fn fork_keeps_anthropic_profile_named_like_a_builtin_provider() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        write_anthropic_profile("claude", "FORK_CLAUDE_TEST_KEY");
        crate::env::set_var("FORK_CLAUDE_TEST_KEY", "claude-secret");
        crate::config::Config::set_default_model(Some("claude-opus-4-6"), Some("claude")).unwrap();
        let router = MultiProvider::new_fast();
        assert_eq!(router.active_provider(), ActiveProvider::Claude);
        assert_eq!(
            jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
                .ok()
                .as_deref(),
            Some("claude")
        );

        let fork = router.fork();

        assert_eq!(fork.model(), "claude-opus-4-6");
        assert_eq!(
            jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
                .ok()
                .as_deref(),
            Some("claude")
        );
        crate::env::remove_var("FORK_CLAUDE_TEST_KEY");
    });
}

#[test]
fn fork_of_native_claude_ignores_profile_bound_by_another_router() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        write_anthropic_profile("gateway", "FORK_GATEWAY_TEST_KEY");
        crate::env::set_var("FORK_GATEWAY_TEST_KEY", "gateway-secret");
        crate::env::set_var("ANTHROPIC_API_KEY", "sk-anthropic-test");
        let built = record_anthropic_builds();
        crate::config::Config::set_default_model(Some("claude-opus-4-6"), None).unwrap();
        let native = MultiProvider::new_fast();
        assert_eq!(native.active_provider(), ActiveProvider::Claude);
        crate::config::Config::set_default_model(Some("gateway:claude-opus-4-6"), None).unwrap();
        let _gateway = MultiProvider::new_fast();
        assert_eq!(
            jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
                .ok()
                .as_deref(),
            Some("gateway")
        );
        built.lock().unwrap().clear();

        let fork = native.fork();

        assert_eq!(fork.model(), "claude-opus-4-6");
        assert!(
            built.lock().unwrap().iter().all(|(base, _)| base.is_none()),
            "fork bound another session's profile: {:?}",
            built.lock().unwrap()
        );
        crate::env::remove_var("FORK_GATEWAY_TEST_KEY");
        crate::env::remove_var("ANTHROPIC_API_KEY");
    });
}

#[test]
fn fork_for_new_session_keeps_anthropic_profile_named_like_a_builtin_provider() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        write_anthropic_profile("claude", "FORK_CLAUDE_TEST_KEY");
        crate::env::set_var("FORK_CLAUDE_TEST_KEY", "claude-secret");
        crate::env::set_var("JCODE_INITIAL_PROVIDER_EXPLICIT", "1");
        crate::env::set_var("JCODE_ACTIVE_PROVIDER", "claude");
        let router = MultiProvider::new_fast();
        router
            .set_model_on_named_provider_profile("claude", "claude-opus-4-6")
            .unwrap();

        let fresh = router.fork_for_new_session();

        assert_eq!(fresh.model(), "claude-opus-4-6");
        assert_eq!(
            jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
                .ok()
                .as_deref(),
            Some("claude")
        );
        crate::env::remove_var("FORK_CLAUDE_TEST_KEY");
    });
}

#[test]
fn startup_pool_bare_default_rotates_ready_accounts_without_changing_saved_login() {
    for hint in [None, Some("OpenAI"), Some(" openai "), Some("openai-oauth")] {
        with_clean_provider_test_env(|| {
            let runtime = enter_test_runtime();
            let _guard = runtime.enter();
            let pool = startup_pool_fixture();
            crate::config::Config::set_default_model(Some("gpt-5.5"), hint).unwrap();
            pool.save().unwrap();
            let before = crate::config::Config::load().provider;
            let router = MultiProvider::new_fast();
            assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
            models::record_provider_unavailable_for_account_label(
                "openai",
                Some("openai-1"),
                "quota exhausted",
            );
            assert_eq!(
                router
                    .fork_for_new_session()
                    .oauth_account_label()
                    .as_deref(),
                Some("openai-2")
            );
            models::clear_openai_provider_unavailability_for_account_label(Some("openai-1"));
            assert_eq!(
                router
                    .fork_for_new_session()
                    .oauth_account_label()
                    .as_deref(),
                Some("openai-1")
            );
            assert_eq!(
                auth::codex::active_account_label().as_deref(),
                Some("openai-2")
            );
            assert_eq!(crate::auth::account_pool::AccountPool::load(), pool);
            let after = crate::config::Config::load().provider;
            assert_eq!(after.default_model, before.default_model);
            assert_eq!(after.default_provider, before.default_provider);
        });
    }
}

#[test]
fn startup_pool_excluded_oauth_default_is_not_a_pool_identity() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let pool = startup_pool_fixture();
        crate::config::Config::set_default_model(
            Some("openai-oauth@openai-3:gpt-5.5"),
            Some("openai-oauth"),
        )
        .unwrap();
        pool.save().unwrap();
        let router = MultiProvider::new_fast();
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-3"));
        assert_eq!(
            router
                .fork_for_new_session()
                .oauth_account_label()
                .as_deref(),
            Some("openai-3")
        );
    });
}

#[test]
fn startup_pool_claude_default_distinguishes_api_only_auto_from_oauth_alias() {
    for oauth in [false, true] {
        with_clean_provider_test_env(|| {
            let runtime = enter_test_runtime();
            let _guard = runtime.enter();
            let mut pool = startup_pool_fixture();
            crate::env::set_var("ANTHROPIC_API_KEY", "sk-anthropic-test");
            if oauth {
                let label = auth::claude::upsert_account(auth::claude::AnthropicAccount {
                    label: "claude-test".into(),
                    access: "access".into(),
                    refresh: "refresh".into(),
                    expires: chrono::Utc::now().timestamp_millis() + 86_400_000,
                    email: None,
                    subscription_type: Some("max".into()),
                    scopes: vec![],
                })
                .unwrap();
                pool.members.push(format!("claude:{label}"));
                pool.set_priority(&format!("claude:{label}"), 1);
            }
            pool.set_priority("openai:openai-1", 0);
            crate::config::Config::set_default_model(
                Some("claude-opus-4-6"),
                Some(if oauth { "anthropic-oauth" } else { "claude" }),
            )
            .unwrap();
            pool.save().unwrap();
            let router = MultiProvider::new_fast();
            for provider in [router.fork(), router.fork_for_new_session()] {
                if oauth {
                    assert_eq!(provider.oauth_account_label().as_deref(), Some("openai-1"));
                } else {
                    assert_eq!(provider.name(), "Claude");
                    assert_eq!(provider.model(), "claude-opus-4-6");
                    assert_eq!(
                        provider.active_resolved_credential(),
                        Some(jcode_provider_core::ResolvedCredential::ApiKey)
                    );
                }
            }
        });
    }
}

#[test]
fn startup_pool_compatible_aliases_rotate_only_enrolled_saved_logins() {
    for hint in [
        "openai-compatible",
        "compat",
        "custom",
        "openai_compatible",
        " Compat ",
    ] {
        for enrolled in [true, false] {
            with_clean_provider_test_env(|| {
                let runtime = enter_test_runtime();
                let _guard = runtime.enter();
                let mut pool = startup_pool_fixture();
                crate::env::set_var("OPENAI_COMPAT_API_KEY", "sk-compatible-test");
                crate::config::Config::set_default_model(Some("gpt-5.5"), Some(hint)).unwrap();
                if enrolled {
                    pool.members.push("openai-compatible".into());
                } else {
                    pool.excluded.push("openai-compatible".into());
                }
                pool.save().unwrap();
                let router = MultiProvider::new_fast();
                assert_eq!(
                    router.oauth_account_label().as_deref(),
                    enrolled.then_some("openai-1"),
                    "{hint}"
                );
                assert_eq!(
                    router
                        .fork_for_new_session()
                        .oauth_account_label()
                        .as_deref(),
                    enrolled.then_some("openai-1"),
                    "{hint}"
                );
                if !enrolled {
                    assert_eq!(
                        ProviderRegistry::new(&router)
                            .active_compatible_profile_id()
                            .as_deref(),
                        Some("openai-compatible")
                    );
                }
            });
        }
    }
}

#[test]
fn startup_pool_uses_latest_scoped_opus_without_retargeting_existing_sessions() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        let label = "claude-1";
        auth::claude::upsert_account(auth::claude::AnthropicAccount {
            label: label.into(),
            access: "fixture-access".into(),
            refresh: "fixture-refresh".into(),
            expires: chrono::Utc::now().timestamp_millis() + 86_400_000,
            email: None,
            subscription_type: Some("max".into()),
            scopes: vec![],
        })
        .unwrap();
        auth::claude::set_active_account_override(Some(label.into()));
        crate::auth::account_pool::AccountPool {
            members: vec![format!("claude:{label}")],
            ..Default::default()
        }
        .save()
        .unwrap();
        external::register_external_provider(external::ANTHROPIC_RUNTIME, || {
            Arc::new(StubExternalRuntime::new(
                "anthropic",
                "Anthropic",
                "https",
                &["claude-opus-5-5", "claude-opus-5-6", "claude-opus-72-10"],
            )) as Arc<dyn Provider>
        });
        let discover = |latest: &str| {
            let catalog = models::parse_anthropic_model_catalog(&serde_json::json!({
                "data": [
                    {"id": "claude-opus-5-5", "type": "model"},
                    {"id": latest, "type": "model"},
                    {"id": "claude-opus-5-6", "type": "model"},
                    {"id": "claude-sonnet-99", "type": "model"}
                ],
                "has_more": false
            }));
            models::populate_anthropic_models_for_scope(
                "oauth::claude-1",
                catalog.available_models,
            );
        };
        crate::config::Config::set_default_model(None, None).unwrap();
        discover("claude-opus-5-6");
        let existing = MultiProvider::new_fast();
        assert_eq!(existing.oauth_account_label().as_deref(), Some(label));
        assert_eq!(existing.model(), "claude-opus-5-6");
        discover("claude-opus-72-10");
        assert_eq!(existing.fork_for_new_session().model(), "claude-opus-72-10");
        assert_eq!(existing.model(), "claude-opus-5-6");
        {
            let _model = jcode_env::EnvVarGuard::set("JCODE_ANTHROPIC_MODEL", "claude-opus-5-5");
            bump_catalog_generation();
            for _ in 0..2 {
                let pinned = existing.fork_for_new_session();
                assert_eq!(pinned.model(), "claude-opus-5-5");
                assert_eq!(pinned.oauth_account_label().as_deref(), Some(label));
            }
        }
        crate::config::Config::set_default_model(Some("claude-opus-5-5"), Some("claude")).unwrap();
        assert_eq!(existing.fork_for_new_session().model(), "claude-opus-5-5");
    });
}

#[test]
fn startup_pool_selects_newest_named_flagship_without_overwriting_explicit_default() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _guard = runtime.enter();
        startup_pool_fixture();
        // Register a fixture that can actually execute the discovered future
        // routes. The shared static-only stub deliberately rejects unknown ids.
        external::register_external_provider(external::OPENAI_RUNTIME, || {
            Arc::new(StubExternalRuntime::new(
                "openai",
                "OpenAI",
                "https",
                &["gpt-6.1-sol", "gpt-6.2-astra", "gpt-99-mini"],
            )) as Arc<dyn Provider>
        });

        for label in ["openai-1", "openai-2"] {
            models::populate_account_models_for_scope(
                label,
                vec![
                    "gpt-6.1-sol".into(),
                    "gpt-6.2-astra".into(),
                    "gpt-99-mini".into(),
                ],
            );
        }
        crate::config::Config::set_default_model(None, None).unwrap();
        let router = MultiProvider::new_fast();
        assert_eq!(router.oauth_account_label().as_deref(), Some("openai-1"));
        assert_eq!(router.model(), "gpt-6.2-astra");
        {
            let _model = jcode_env::EnvVarGuard::set("JCODE_OPENAI_MODEL", "gpt-6.1-sol");
            bump_catalog_generation();
            assert_eq!(router.fork_for_new_session().model(), "gpt-6.1-sol");
        }
        crate::config::Config::set_default_model(Some("gpt-6.1-sol"), Some("openai")).unwrap();
        let explicit = MultiProvider::new_fast();
        assert_eq!(explicit.model(), "gpt-6.1-sol");
    });
}

#[test]
fn scoped_openai_best_model_prefers_future_named_flagship_but_not_unavailable_routes() {
    with_clean_provider_test_env(|| {
        for (scope, future) in [
            ("named-future-a", "gpt-6.2-astra"),
            ("named-future-b", "gpt-42.7-aurora"),
        ] {
            models::populate_account_models_for_scope(
                scope,
                vec!["gpt-6.1-sol".into(), future.into(), "gpt-99-mini".into()],
            );
            assert_eq!(
                models::get_best_available_openai_model_for_scope(scope).as_deref(),
                Some(future)
            );
            models::record_model_unavailable_for_scope(
                scope,
                future,
                "unsupported for this credential",
            );
            assert_eq!(
                models::get_best_available_openai_model_for_scope(scope).as_deref(),
                Some("gpt-6.1-sol")
            );
        }
    });
}
