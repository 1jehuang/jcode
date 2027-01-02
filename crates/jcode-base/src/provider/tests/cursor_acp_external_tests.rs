// Regression tests for the Cursor ACP external-runtime delegation paths
// (`owns_agent_loop`, `effective_reasoning_effort`) that must honor
// `active_external` instead of the stale `ActiveProvider` value.

#[test]
fn owns_agent_loop_follows_active_external_provider() {
    with_clean_provider_test_env(|| {
        let provider = multi_provider_with_cursor_acp_stub(Arc::new(StubExternalRuntime::new(
            "cursor-acp",
            "Cursor ACP",
            "cursor-acp",
            &["future-acp-2099"],
        )));
        // Antigravity owns its loop, so the pre-switch baseline must be true.
        *provider.active.write().unwrap() = ActiveProvider::Antigravity;
        *provider.antigravity.write().unwrap() = Some(Arc::new(AntigravityLoopStub));
        assert!(provider.owns_agent_loop(), "antigravity baseline");

        provider.set_active_provider_external(external::CURSOR_ACP_RUNTIME);
        assert!(
            !provider.owns_agent_loop(),
            "cursor-acp selection must not route prompts to antigravity"
        );
    });
}

/// Minimal antigravity-slot stub whose runtime owns its agent loop, unlike
/// `StubExternalRuntime` (trait default false).
struct AntigravityLoopStub;

#[async_trait::async_trait]
impl Provider for AntigravityLoopStub {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<EventStream> {
        anyhow::bail!("antigravity loop stub does not stream")
    }
    fn name(&self) -> &'static str {
        "antigravity"
    }
    fn owns_agent_loop(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

#[test]
fn effective_reasoning_effort_follows_active_external_provider() {
    with_clean_provider_test_env(|| {
        let cursor_acp = Arc::new(StubExternalRuntime::new(
            "cursor-acp",
            "Cursor ACP",
            "cursor-acp",
            &["future-acp-2099"],
        ));
        let provider = multi_provider_with_cursor_acp_stub(cursor_acp.clone());
        *provider.active.write().unwrap() = ActiveProvider::OpenRouter;
        provider.set_active_provider_external(external::CURSOR_ACP_RUNTIME);
        assert_eq!(
            provider.effective_reasoning_effort(),
            cursor_acp.effective_reasoning_effort(),
            "effective effort must come from the cursor-acp runtime"
        );
        assert_eq!(provider.effective_reasoning_effort(), None);
    });
}

#[test]
fn multi_provider_effective_reasoning_effort_delegates_to_openrouter_slot() {
    with_clean_provider_test_env(|| {
        let stub: Arc<dyn Provider> = Arc::new(SplitEffortStubProvider {
            name: "stub-openrouter",
            switchable: None,
            effective: Some("high"),
        });
        let provider = multi_provider_with_openrouter_stub(stub);

        assert_eq!(provider.reasoning_effort(), None);
        assert_eq!(
            provider.effective_reasoning_effort(),
            Some("high".to_string()),
            "MultiProvider must surface the slot's effective (display) effort"
        );
    });
}

#[test]
fn multi_provider_effective_reasoning_effort_defaults_to_switchable_when_set() {
    with_clean_provider_test_env(|| {
        // Live /effort is set: it must win, no extra_body fallback involved.
        let stub: Arc<dyn Provider> = Arc::new(SplitEffortStubProvider {
            name: "stub-openrouter",
            switchable: Some("low"),
            effective: Some("low"),
        });
        let provider = multi_provider_with_openrouter_stub(stub);

        assert_eq!(provider.reasoning_effort(), Some("low".to_string()));
        assert_eq!(provider.effective_reasoning_effort(), Some("low".to_string()));
    });
}

#[test]
fn multi_provider_effective_reasoning_effort_none_without_slot() {
    with_clean_provider_test_env(|| {
        let stub: Arc<dyn Provider> = Arc::new(SplitEffortStubProvider {
            name: "stub-openrouter",
            switchable: None,
            effective: None,
        });
        // Active provider has no OpenRouter slot: delegation returns None.
        let provider = multi_provider_with_openrouter_stub(stub);
        *provider.active.write().unwrap() = ActiveProvider::OpenAI;

        assert_eq!(provider.effective_reasoning_effort(), None);
    });
}
/// A daemon started with `--provider auto --model cursor-acp:<id>` must hand
/// its first client the cursor-acp route. The external runtime lives beside
/// the `ActiveProvider` enum, so the initial-selection replay used to rebuild
/// the request from the stale enum and the new session landed on another
/// provider or the default model.
#[test]
fn fork_for_new_session_replays_the_external_initial_selection() {
    with_clean_provider_test_env(|| {
        // `fork_for_new_session` reconstructs the orchestrator, which resolves
        // the runtime through the registry, exactly like the binary's
        // composition root does.
        external::register_external_provider(external::CURSOR_ACP_RUNTIME, || {
            Arc::new(StubExternalRuntime::new(
                "cursor-acp",
                "Cursor ACP",
                "cursor-acp",
                &["future-acp-2099"],
            )) as Arc<dyn Provider>
        });
        let cursor_acp = Arc::new(StubExternalRuntime::new(
            "cursor-acp",
            "Cursor ACP",
            "cursor-acp",
            &["future-acp-2099"],
        ));
        let mut provider = multi_provider_with_cursor_acp_stub(cursor_acp);
        // Daemon template: the enum still names the pre-spec provider while
        // the model spec selected the external runtime.
        *provider.active.write().unwrap() = ActiveProvider::OpenRouter;
        provider
            .set_initial_model("cursor-acp:future-acp-2099")
            .expect("explicit cursor-acp initial model");
        assert_eq!(
            provider.active_external_provider().as_deref(),
            Some(external::CURSOR_ACP_RUNTIME)
        );

        // `fork_for_new_session` hands out the provider trait, so the route is
        // visible through its label: only the cursor-acp runtime reports it.
        let fresh = provider.fork_for_new_session();
        assert_eq!(
            fresh.display_name(),
            "Cursor ACP",
            "the new session must keep the cursor-acp route"
        );
        assert_eq!(fresh.model(), "future-acp-2099");
    });
}

/// A catalog saved under a different header set is another account's model
/// list. The shared reader must reject it, not just the runtime that fetched
/// it: otherwise inactive profiles keep advertising the previous account's
/// models after an Authorization or routing header changes.
#[test]
fn shared_profile_reader_rejects_a_cache_saved_under_other_headers() {
    with_clean_provider_test_env(|| {
        crate::provider_catalog::save_env_value_to_env_file(
            "OPENAI_COMPAT_API_KEY",
            "opencode.env",
            Some("sk-test-opencode"),
        )
        .expect("save opencode key");
        let resolved = crate::provider_catalog::resolve_openai_compatible_profile(
            crate::provider_catalog::OPENAI_COMPAT_PROFILE,
        );
        // Seed a good cache, then prove a foreign fingerprint is rejected.
        save_test_openrouter_model_cache(
            &resolved.id,
            &resolved.api_base,
            &["kimi-k2.6", "stale-account-model"],
        );
        assert!(
            super::cached_live_models_for_openai_compatible_profile(&resolved).is_some(),
            "a cache with no fingerprint predates the field and stays usable"
        );

        // Rewrite the entry with a fingerprint from another header set.
        let jcode_home = jcode_env::var_os("JCODE_HOME").expect("test JCODE_HOME");
        let path = std::path::PathBuf::from(jcode_home)
            .join("cache")
            .join(format!("{}_models.json", resolved.id));
        let mut cache: jcode_provider_openrouter::DiskCache =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read cache"))
                .expect("parse cache");
        cache.source_headers_fingerprint = Some("foreign-header-fingerprint".to_string());
        std::fs::write(&path, serde_json::to_string(&cache).expect("serialize"))
            .expect("write cache");

        assert!(
            super::cached_live_models_for_openai_compatible_profile(&resolved).is_none(),
            "a catalog saved under another header set must not be served"
        );
        // The scheduler treats a rejected cache as needing a refresh.
        assert!(super::catalog_scheduler::profile_catalog_cache_needs_refresh(
            crate::provider_catalog::OPENAI_COMPAT_PROFILE
        ));
    });
}
