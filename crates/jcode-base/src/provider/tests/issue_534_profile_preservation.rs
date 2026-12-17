#[test]
fn test_named_profile_survives_failed_openrouter_switch_then_transitions_on_success() {
    with_clean_provider_test_env(|| {
        let jcode_home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
        std::fs::write(
            std::path::PathBuf::from(jcode_home).join("config.toml"),
            r#"
[providers.my-gateway]
type = "openai-compatible"
base_url = "https://example.com/proxy/openai"
auth = "none"
default_model = "vendor/my-model"

[[providers.my-gateway.models]]
id = "vendor/my-model"
input = ["text"]
"#,
        )
        .expect("write test config.toml");
        crate::config::invalidate_config_cache();
        external::register_openrouter_factory(|spec| {
            use external::OpenRouterRuntimeSpec;
            use jcode_provider_openrouter_runtime::OpenRouterProvider;
            let provider: Arc<dyn Provider> = match spec {
                OpenRouterRuntimeSpec::OpenRouterApiKey => {
                    if jcode_env::var_os("OPENROUTER_API_KEY").is_none() {
                        anyhow::bail!("OPENROUTER_API_KEY is not configured");
                    }
                    Arc::new(StubExternalRuntime::new(
                        "openrouter",
                        "OpenRouter",
                        "openrouter",
                        &["openrouter/owl-alpha"],
                    ))
                }
                OpenRouterRuntimeSpec::Default => Arc::new(OpenRouterProvider::new()?),
                OpenRouterRuntimeSpec::CompatibleProfile(profile) => Arc::new(
                    OpenRouterProvider::new_openai_compatible_profile_runtime(profile)?,
                ),
                OpenRouterRuntimeSpec::NamedProfile { name, config } => Arc::new(
                    OpenRouterProvider::new_named_openai_compatible(&name, &config)?,
                ),
            };
            Ok(provider)
        });

        let provider = MultiProvider {
            anthropic: RwLock::new(None),
            openai: RwLock::new(None),
            copilot_api: RwLock::new(None),
            antigravity: RwLock::new(None),
            gemini: RwLock::new(None),
            cursor: RwLock::new(None),
            cursor_acp: RwLock::new(None),
            bedrock: RwLock::new(None),
            openrouter: RwLock::new(None),
            openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
            active_openai_compatible_profile: RwLock::new(None),
            session_id: RwLock::new(None),
            working_dir: RwLock::new(None),
            active: RwLock::new(ActiveProvider::Claude),
            active_external: RwLock::new(None),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: None,
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        provider
            .set_model("my-gateway:vendor/my-model")
            .expect("named profile model should be selectable");
        assert_eq!(
            ProviderRegistry::new(&provider).active_compatible_profile_id(),
            Some("my-gateway".to_string())
        );

        let err = provider
            .set_model("openrouter:openrouter/owl-alpha")
            .expect_err("OpenRouter switch without credentials should fail");
        assert!(
            err.to_string().contains("OPENROUTER_API_KEY"),
            "unexpected missing-credential error: {err:#}"
        );
        assert_eq!(provider.active_provider(), ActiveProvider::OpenRouter);
        assert_eq!(provider.model(), "vendor/my-model");
        assert_eq!(
            ProviderRegistry::new(&provider).active_compatible_profile_id(),
            Some("my-gateway".to_string()),
            "failed switch must preserve the active named profile"
        );

        crate::env::set_var("OPENROUTER_API_KEY", "test-openrouter-key");
        let err = provider
            .set_model("openrouter:not-in-openrouter-catalog")
            .expect_err("OpenRouter switch with an invalid model should fail");
        assert!(
            err.to_string().contains("Unsupported OpenRouter model"),
            "unexpected model-validation error: {err:#}"
        );
        assert_eq!(provider.model(), "vendor/my-model");
        assert_eq!(
            ProviderRegistry::new(&provider).active_compatible_profile_id(),
            Some("my-gateway".to_string()),
            "failed model validation must preserve the active named profile"
        );
        assert!(
            provider.openrouter_provider().is_none(),
            "failed model validation must not install the candidate OpenRouter runtime"
        );

        provider
            .set_model("openrouter:openrouter/owl-alpha")
            .expect("credentialed OpenRouter switch should succeed");
        assert_eq!(provider.active_provider(), ActiveProvider::OpenRouter);
        assert_eq!(provider.model(), "openrouter/owl-alpha");
        assert_eq!(
            ProviderRegistry::new(&provider).active_compatible_profile_id(),
            None,
            "successful switch must clear the prior named profile"
        );
    });
}

#[test]
fn test_fork_preserves_named_anthropic_and_openai_compatible_profiles() {
    with_clean_provider_test_env(|| {
        struct ProfileAwareAnthropicStub {
            model: RwLock<String>,
            profile_id: Option<String>,
            captured_random_headers: Option<String>,
        }

        #[async_trait]
        impl Provider for ProfileAwareAnthropicStub {
            async fn complete(
                &self,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                _system: &str,
                _resume_session_id: Option<&str>,
            ) -> Result<EventStream> {
                anyhow::bail!("stub")
            }

            fn name(&self) -> &str {
                "anthropic"
            }

            fn model(&self) -> String {
                self.model.read().unwrap().clone()
            }

            fn set_model(&self, model: &str) -> Result<()> {
                *self.model.write().unwrap() = model.to_string();
                Ok(())
            }

            fn available_models(&self) -> Vec<&'static str> {
                vec!["claude-sonnet-4-6"]
            }

            fn named_provider_profile_id(&self) -> Option<String> {
                self.profile_id.clone()
            }

            fn fork(&self) -> Arc<dyn Provider> {
                Arc::new(Self {
                    model: RwLock::new(self.model()),
                    profile_id: self.profile_id.clone(),
                    captured_random_headers: self.captured_random_headers.clone(),
                })
            }
        }

        let jcode_home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME should be set");
        std::fs::write(
            std::path::PathBuf::from(jcode_home).join("config.toml"),
            r#"
[providers.corp-claude]
type = "anthropic-compatible"
base_url = "https://example.com/anthropic/v1"
auth = "none"
default_model = "claude-sonnet-4-6"
random_headers_rotation_requests = 3

[providers.corp-claude.random_headers]
x-tenant = ["a", "b"]

[providers.my-gateway]
type = "openai-compatible"
base_url = "https://example.com/openai/v1"
auth = "none"
default_model = "vendor/my-model"
random_headers_rotation_requests = 3

[providers.my-gateway.random_headers]
x-tenant = ["a", "b"]
"#,
        )
        .expect("write test config.toml");
        crate::config::invalidate_config_cache();

        let anthropic_builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let anthropic_builds_hook = Arc::clone(&anthropic_builds);
        external::register_external_provider_fallible(external::ANTHROPIC_RUNTIME, move || {
            anthropic_builds_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let profile_id = jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE").ok();
            let captured_random_headers = jcode_env::var("JCODE_ANTHROPIC_RANDOM_HEADERS").ok();
            Some(Arc::new(ProfileAwareAnthropicStub {
                model: RwLock::new("claude-sonnet-4-6".to_string()),
                profile_id,
                captured_random_headers,
            }))
        });

        let openrouter_builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let openrouter_builds_hook = Arc::clone(&openrouter_builds);
        external::register_openrouter_factory(move |spec| {
            openrouter_builds_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            use external::OpenRouterRuntimeSpec;
            use jcode_provider_openrouter_runtime::OpenRouterProvider;
            let provider: Arc<dyn Provider> = match spec {
                OpenRouterRuntimeSpec::NamedProfile { name, config } => Arc::new(
                    OpenRouterProvider::new_named_openai_compatible(&name, &config)?,
                ),
                OpenRouterRuntimeSpec::Default => Arc::new(OpenRouterProvider::new()?),
                OpenRouterRuntimeSpec::OpenRouterApiKey => {
                    Arc::new(OpenRouterProvider::new_openrouter_api_key_runtime()?)
                }
                OpenRouterRuntimeSpec::CompatibleProfile(profile) => Arc::new(
                    OpenRouterProvider::new_openai_compatible_profile_runtime(profile)?,
                ),
            };
            Ok(provider)
        });

        let provider = MultiProvider {
            anthropic: RwLock::new(None),
            openai: RwLock::new(None),
            copilot_api: RwLock::new(None),
            antigravity: RwLock::new(None),
            gemini: RwLock::new(None),
            cursor: RwLock::new(None),
            cursor_acp: RwLock::new(None),
            bedrock: RwLock::new(None),
            openrouter: RwLock::new(None),
            openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
            active_openai_compatible_profile: RwLock::new(None),
            session_id: RwLock::new(None),
            working_dir: RwLock::new(None),
            active: RwLock::new(ActiveProvider::Claude),
            active_external: RwLock::new(None),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: None,
            catalog_scope: next_catalog_scope(),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };

        // 1. Named Anthropic-compatible profile survives MultiProvider::fork without rebuilding.
        provider
            .set_model("corp-claude:claude-sonnet-4-6")
            .expect("select named anthropic profile");
        assert_eq!(anthropic_builds.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            jcode_env::var_os("JCODE_ANTHROPIC_RANDOM_HEADERS").is_none(),
            "env bridge should be cleared after building named anthropic runtime"
        );

        let forked_anthropic = provider.fork();
        assert_eq!(
            anthropic_builds.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fork must reuse forked anthropic runtime instead of rebuilding from cleared env"
        );
        assert_eq!(forked_anthropic.model(), "claude-sonnet-4-6");
        let switch_req = provider.fork_model_switch_request(ActiveProvider::Claude, "claude-sonnet-4-6");
        assert_eq!(switch_req, "corp-claude:claude-sonnet-4-6");

        // 2. Named OpenAI-compatible profile survives MultiProvider::fork without rebuilding.
        provider
            .set_model("my-gateway:vendor/my-model")
            .expect("select named openai-compatible profile");
        assert_eq!(openrouter_builds.load(std::sync::atomic::Ordering::SeqCst), 1);

        let forked_openai = provider.fork();
        assert_eq!(
            openrouter_builds.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fork must reuse forked openai-compatible profile runtime instead of rebuilding"
        );
        assert_eq!(forked_openai.model(), "vendor/my-model");

        // 3. Switching back to official Claude replaces the named anthropic runtime.
        provider
            .set_model("claude:claude-sonnet-4-6")
            .expect("switch back to official claude");
        assert_eq!(anthropic_builds.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            provider
                .anthropic_provider()
                .and_then(|p| p.named_provider_profile_id()),
            None
        );
    });
}
