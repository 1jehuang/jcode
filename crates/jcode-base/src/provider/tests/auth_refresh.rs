#[derive(Clone)]
struct SetModelAuthRefreshMockProvider {
    refreshed: Arc<std::sync::atomic::AtomicBool>,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
    selected_model: Arc<std::sync::Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl Provider for SetModelAuthRefreshMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        unimplemented!("SetModelAuthRefreshMockProvider")
    }

    fn name(&self) -> &str {
        "set-model-auth-refresh-mock"
    }

    fn model(&self) -> String {
        self.selected_model
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "gpt-5.4".to_string())
    }

    fn set_model(&self, model: &str) -> Result<()> {
        self.attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if !self.refreshed.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("Claude credentials not available");
        }
        *self.selected_model.lock().unwrap() = Some(model.to_string());
        Ok(())
    }

    fn on_auth_changed(&self) {
        self.refreshed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[test]
fn test_set_model_with_auth_refresh_reloads_auth_and_retries_once() {
    let provider = SetModelAuthRefreshMockProvider {
        refreshed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        attempts: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        selected_model: Arc::new(std::sync::Mutex::new(None)),
    };

    set_model_with_auth_refresh(&provider, "claude-opus-4-6").expect("auth refresh retry succeeds");

    assert!(provider.refreshed.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        provider.attempts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "restore should try once, reload auth, then retry once"
    );
    assert_eq!(provider.model(), "claude-opus-4-6");
}

#[test]
fn test_on_auth_changed_hot_initializes_openai_and_marks_routes_available() {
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

        crate::auth::codex::upsert_account_from_tokens(
            "openai-1",
            "test-access-token",
            "test-refresh-token",
            None,
            None,
        )
        .expect("save test OpenAI auth");

        provider.on_auth_changed();

        assert!(provider.openai_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "OpenAI"
                && route.api_method_kind() == ModelRouteApiMethod::OpenAIOAuth
                && jcode_provider_core::oauth_account_label(&route.api_method)
                    == crate::auth::codex::active_account_label().as_deref()
                && route.available
        }));
    });
}

#[test]
fn test_on_auth_changed_refreshes_existing_openai_provider_credentials() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        crate::auth::codex::upsert_account_from_tokens(
            "openai-1",
            "stale-access-token",
            "test-refresh-token",
            None,
            None,
        )
        .expect("save stale test OpenAI auth");

        // The concrete OpenAI runtime lives downstream; token refresh itself is
        // covered by jcode-provider-openai-runtime's tests. Here we assert the
        // MultiProvider wiring: on_auth_changed must call reload_credentials()
        // on an existing OpenAI runtime instead of replacing it.
        let existing = test_openai_runtime();

        crate::auth::codex::upsert_account_from_tokens(
            "openai-1",
            "fresh-access-token",
            "test-refresh-token",
            None,
            None,
        )
        .expect("save fresh test OpenAI auth");

        let provider = MultiProvider {
            anthropic: RwLock::new(None),
            openai: RwLock::new(Some(Arc::clone(&existing) as Arc<dyn Provider>)),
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

        provider.on_auth_changed();

        let openai = provider
            .openai_provider()
            .expect("existing openai provider");
        assert!(
            Arc::ptr_eq(&openai, &(existing as Arc<dyn Provider>)),
            "on_auth_changed must reload credentials in place, not replace the runtime"
        );
    });
}

#[test]
fn test_on_auth_changed_hot_initializes_anthropic_and_marks_routes_available() {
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
            active: RwLock::new(ActiveProvider::Claude),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::Claude),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
            label: "claude-1".to_string(),
            access: "test-access-token".to_string(),
            refresh: "test-refresh-token".to_string(),
            expires: i64::MAX,
            email: None,
            scopes: Vec::new(),
            subscription_type: None,
        })
        .expect("save test Claude auth");

        provider.on_auth_changed();

        assert!(provider.anthropic_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "Anthropic"
                && route.api_method_kind() == ModelRouteApiMethod::ClaudeOAuth
                && jcode_provider_core::oauth_account_label(&route.api_method)
                    == crate::auth::claude::active_account_label().as_deref()
                && route.available
        }));
    });
}

#[test]
fn test_on_auth_changed_hot_initializes_anthropic_from_api_key_and_marks_routes_available() {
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
            active: RwLock::new(ActiveProvider::Claude),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::Claude),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        crate::provider_catalog::save_env_value_to_env_file(
            "ANTHROPIC_API_KEY",
            "anthropic.env",
            Some("sk-ant-test-key"),
        )
        .expect("save test Anthropic API key");

        provider.on_auth_changed();

        assert!(provider.anthropic_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "Anthropic" && route.api_method == "claude-api" && route.available
        }));
    });
}

#[test]
fn test_startup_initializes_anthropic_from_saved_api_key_and_marks_routes_available() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        crate::provider_catalog::save_env_value_to_env_file(
            "ANTHROPIC_API_KEY",
            "anthropic.env",
            Some("sk-ant-test-key"),
        )
        .expect("save test Anthropic API key");

        crate::auth::AuthStatus::invalidate_cache();
        let provider = MultiProvider::new_with_auth_status(crate::auth::AuthStatus::check());

        assert!(provider.anthropic_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "Anthropic" && route.api_method == "claude-api" && route.available
        }));
    });
}

#[test]
fn test_anthropic_model_routes_keep_plain_4_6_available_without_extra_usage() {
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
            active: RwLock::new(ActiveProvider::Claude),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::Claude),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
            label: "claude-1".to_string(),
            access: "test-access-token".to_string(),
            refresh: "test-refresh-token".to_string(),
            expires: i64::MAX,
            email: None,
            scopes: Vec::new(),
            subscription_type: None,
        })
        .expect("save test Claude auth");

        provider.on_auth_changed();

        let routes = provider.model_routes();
        let plain_opus = routes
            .iter()
            .find(|route| {
                route.provider == "Anthropic"
                    && route.api_method_kind() == ModelRouteApiMethod::ClaudeOAuth
                    && jcode_provider_core::oauth_account_label(&route.api_method)
                        == crate::auth::claude::active_account_label().as_deref()
                    && route.model == "claude-opus-4-6"
            })
            .expect("plain opus route");
        assert!(plain_opus.available);
        let label = crate::auth::claude::active_account_label().expect("saved Claude account");
        assert_eq!(plain_opus.detail, format!("account {label}"));

        let opus_1m = routes
            .iter()
            .find(|route| {
                route.provider == "Anthropic"
                    && route.api_method_kind() == ModelRouteApiMethod::ClaudeOAuth
                    && jcode_provider_core::oauth_account_label(&route.api_method)
                        == crate::auth::claude::active_account_label().as_deref()
                    && route.model == "claude-opus-4-6[1m]"
            })
            .expect("1m opus route");
        assert!(!opus_1m.available);
        assert_eq!(
            opus_1m.detail,
            format!("account {label} · requires extra usage")
        );
    });
}

#[test]
fn test_on_auth_changed_hot_initializes_openrouter_and_marks_routes_available() {
    with_clean_provider_test_env(|| {
        with_env_var("OPENROUTER_API_KEY", "test-openrouter-key", || {
            with_env_var("JCODE_OPENROUTER_MODEL_CATALOG", "0", || {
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
                    active: RwLock::new(ActiveProvider::OpenRouter),
                    startup_notices: RwLock::new(Vec::new()),
                    initial_provider: Some(ActiveProvider::OpenRouter),
                    catalog_scope: next_catalog_scope(),
                    routes_memo: std::sync::Mutex::new(None),
                    post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                };

                provider.on_auth_changed();

                assert!(provider.openrouter.read().unwrap().is_some());
                assert!(
                    provider
                        .model_routes()
                        .iter()
                        .any(|route| { route.api_method == "openrouter" && route.available })
                );
            })
        })
    });
}

#[test]
fn test_on_auth_changed_preserves_openrouter_model_and_explicit_provider_pin() {
    with_clean_provider_test_env(|| {
        with_env_var("OPENROUTER_API_KEY", "test-openrouter-key", || {
            with_env_var("JCODE_OPENROUTER_MODEL_CATALOG", "0", || {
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
                    active: RwLock::new(ActiveProvider::OpenRouter),
                    startup_notices: RwLock::new(Vec::new()),
                    initial_provider: Some(ActiveProvider::OpenRouter),
                    catalog_scope: next_catalog_scope(),
                    routes_memo: std::sync::Mutex::new(None),
                    post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                };

                provider.on_auth_changed();
                provider
                    .set_model("openrouter:z-ai/glm-5.2@Novita")
                    .expect("set explicitly pinned OpenRouter model");
                let original = provider.openrouter_provider().expect("OpenRouter runtime");

                provider.on_auth_changed();

                let replacement = provider
                    .openrouter_provider()
                    .expect("replacement OpenRouter runtime");
                assert!(!Arc::ptr_eq(&original, &replacement));
                assert_eq!(provider.model(), "z-ai/glm-5.2");
                assert_eq!(
                    provider
                        .explicit_provider_pin_for_current_model()
                        .as_deref(),
                    Some("Novita")
                );
            })
        })
    });
}

#[test]
fn test_on_auth_changed_keeps_openrouter_slot_cooldown() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();
        let provider = bare_multi_provider();

        crate::provider::record_provider_unavailable_for_account("openrouter", "old 401");
        assert!(
            crate::provider::provider_unavailability_detail_for_account("openrouter").is_some(),
            "precondition: slot cooldown recorded"
        );

        provider.on_auth_changed();

        assert!(
            crate::provider::provider_unavailability_detail_for_account("openrouter").is_some(),
            "on_auth_changed also runs from use-site auth reconciliation, which is not a login"
        );

        // The cooldown ledger is process-global and `with_clean_provider_test_env`
        // does not reset it, so do not leak the simulated 401 into later tests.
        crate::provider::clear_provider_unavailable_for_account("openrouter");
    });
}

/// `session_restore` retries `set_model` on an already-open session by asking
/// the provider to reload auth from disk. That is not a renewed login, so a
/// genuine `openrouter` cooldown must survive it.
#[test]
fn test_on_auth_changed_preserve_current_provider_keeps_openrouter_slot_cooldown() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();
        let provider = bare_multi_provider();

        crate::provider::record_provider_unavailable_for_account("openrouter", "old 401");
        assert!(
            crate::provider::provider_unavailability_detail_for_account("openrouter").is_some(),
            "precondition: slot cooldown recorded"
        );

        provider.on_auth_changed_preserve_current_provider();

        assert!(
            crate::provider::provider_unavailability_detail_for_account("openrouter").is_some(),
            "reloading auth for an open session is not a login; cooldown must stay"
        );

        crate::provider::clear_provider_unavailable_for_account("openrouter");
    });
}

/// `reconcile_auth_if_provider_missing` runs `on_auth_changed` when a use site
/// finds a provider slot empty (for example restoring a session whose Claude
/// route is unavailable). That is a disk reload, not a renewed login, so it must
/// not erase a valid `openrouter` cooldown recorded by another session.
#[test]
fn test_reconcile_auth_if_provider_missing_keeps_openrouter_slot_cooldown() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();
        let provider = bare_multi_provider();

        crate::provider::record_provider_unavailable_for_account("openrouter", "old 401");
        assert!(
            crate::provider::provider_unavailability_detail_for_account("openrouter").is_some(),
            "precondition: slot cooldown recorded"
        );

        // `bare_multi_provider` has no Claude runtime and no credentials on disk,
        // so reconciling the Claude slot reloads auth from disk and still comes
        // up empty.
        assert!(!provider.provider_slot_available(ActiveProvider::Claude));
        assert!(
            !provider.reconcile_auth_if_provider_missing(ActiveProvider::Claude),
            "precondition: Claude slot stays unavailable"
        );

        assert!(
            crate::provider::provider_unavailability_detail_for_account("openrouter").is_some(),
            "a disk-only auth reconcile must not clear another session's slot cooldown"
        );

        crate::provider::clear_provider_unavailable_for_account("openrouter");
    });
}

fn bare_multi_provider() -> MultiProvider {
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
        active: RwLock::new(ActiveProvider::OpenRouter),
        startup_notices: RwLock::new(Vec::new()),
        initial_provider: Some(ActiveProvider::OpenRouter),
        catalog_scope: next_catalog_scope(),
        routes_memo: std::sync::Mutex::new(None),
        post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    }
}

#[test]
fn test_on_auth_changed_hot_initializes_copilot_and_marks_routes_available() {
    with_clean_provider_test_env(|| {
        with_env_var("GITHUB_TOKEN", "gho_test_token", || {
            crate::auth::AuthStatus::invalidate_cache();
            let runtime = enter_test_runtime();
            let _enter = runtime.enter();

            // The concrete Copilot runtime lives downstream; register the
            // shared test stub through the composition-root registry.
            external::register_external_provider(external::COPILOT_RUNTIME, || {
                test_copilot_runtime()
            });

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
                active: RwLock::new(ActiveProvider::Copilot),
                startup_notices: RwLock::new(Vec::new()),
                initial_provider: Some(ActiveProvider::Copilot),
                catalog_scope: next_catalog_scope(),
                routes_memo: std::sync::Mutex::new(None),
                post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            };

            provider.on_auth_changed();

            assert!(provider.copilot_api.read().unwrap().is_some());
            assert!(provider.model_routes().iter().any(|route| {
                route.provider == "Copilot" && route.api_method == "copilot" && route.available
            }));
        })
    });
}

#[test]
fn test_startup_initializes_antigravity_from_official_cli() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        // The concrete Antigravity runtime lives downstream; register the
        // shared test stub through the composition-root registry.
        external::register_external_provider(external::ANTIGRAVITY_RUNTIME, || {
            test_antigravity_runtime()
        });

        crate::auth::antigravity::save_tokens(&crate::auth::antigravity::AntigravityTokens {
            access_token: "expired-access-token".to_string(),
            refresh_token: "refresh-token".to_string(),
            expires_at: 1,
            email: None,
            project_id: None,
        })
        .expect("save expired antigravity auth");
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", std::env::current_exe().unwrap());

        let auth_status = crate::auth::AuthStatus::check_fast();
        let provider = MultiProvider::from_auth_status(auth_status);

        assert!(provider.antigravity_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "Antigravity" && route.api_method == "https" && route.available
        }));
    });
}

#[test]
fn test_on_auth_changed_hot_initializes_antigravity_from_official_cli() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        // The concrete Antigravity runtime lives downstream; register the
        // shared test stub through the composition-root registry.
        external::register_external_provider(external::ANTIGRAVITY_RUNTIME, || {
            test_antigravity_runtime()
        });

        crate::auth::antigravity::save_tokens(&crate::auth::antigravity::AntigravityTokens {
            access_token: "expired-access-token".to_string(),
            refresh_token: "refresh-token".to_string(),
            expires_at: 1,
            email: None,
            project_id: None,
        })
        .expect("save expired antigravity auth");
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", std::env::current_exe().unwrap());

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
            active: RwLock::new(ActiveProvider::Antigravity),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::Antigravity),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        provider.on_auth_changed();

        assert!(provider.antigravity_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "Antigravity" && route.api_method == "https" && route.available
        }));
    });
}

#[test]
fn test_multi_provider_antigravity_routes_do_not_include_legacy_duplicate_entries() {
    let provider = MultiProvider {
        anthropic: RwLock::new(None),
        openai: RwLock::new(None),
        copilot_api: RwLock::new(None),
        antigravity: RwLock::new(Some(test_antigravity_runtime())),
        gemini: RwLock::new(None),
        cursor: RwLock::new(None),
        bedrock: RwLock::new(None),
        openrouter: RwLock::new(None),
        openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
        active_openai_compatible_profile: RwLock::new(None),
        session_id: RwLock::new(None),
        active: RwLock::new(ActiveProvider::Antigravity),
        startup_notices: RwLock::new(Vec::new()),
        initial_provider: Some(ActiveProvider::Antigravity),
        catalog_scope: next_catalog_scope(),
        routes_memo: std::sync::Mutex::new(None),
        post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };

    let routes = provider.model_routes();
    assert!(routes.iter().any(|route| {
        route.provider == "Antigravity" && route.api_method == "https" && route.available
    }));
    assert!(
        !routes
            .iter()
            .any(|route| { route.provider == "Antigravity" && route.api_method == "antigravity" }),
        "legacy duplicate antigravity routes should not be emitted: {:?}",
        routes
    );
}

#[test]
fn test_summarize_model_catalog_refresh_ignores_display_only_age_suffix_changes() {
    let summary = summarize_model_catalog_refresh(
        vec!["anthropic/claude-sonnet-4".to_string()],
        vec!["anthropic/claude-sonnet-4".to_string()],
        vec![ModelRoute {
            model: "anthropic/claude-sonnet-4".to_string(),
            provider: "Fireworks".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: "fast, 5m ago".to_string(),
            usage: None,
            cheapness: None,
        }],
        vec![ModelRoute {
            model: "anthropic/claude-sonnet-4".to_string(),
            provider: "Fireworks".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: "fast, 6m ago".to_string(),
            usage: None,
            cheapness: None,
        }],
    );

    assert_eq!(
        summary.routes_changed, 0,
        "age-only detail churn should be ignored"
    );
}

#[test]
fn test_summarize_model_catalog_refresh_still_counts_meaningful_detail_changes() {
    let summary = summarize_model_catalog_refresh(
        vec!["anthropic/claude-sonnet-4".to_string()],
        vec!["anthropic/claude-sonnet-4".to_string()],
        vec![ModelRoute {
            model: "anthropic/claude-sonnet-4".to_string(),
            provider: "Fireworks".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: "fast, 5m ago".to_string(),
            usage: None,
            cheapness: None,
        }],
        vec![ModelRoute {
            model: "anthropic/claude-sonnet-4".to_string(),
            provider: "Fireworks".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: "cached, 6m ago".to_string(),
            usage: None,
            cheapness: None,
        }],
    );

    assert_eq!(summary.routes_changed, 1);
}

#[test]
fn test_on_auth_changed_hot_initializes_gemini_and_marks_routes_available() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        // The concrete Gemini runtime lives downstream in
        // jcode-provider-gemini-runtime, so base tests register a stub through
        // the same composition-root registry the binary uses. This also
        // exercises the external-provider hot-init path end to end.
        struct StubGeminiRuntime;
        #[async_trait::async_trait]
        impl Provider for StubGeminiRuntime {
            async fn complete(
                &self,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                _system: &str,
                _resume_session_id: Option<&str>,
            ) -> anyhow::Result<EventStream> {
                anyhow::bail!("stub gemini runtime does not stream")
            }
            fn name(&self) -> &'static str {
                "gemini"
            }
            fn model(&self) -> String {
                "gemini-2.5-pro".to_string()
            }
            fn available_models_display(&self) -> Vec<String> {
                vec!["gemini-2.5-pro".to_string()]
            }
            fn fork(&self) -> std::sync::Arc<dyn Provider> {
                std::sync::Arc::new(StubGeminiRuntime)
            }
        }
        external::register_external_provider(external::GEMINI_RUNTIME, || {
            std::sync::Arc::new(StubGeminiRuntime)
        });

        crate::auth::gemini::save_tokens(&crate::auth::gemini::GeminiTokens {
            access_token: "test-access-token".to_string(),
            refresh_token: "test-refresh-token".to_string(),
            expires_at: i64::MAX,
            email: None,
        })
        .expect("save test Gemini auth");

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
            active: RwLock::new(ActiveProvider::Gemini),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::Gemini),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        provider.on_auth_changed();

        assert!(provider.gemini_provider().is_some());
        assert!(provider.model_routes().iter().any(|route| {
            route.provider == "Gemini" && route.api_method == "code-assist-oauth" && route.available
        }));
    });
}

#[test]
fn test_on_auth_changed_hot_initializes_cursor_and_marks_routes_available() {
    with_clean_provider_test_env(|| {
        with_env_var("CURSOR_API_KEY", "cursor-test-key", || {
            crate::auth::AuthStatus::invalidate_cache();
            let runtime = enter_test_runtime();
            let _enter = runtime.enter();

            // The concrete Cursor runtime lives downstream in
            // jcode-provider-cursor-runtime; register the shared test stub
            // through the same composition-root registry the binary uses.
            external::register_external_provider(external::CURSOR_RUNTIME, || {
                test_cursor_runtime()
            });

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
                active: RwLock::new(ActiveProvider::Cursor),
                startup_notices: RwLock::new(Vec::new()),
                initial_provider: Some(ActiveProvider::Cursor),
                catalog_scope: next_catalog_scope(),
                routes_memo: std::sync::Mutex::new(None),
                post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            };

            provider.on_auth_changed();

            assert!(provider.cursor.read().unwrap().is_some());
            assert!(provider.model_routes().iter().any(|route| {
                route.provider == "Cursor" && route.api_method == "cursor" && route.available
            }));
        })
    });
}

#[test]
fn test_login_slot_cooldown_clear_keeps_account_scoped_cooldowns() {
    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        let previous_claude = crate::auth::claude::get_active_account_override();
        crate::auth::claude::set_active_account_override(Some("cooldown-keep-login".to_string()));
        record_provider_unavailable_for_account("openrouter", "401 Unauthorized");
        record_provider_unavailable_for_account("grok-build", "401 Unauthorized");
        record_provider_unavailable_for_account("anthropic-api", "401 Unauthorized");
        // A specific Claude login's cooldown belongs to that login, not to a
        // slot-keyed API-key login, and must survive.
        record_provider_unavailable_for_account("claude", "old refresh token rejected");
        assert!(provider_unavailability_detail_for_account("openrouter").is_some());
        assert!(provider_unavailability_detail_for_account("grok-build").is_some());
        assert!(provider_unavailability_detail_for_account("anthropic-api").is_some());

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
            initial_provider: Some(ActiveProvider::OpenRouter),
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        // Bare `on_auth_changed` also runs from disk reconciliation, so it must
        // leave all cooldowns alone until an explicit login clear runs.
        provider.on_auth_changed();
        assert!(provider_unavailability_detail_for_account("openrouter").is_some());
        assert!(provider_unavailability_detail_for_account("grok-build").is_some());
        assert!(provider_unavailability_detail_for_account("anthropic-api").is_some());
        assert!(provider_unavailability_detail_for_account("claude").is_some());

        // Explicit login completion clears only the matching runtime slot(s)
        // and leaves unrelated or account-scoped cooldowns untouched.
        clear_provider_unavailable_for_auth_provider("openai-compatible");
        assert!(
            provider_unavailability_detail_for_account("openrouter").is_none(),
            "openai-compatible login must clear the OpenRouter slot cooldown"
        );
        assert!(
            provider_unavailability_detail_for_account("grok-build").is_none(),
            "openai-compatible login must clear the paired grok-build slot cooldown"
        );
        assert!(
            provider_unavailability_detail_for_account("anthropic-api").is_some(),
            "openai-compatible login must not clear unrelated anthropic-api slot cooldown"
        );

        clear_provider_unavailable_for_auth_provider("claude-api");
        assert!(provider_unavailability_detail_for_account("anthropic-api").is_none());
        assert!(
            provider_unavailability_detail_for_account("claude").is_some(),
            "slot-keyed login clears must not clear a specific login's account-scoped cooldown"
        );

        clear_provider_unavailable_for_account("openrouter");
        clear_provider_unavailable_for_account("grok-build");
        clear_provider_unavailable_for_account("anthropic-api");
        clear_provider_unavailable_for_account("claude");
        crate::auth::claude::set_active_account_override(previous_claude);
    });
}
