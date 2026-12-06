#[test]
fn test_cancel_pending_provider_failover_clears_countdown() {
    with_temp_jcode_home(|| {
        write_test_config(
            "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
        );
        let (mut app, _active_provider) = create_switchable_test_app("claude");
        let prompt = crate::provider::ProviderFailoverPrompt {
            from_provider: "claude".to_string(),
            from_label: "Anthropic".to_string(),
            to_provider: "openai".to_string(),
            to_label: "OpenAI".to_string(),
            target_route: Some("openai-oauth@openai-fox:gpt-5.4".to_string()),
            reason: "OAuth usage exhausted".to_string(),
            estimated_input_chars: 16_000,
            estimated_input_tokens: 4_000,
        };

        app.handle_turn_error(failover_error_message(&prompt));
        assert!(app.pending_provider_failover.is_some());

        app.pending_turn = true;
        app.cancel_pending_provider_failover("Provider auto-switch canceled");

        assert!(app.pending_provider_failover.is_none());
        assert!(!app.pending_turn);
        let last = app.display_messages.last().expect("display message");
        assert_eq!(last.role, "system");
        assert!(last.content.contains("Auto-switch canceled"));
        assert!(!last.content.contains("cross_provider_failover"));
    });
}

#[derive(Clone)]
struct FastMockProvider {
    service_tier: StdArc<StdMutex<Option<String>>>,
}

#[test]
fn test_local_failover_revalidates_pool_after_countdown() {
    with_temp_jcode_home(|| {
        write_test_config(
            "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
        );
        let (mut app, active_provider) = create_switchable_test_app("claude");
        let prompt = crate::provider::ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Anthropic".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI fox".into(),
            target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
            reason: "OAuth usage exhausted".into(),
            estimated_input_chars: 400,
            estimated_input_tokens: 100,
        };
        app.handle_turn_error(failover_error_message(&prompt));
        assert!(app.pending_provider_failover.is_some());
        let mut pool = crate::auth::account_pool::AccountPool::load();
        pool.excluded.push("openai:openai-fox".into());
        pool.save().unwrap();
        app.pending_provider_failover.as_mut().unwrap().deadline =
            Instant::now() - Duration::from_secs(1);
        app.pending_turn = true;
        app.maybe_progress_provider_failover_countdown();
        assert_eq!(active_provider.lock().unwrap().as_str(), "claude");
        assert!(!app.pending_turn);
        assert!(app.pending_provider_failover.is_none());
    });
}

fn failover_test_payload(raw_input: Option<&str>) -> FallbackResendPayload {
    FallbackResendPayload {
        retry_attempts: 0,
        content: "expanded failed request".into(),
        raw_input: raw_input.map(str::to_string),
        images: Vec::new(),
        is_system: false,
        auto_retry: false,
        system_reminder: None,
    }
}

#[test]
fn test_restore_failover_payload_keeps_existing_draft_and_raw_request() {
    let mut app = create_test_app();
    app.input = "next request".into();
    app.cursor_pos = 3;
    app.restore_failover_payload(failover_test_payload(Some("original @file request")));
    assert_eq!(app.input, "next request");
    assert_eq!(app.cursor_pos, 3);
    let recovery = &app.display_messages.last().unwrap().content;
    assert!(recovery.contains("Your draft text is preserved"));
    assert!(recovery.contains("original @file request"));
}

#[test]
fn test_restore_failover_payload_does_not_duplicate_matching_input() {
    let mut app = create_test_app();
    app.input = "original request".into();
    app.restore_failover_payload(failover_test_payload(Some("original request")));
    assert_eq!(app.input, "original request");
}

#[test]
fn test_cancel_dispatched_failover_restores_payload_and_clears_inflight_state() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.pending_automatic_failover_request_id = Some(42);
    app.pending_automatic_failover_started = Some(Instant::now());
    app.remote_model_switch_in_flight = true;
    app.pending_fallback_resend = Some(failover_test_payload(Some("held request")));
    app.cancel_pending_provider_failover("Provider auto-switch canceled");
    assert!(app.pending_automatic_failover_request_id.is_none());
    assert!(app.pending_automatic_failover_started.is_none());
    assert!(!app.remote_model_switch_in_flight);
    assert!(app.pending_fallback_resend.is_none());
    assert_eq!(app.input, "held request");
}

#[test]
fn test_restore_failover_payload_preserves_images_without_duplicates() {
    let mut app = create_test_app();
    let existing = ("image/png".into(), "existing-image".into());
    let failed = ("image/jpeg".into(), "failed-image".into());
    app.pending_images.push(existing.clone());
    let mut payload = failover_test_payload(None);
    payload.images = vec![existing.clone(), failed.clone(), failed.clone()];
    app.restore_failover_payload(payload);
    assert_eq!(app.input, "expanded failed request [image 1] [image 2]");
    assert_eq!(app.pending_images, vec![existing, failed]);
}

#[test]
fn test_local_failed_fallback_switch_disarms_pending_turn() {
    let mut app = create_failing_model_switch_test_app();
    assert!(app.offer_fallback_after_error("credentials expired"));
    app.pending_turn = true;
    assert!(app.apply_pending_fallback_offer());
    assert!(!app.pending_turn);
    assert!(app.pending_fallback_offer.is_none());
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("credentials expired")
    );
}

#[test]
fn test_manual_failover_restores_remote_payload() {
    with_temp_jcode_home(|| {
        for mode in ["manual", "countdown"] {
            assert_manual_failover_restores_remote_payload(mode);
        }
    });
}

fn assert_manual_failover_restores_remote_payload(mode: &str) {
    write_test_config(&format!(
        "[provider]\ncross_provider_failover = \"{mode}\"\n"
    ));
    let mut app = create_test_app();
    app.is_remote = true;
    let prompt = crate::provider::ProviderFailoverPrompt {
        from_provider: "claude".into(),
        from_label: "Anthropic".into(),
        to_provider: "openai".into(),
        to_label: "OpenAI".into(),
        target_route: None,
        reason: "OAuth usage exhausted".into(),
        estimated_input_chars: 0,
        estimated_input_tokens: 0,
    };
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "expanded failed request".into(),
        images: Vec::new(),
        is_system: false,
        auto_retry: false,
        system_reminder: None,
        retry_at: None,
        retry_attempts: 0,
    });
    app.last_submitted_input = Some("original request".into());
    app.handle_turn_error(failover_error_message(&prompt));
    assert_eq!(app.input, "original request");
    assert!(app.pending_provider_failover.is_none());
}

#[test]
fn test_provider_failure_extracts_json_message_and_retains_full_diagnostics() {
    let mut app = create_test_app();
    let error = r#"Anthropic API error (400): {"type":"error","error":{"type":"invalid_request_error","message":"Invalid encrypted_content in search_result"},"request_id":"request-123"}"#;
    app.handle_turn_error(error);
    assert_eq!(app.last_stream_error.as_deref(), Some(error));
    let visible = &app
        .display_messages
        .iter()
        .rev()
        .find(|message| message.role == "error")
        .expect("provider error display message")
        .content;
    assert!(
        visible.contains("Anthropic API error (400): Invalid encrypted_content in search_result")
    );
    assert!(!visible.contains("request_id"));
    assert!(!visible.contains("invalid_request_error"));
}

#[test]
fn test_local_quota_failure_records_only_exhausted_account_cooldown() {
    with_temp_jcode_home(|| {
        seed_failover_openai_fox();
        crate::provider::clear_openai_provider_unavailability_for_account_label(Some(
            "openai-otter",
        ));
        let mut app = create_test_app();
        app.session.route_api_method = Some("openai-oauth@openai-otter".into());
        app.offer_fallback_after_error("429 usage limit reached; quota exhausted");
        let exhausted = crate::provider::models::provider_unavailability_detail_for_account_label(
            "openai",
            Some("openai-otter"),
        );
        let sibling = crate::provider::models::provider_unavailability_detail_for_account_label(
            "openai",
            Some("openai-fox"),
        );
        crate::provider::clear_openai_provider_unavailability_for_account_label(Some(
            "openai-otter",
        ));
        assert!(exhausted.is_some());
        assert!(sibling.is_none());
    });
}

#[test]
fn test_failover_without_exact_target_is_manual_even_in_countdown_mode() {
    with_temp_jcode_home(|| {
        write_test_config(
            "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = true\n",
        );
        let mut app = create_test_app();
        app.handle_turn_error(failover_error_message(
            &crate::provider::ProviderFailoverPrompt {
                from_provider: "claude".into(),
                from_label: "Anthropic".into(),
                to_provider: "openai".into(),
                to_label: "OpenAI".into(),
                target_route: None,
                reason: "OAuth usage exhausted".into(),
                estimated_input_chars: 4_000,
                estimated_input_tokens: 1_000,
            },
        ));
        assert!(app.pending_provider_failover.is_none());
        assert!(!app.pending_turn);
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("/model")
        );
    });
}

#[async_trait::async_trait]
impl Provider for FastMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("FastMockProvider")
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    fn service_tier(&self) -> Option<String> {
        self.service_tier.lock().unwrap().clone()
    }

    fn set_service_tier(&self, service_tier: &str) -> anyhow::Result<()> {
        let normalized = match service_tier.trim().to_ascii_lowercase().as_str() {
            "priority" | "fast" => Some("priority".to_string()),
            "off" | "default" | "auto" | "none" => None,
            other => anyhow::bail!("unsupported service tier {other}"),
        };
        *self.service_tier.lock().unwrap() = normalized;
        Ok(())
    }
}

#[derive(Clone)]
struct SwitchableMockProvider {
    active_provider: StdArc<StdMutex<String>>,
}

#[async_trait::async_trait]
impl Provider for SwitchableMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("SwitchableMockProvider")
    }

    fn name(&self) -> &str {
        if self.active_provider.lock().unwrap().as_str() == "openai" {
            "OpenAI"
        } else {
            "Claude"
        }
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(
            if self.active_provider.lock().unwrap().as_str() == "openai" {
                jcode_provider_core::ResolvedCredential::Oauth
            } else {
                jcode_provider_core::ResolvedCredential::ApiKey
            },
        )
    }

    fn oauth_account_label(&self) -> Option<String> {
        (self.active_provider.lock().unwrap().as_str() == "openai")
            .then(|| "openai-otter".to_string())
    }

    fn model(&self) -> String {
        match self.active_provider.lock().unwrap().as_str() {
            "openai" => "gpt-5.4".to_string(),
            _ => "claude-test".to_string(),
        }
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    fn set_model(&self, route: &str) -> Result<()> {
        anyhow::ensure!(
            route == "openai-oauth@openai-fox:gpt-5.4",
            "unexpected route: {route}"
        );
        *self.active_provider.lock().unwrap() = "openai".to_string();
        Ok(())
    }

    fn switch_active_provider_to(&self, _provider: &str) -> Result<()> {
        anyhow::bail!("generic provider failover is not account-safe")
    }
}

fn seed_failover_openai_fox() {
    for label in ["openai-otter", "openai-fox"] {
        let refresh = format!("tui-failover-fixture-refresh-{label}");
        let saved = crate::auth::codex::upsert_account_from_tokens(
            label,
            "fake-access",
            &refresh,
            None,
            None,
        )
        .expect("save countdown fixture login");
        assert_eq!(saved, label);
        crate::provider::populate_account_models_for_scope(
            label,
            vec!["gpt-5.4".into(), "gpt-5.2".into()],
        );
        crate::provider::clear_openai_provider_unavailability_for_account_label(Some(label));
    }
    crate::provider::clear_openai_provider_unavailability_for_account_label(Some("openai-fox"));
}

fn create_switchable_test_app(initial_provider: &str) -> (App, StdArc<StdMutex<String>>) {
    ensure_test_jcode_home_if_unset();
    seed_failover_openai_fox();
    // The Claude test source is explicitly enrolled as a metered API route.
    let mut pool = crate::auth::account_pool::AccountPool::load();
    pool.members.push("anthropic-api".into());
    pool.save().unwrap();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let active_provider = StdArc::new(StdMutex::new(initial_provider.to_string()));
    let provider: Arc<dyn Provider> = Arc::new(SwitchableMockProvider {
        active_provider: active_provider.clone(),
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    (app, active_provider)
}

#[derive(Clone)]
struct AuthRefreshingMockProvider {
    logged_in: StdArc<StdMutex<bool>>,
}

#[async_trait::async_trait]
impl Provider for AuthRefreshingMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("AuthRefreshingMockProvider")
    }

    fn name(&self) -> &str {
        "auth-refresh-mock"
    }

    fn model(&self) -> String {
        if *self.logged_in.lock().unwrap() {
            "claude-opus-4.6".to_string()
        } else {
            "gpt-5.4".to_string()
        }
    }

    fn available_models_display(&self) -> Vec<String> {
        if *self.logged_in.lock().unwrap() {
            vec![
                "claude-opus-4.6".to_string(),
                "grok-code-fast-1".to_string(),
            ]
        } else {
            vec!["gpt-5.4".to_string()]
        }
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        if *self.logged_in.lock().unwrap() {
            vec![
                crate::provider::ModelRoute {
                    model: "claude-opus-4.6".to_string(),
                    provider: "Copilot".to_string(),
                    api_method: "copilot".to_string(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
                crate::provider::ModelRoute {
                    model: "grok-code-fast-1".to_string(),
                    provider: "Copilot".to_string(),
                    api_method: "copilot".to_string(),
                    available: true,
                    detail: String::new(),
                    usage: None,
                    cheapness: None,
                },
            ]
        } else {
            vec![crate::provider::ModelRoute {
                model: "gpt-5.4".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openai-oauth".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            }]
        }
    }

    fn on_auth_changed(&self) {
        *self.logged_in.lock().unwrap() = true;
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[derive(Clone)]
struct AsyncAuthRefreshingMockProvider {
    started: StdArc<AtomicBool>,
    completed: StdArc<AtomicBool>,
    delay: Duration,
}

#[async_trait::async_trait]
impl Provider for AsyncAuthRefreshingMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("AsyncAuthRefreshingMockProvider")
    }

    fn name(&self) -> &str {
        "async-auth-refresh-mock"
    }

    fn on_auth_changed(&self) {
        self.started.store(true, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        self.completed.store(true, Ordering::SeqCst);
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn create_auth_refresh_test_app() -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(AuthRefreshingMockProvider {
        logged_in: StdArc::new(StdMutex::new(false)),
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

#[derive(Clone)]
struct AntigravityMockProvider {
    model: StdArc<StdMutex<String>>,
}

#[async_trait::async_trait]
impl Provider for AntigravityMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("AntigravityMockProvider")
    }

    fn name(&self) -> &str {
        "Antigravity"
    }

    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }

    fn set_model(&self, model: &str) -> Result<()> {
        let resolved = model
            .strip_prefix("antigravity:")
            .unwrap_or(model)
            .to_string();
        *self.model.lock().unwrap() = resolved;
        Ok(())
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        vec![
            crate::provider::ModelRoute {
                model: "claude-sonnet-4-6".to_string(),
                provider: "Antigravity".to_string(),
                api_method: "cli".to_string(),
                available: true,
                detail: "cached catalog".to_string(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-oss-120b-medium".to_string(),
                provider: "Antigravity".to_string(),
                api_method: "cli".to_string(),
                available: true,
                detail: "cached catalog".to_string(),
                usage: None,
                cheapness: None,
            },
        ]
    }

    fn available_models_display(&self) -> Vec<String> {
        vec![
            "claude-sonnet-4-6".to_string(),
            "gpt-oss-120b-medium".to_string(),
        ]
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn create_antigravity_picker_test_app() -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(AntigravityMockProvider {
        model: StdArc::new(StdMutex::new("default".to_string())),
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

#[derive(Clone)]
struct LoginSmokeModelProvider;

#[async_trait::async_trait]
impl Provider for LoginSmokeModelProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("LoginSmokeModelProvider")
    }

    fn name(&self) -> &str {
        "login-smoke"
    }

    fn model(&self) -> String {
        "gpt-5.4".to_string()
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        vec![
            crate::provider::ModelRoute {
                model: "gpt-5.4".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openai-oauth".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "gpt-5.4".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openai-api-key".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "openai/gpt-5.5".to_string(),
                provider: "OpenAI".to_string(),
                api_method: "openrouter".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "glm-51-nvfp4".to_string(),
                provider: "Comtegra GPU Cloud".to_string(),
                api_method: "openai-compatible:comtegra".to_string(),
                available: true,
                detail: "recently added · https://llm.comtegra.cloud/v1".to_string(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "claude-opus-4.6".to_string(),
                provider: "Copilot".to_string(),
                api_method: "copilot".to_string(),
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
            crate::provider::ModelRoute {
                model: "deepseek/deepseek-v4-pro".to_string(),
                provider: "DeepSeek".to_string(),
                api_method: "openrouter".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "moonshotai/kimi-k2.5".to_string(),
                provider: "auto".to_string(),
                api_method: "openrouter".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
        ]
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn create_login_smoke_model_app() -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(LoginSmokeModelProvider);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

#[derive(Clone)]
struct FailingModelSwitchProvider;

#[async_trait::async_trait]
impl Provider for FailingModelSwitchProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("FailingModelSwitchProvider")
    }

    fn name(&self) -> &str {
        "failing-model-switch"
    }

    fn model(&self) -> String {
        "gpt-5.4".to_string()
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        vec![crate::provider::ModelRoute {
            model: "claude-opus-4.6".to_string(),
            provider: "Copilot".to_string(),
            api_method: "copilot".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }]
    }

    fn set_model(&self, _model: &str) -> Result<()> {
        anyhow::bail!("credentials expired")
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn create_failing_model_switch_test_app() -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(FailingModelSwitchProvider);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

fn write_test_config(contents: &str) {
    let path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(path.parent().expect("config dir")).expect("config dir");
    std::fs::write(path, contents).expect("write config");
    crate::config::invalidate_config_cache();
}

fn failover_error_message(prompt: &crate::provider::ProviderFailoverPrompt) -> String {
    format!(
        "[jcode-provider-failover]{}\nignored",
        serde_json::to_string(prompt).expect("serialize failover prompt")
    )
}

fn create_fast_test_app() -> App {
    let provider: Arc<dyn Provider> = Arc::new(FastMockProvider {
        service_tier: StdArc::new(StdMutex::new(None)),
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

fn create_gemini_test_app() -> App {
    struct GeminiMockProvider;

    #[async_trait::async_trait]
    impl Provider for GeminiMockProvider {
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            unimplemented!("Mock provider")
        }

        fn name(&self) -> &str {
            "gemini"
        }

        fn model(&self) -> String {
            "gemini-2.5-pro".to_string()
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(GeminiMockProvider)
        }
    }

    let provider: Arc<dyn Provider> = Arc::new(GeminiMockProvider);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

/// Provider exposing the same model via both a (broken) API key and a working
/// OAuth login, plus a `set_route_selection` that records the applied route.
/// Mirrors the user's case: Claude OAuth works but the API key is broken.
#[derive(Clone)]
struct DualMethodMockProvider {
    api_method: StdArc<StdMutex<String>>,
    applied: StdArc<StdMutex<Option<String>>>,
}

#[async_trait::async_trait]
impl Provider for DualMethodMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("DualMethodMockProvider")
    }

    fn name(&self) -> &str {
        "Claude"
    }

    fn model(&self) -> String {
        "claude-sonnet-4".to_string()
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        jcode_provider_core::AuthRoute::parse(&self.api_method.lock().unwrap())
            .map(|route| route.resolved_credential())
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        vec![
            crate::provider::ModelRoute {
                model: "claude-sonnet-4".to_string(),
                provider: "Anthropic".to_string(),
                api_method: "claude-api".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
            crate::provider::ModelRoute {
                model: "claude-sonnet-4".to_string(),
                provider: "Anthropic".to_string(),
                api_method: "claude-oauth".to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            },
        ]
    }

    fn set_route_selection(&self, selection: &crate::provider::RouteSelection) -> Result<()> {
        *self.applied.lock().unwrap() = Some(selection.api_method.clone());
        *self.api_method.lock().unwrap() = selection.api_method.clone();
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn create_dual_method_test_app() -> (App, StdArc<StdMutex<Option<String>>>) {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let applied = StdArc::new(StdMutex::new(None));
    let provider: Arc<dyn Provider> = Arc::new(DualMethodMockProvider {
        api_method: StdArc::new(StdMutex::new("claude-api".to_string())),
        applied: applied.clone(),
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    // The active route is the (broken) API key.
    app.session.route_api_method = Some("claude-api".to_string());
    (app, applied)
}

#[test]
fn test_turn_error_offers_same_model_oauth_fallback() {
    with_temp_jcode_home(|| {
        let (mut app, _applied) = create_dual_method_test_app();

        app.handle_turn_error(
            "Anthropic API error (401 Unauthorized): {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"invalid x-api-key\"}}",
        );

        assert!(
            app.pending_fallback_offer.is_some(),
            "an auth error with a working OAuth route should arm a fallback offer"
        );
        let offer_msg = app
            .display_messages
            .iter()
            .find(|m| m.content.contains("to switch to"))
            .expect("offer message should be shown");
        assert!(offer_msg.content.contains("oauth") || offer_msg.content.contains("OAuth"));
    });
}

#[test]
fn test_apply_fallback_offer_switches_route_and_resends() {
    with_temp_jcode_home(|| {
        let (mut app, applied) = create_dual_method_test_app();

        app.handle_turn_error("Anthropic API error (401 Unauthorized): invalid x-api-key");
        assert!(app.pending_fallback_offer.is_some());

        let consumed = app.apply_pending_fallback_offer();
        assert!(consumed, "applying should consume the offer");
        assert!(app.pending_fallback_offer.is_none());
        assert!(app.pending_turn, "applying should queue a resend");
        assert_eq!(
            applied.lock().unwrap().as_deref(),
            Some("claude-oauth"),
            "should switch to the same-model OAuth route"
        );
    });
}

#[test]
fn test_apply_fallback_offer_no_offer_is_noop() {
    with_temp_jcode_home(|| {
        let (mut app, _applied) = create_dual_method_test_app();
        assert!(!app.apply_pending_fallback_offer());
    });
}

#[test]
fn test_fallback_uses_live_local_credential_over_stale_route() {
    with_temp_jcode_home(|| {
        let (mut app, _) = create_dual_method_test_app();
        app.session.route_api_method = Some("claude-oauth".to_string());

        assert_eq!(
            app.current_route_api_method().as_deref(),
            Some("claude-api")
        );
        assert!(app.offer_fallback_after_error("provider failed"));
        assert_eq!(
            app.pending_fallback_offer
                .as_ref()
                .unwrap()
                .selection
                .api_method,
            "claude-oauth",
            "the live API-key route must not be offered as its own fallback"
        );
    });
}

#[test]
fn test_fallback_uses_remote_openai_credential_over_stale_route() {
    with_temp_jcode_home(|| {
        let (mut app, _) = create_dual_method_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_provider_model = Some("gpt-6-astra".to_string());
        app.remote_model_options = ["openai-api", "openai-oauth"]
            .into_iter()
            .map(|method| crate::provider::ModelRoute {
                model: "gpt-6-astra".to_string(),
                provider: "OpenAI".to_string(),
                api_method: method.to_string(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            })
            .collect();

        for (credential, active_method, alternative) in [
            (
                jcode_provider_core::ResolvedCredential::ApiKey,
                "openai-api",
                "openai-oauth",
            ),
            (
                jcode_provider_core::ResolvedCredential::Oauth,
                "openai-oauth",
                "openai-api",
            ),
        ] {
            app.remote_resolved_credential = Some(credential);
            // Stale bookkeeping must not make the live route look like an alternative.
            app.session.route_api_method = Some(alternative.to_string());
            assert_eq!(
                app.current_route_api_method().as_deref(),
                Some(active_method)
            );
            assert!(app.offer_fallback_after_error("OpenAI request failed"));
            assert_eq!(
                app.pending_fallback_offer
                    .as_ref()
                    .unwrap()
                    .selection
                    .api_method,
                alternative
            );

            // With no historical selection, the reported credential still lets
            // us offer a genuine same-model alternative instead of excluding both.
            app.session.route_api_method = None;
            assert_eq!(
                app.current_route_api_method().as_deref(),
                Some(active_method)
            );
        }

        app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
        app.session.route_api_method = Some("openai-oauth".to_string());
        app.remote_model_options
            .retain(|route| route.api_method == "openai-api");
        app.clear_pending_fallback_offer();
        assert!(
            !app.offer_fallback_after_error("OpenAI request failed"),
            "no offer is valid when only the active API-key route exists"
        );
        assert!(app.pending_fallback_offer.is_none());
    });
}

#[test]
fn test_remote_antigravity_route_method_and_picker_follow_advertised_transport() {
    for method in ["https", "acp", "antigravity-acp"] {
        // Exercise both the synchronous (catalog moved out of App) and
        // background picker builders.
        for route_count in [1, 257] {
            with_temp_jcode_home(|| {
                let mut app = create_test_app();
                app.is_remote = true;
                app.remote_provider_name = Some("Antigravity".into());
                app.remote_provider_model = Some("gemini-4-neon-low".into());
                // Historical metadata from the other transport must not win.
                app.session.route_api_method =
                    Some(if method == "https" { "acp" } else { "https" }.into());
                app.remote_model_options = (0..route_count)
                    .map(|index| crate::provider::ModelRoute {
                        model: if index == 0 {
                            "gemini-4-neon-low".into()
                        } else {
                            format!("gemini-future-{index}")
                        },
                        provider: "Antigravity".into(),
                        api_method: method.into(),
                        available: true,
                        detail: String::new(),
                        usage: None,
                        cheapness: None,
                    })
                    .collect();
                assert_eq!(app.current_route_api_method().as_deref(), Some(method));
                app.session.route_api_method = None;
                assert_eq!(app.current_route_api_method().as_deref(), Some(method));

                app.open_model_picker();
                wait_for_model_picker_load(&mut app);
                let picker = app.inline_interactive_state.as_ref().unwrap();
                let current: Vec<_> = picker.entries.iter().filter(|e| e.is_current).collect();
                assert_eq!(current.len(), 1, "{method}, {route_count} routes");
                assert_eq!(current[0].name, "gemini-4-neon-low");
                assert_eq!(current[0].active_option().unwrap().api_method, method);
                assert_eq!(app.current_route_api_method().as_deref(), Some(method));
            });
        }
    }
}

#[test]
fn test_antigravity_route_method_defaults_and_session_metadata() {
    with_temp_jcode_home(|| {
        let mut app = create_named_provider_test_app("Antigravity", "gemini-4-neon-low");
        // Local Antigravity runs ACP, regardless of a historical HTTPS route.
        app.session.route_api_method = Some("https".into());
        assert_eq!(app.current_route_api_method().as_deref(), Some("acp"));

        app.is_remote = true;
        app.remote_provider_name = Some("Antigravity".into());
        app.remote_provider_model = Some("gemini-4-neon-low".into());
        for method in ["https", "acp", "antigravity-acp"] {
            app.session.route_api_method = Some(method.into());
            assert_eq!(app.current_route_api_method().as_deref(), Some(method));
        }
        app.session.route_api_method = Some("claude-oauth".into());
        assert_eq!(app.current_route_api_method().as_deref(), Some("acp"));
        app.session.route_api_method = None;
        assert_eq!(app.current_route_api_method().as_deref(), Some("acp"));

        let route = crate::provider::ModelRoute {
            model: "gemini-4-neon-low".into(),
            provider: "Antigravity".into(),
            api_method: "https".into(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        };
        let mut wrong_model = route.clone();
        wrong_model.model = "other-model".into();
        let mut wrong_provider = route.clone();
        wrong_provider.provider = "other-provider".into();
        let mut wrong_method = route.clone();
        wrong_method.api_method = "claude-oauth".into();
        app.remote_model_options = vec![wrong_model, wrong_provider, wrong_method];
        assert_eq!(app.current_route_api_method().as_deref(), Some("acp"));

        // If both transports are advertised, prefer the selected wire method.
        app.remote_model_options = vec![route.clone(), route];
        app.remote_model_options[1].api_method = "acp".into();
        for method in ["https", "acp"] {
            app.session.route_api_method = Some(method.into());
            assert_eq!(app.current_route_api_method().as_deref(), Some(method));
        }
    });
}

#[test]
fn test_remote_antigravity_fallback_excludes_legacy_login_in_manual_and_auto_modes() {
    for mode in ["manual", "countdown"] {
        for (active, advertised) in [("acp", "https"), ("https", "acp")] {
            with_temp_jcode_home(|| {
                write_test_config(&format!(
                    "[provider]\ncross_provider_failover = \"{mode}\"\nexhausted_usage_immediate_failover = false\n"
                ));
                seed_failover_openai_fox();
                let mut pool = crate::auth::account_pool::AccountPool::load();
                pool.members = vec!["antigravity".into(), "openai:openai-fox".into()];
                pool.save().unwrap();

                let mut app = create_test_app();
                app.is_remote = true;
                app.remote_provider_name = Some("Antigravity".into());
                app.remote_provider_model = Some("gemini-4-neon-low".into());
                app.session.route_api_method = Some(active.into());
                app.remote_model_options = ["gemini-4-neon-low", "gemini-4-neon-high"]
                    .into_iter()
                    .map(|model| crate::provider::ModelRoute {
                        model: model.into(),
                        provider: "Antigravity".into(),
                        api_method: advertised.into(),
                        available: true,
                        detail: String::new(),
                        usage: None,
                        cheapness: None,
                    })
                    .collect();
                let mut target = openai_oauth_route("gpt-5.4");
                target.api_method = "openai-oauth@openai-fox".into();
                app.remote_model_options.push(target);
                assert!(app.offer_fallback_after_error_with_payload(
                    "Antigravity token expired; please log in again",
                    Some(FallbackResendPayload {
                        retry_attempts: 0,
                        content: "retry me".into(),
                        images: vec![],
                        is_system: false,
                        auto_retry: false,
                        system_reminder: None,
                        raw_input: None,
                    }),
                ));
                if mode == "manual" {
                    assert!(app.pending_provider_failover.is_none());
                    assert_eq!(
                        app.pending_fallback_offer
                            .as_ref()
                            .unwrap()
                            .selection
                            .api_method,
                        "openai-oauth@openai-fox"
                    );
                } else {
                    assert!(app.pending_fallback_offer.is_none());
                    assert_eq!(
                        app.pending_provider_failover
                            .as_ref()
                            .unwrap()
                            .prompt
                            .target_route
                            .as_deref(),
                        Some("openai-oauth@openai-fox:gpt-5.4")
                    );
                }
            });
        }
    }
}

#[test]
fn test_fallback_remote_without_credential_preserves_route_metadata() {
    with_temp_jcode_home(|| {
        let (mut app, _) = create_dual_method_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".to_string());
        app.remote_resolved_credential = None;
        app.session.route_api_method = Some("openai-api-key".to_string());
        assert_eq!(
            app.current_route_api_method().as_deref(),
            Some("openai-api-key")
        );

        app.session.route_api_method = None;
        assert_eq!(app.current_route_api_method(), None);
    });
}

#[test]
fn test_local_failover_revalidates_runtime_source_pool_at_expiry() {
    for (initial_provider, source_key, exclude) in [
        ("claude", "anthropic-api", false),
        ("openai", "openai:openai-otter", true),
    ] {
        with_temp_jcode_home(|| {
            write_test_config(
                "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
            );
            let (mut app, active_provider) = create_switchable_test_app(initial_provider);
            // Deliberately stale metadata must not override runtime identity.
            app.session.route_api_method = Some("claude-oauth@stale-account".into());
            let prompt = crate::provider::ProviderFailoverPrompt {
                from_provider: "stale-provider".into(),
                from_label: "Previous account".into(),
                to_provider: "openai".into(),
                to_label: "OpenAI fox".into(),
                target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
                reason: "OAuth usage exhausted".into(),
                estimated_input_chars: 400,
                estimated_input_tokens: 100,
            };
            app.handle_turn_error(failover_error_message(&prompt));
            assert!(app.pending_provider_failover.is_some());
            let mut pool = crate::auth::account_pool::AccountPool::load();
            pool.members.retain(|member| member != source_key);
            if exclude {
                pool.excluded.push(source_key.into());
            }
            pool.save().unwrap();
            app.pending_provider_failover.as_mut().unwrap().deadline =
                Instant::now() - Duration::from_secs(1);
            app.maybe_progress_provider_failover_countdown();
            assert_eq!(active_provider.lock().unwrap().as_str(), initial_provider);
            assert!(!app.pending_turn);
            assert!(app.pending_provider_failover.is_none());
            assert!(app.display_messages.iter().any(|message| {
                message
                    .content
                    .contains("Source is no longer in the auto-switch pool")
            }));
        });
    }
}
