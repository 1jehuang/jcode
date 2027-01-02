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
#[test]
fn route_and_account_lookups_follow_active_external_provider() {
    with_clean_provider_test_env(|| {
        let anthropic = Arc::new(StubExternalRuntime::new(
            "anthropic",
            "Claude",
            "claude-oauth",
            &["claude-sonnet-4-5"],
        ));
        anthropic
            .set_credential_mode(jcode_provider_core::CredentialMode::OAuth)
            .unwrap();
        anthropic.set_oauth_account(Some("work")).unwrap();
        let provider = multi_provider_with_cursor_acp_stub(Arc::new(StubExternalRuntime::new(
            "cursor-acp",
            "Cursor ACP",
            "cursor-acp",
            &["future-acp-2099"],
        )));
        *provider.anthropic.write().unwrap() = Some(anthropic);
        *provider.active.write().unwrap() = ActiveProvider::Claude;

        // Baseline: the dual-auth slot owns the account and the route.
        assert_eq!(provider.oauth_account_label().as_deref(), Some("work"));
        assert_eq!(provider.active_route_api_method(), None);

        provider.set_model("cursor-acp:future-acp-2099").unwrap();

        // The external runtime now serves the session, so the Anthropic
        // account may not be reported: doing so saved
        // `claude-oauth@work` as the route after `/model cursor-acp:<id>` and
        // resume then sent the ACP model to Anthropic.
        assert_eq!(
            provider.oauth_account_label(),
            None,
            "external route must not report the dual-auth slot's account"
        );
        assert_eq!(
            provider.active_route_api_method().as_deref(),
            Some("cursor-acp"),
            "the recorded route must be the external runtime key"
        );
    });
}
