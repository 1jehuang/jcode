#[test]
fn serverless_live_api_cost_tracks_served_model_in_streaming_footer() {
    use crate::protocol::{ServerEvent, TurnIdentity};

    with_temp_jcode_home(|| {
        let _render = scroll_render_test_lock();
        let mut app = provisional_facts_app(HOSTED_IDENTITY_MODEL);
        app.remote_provider_name = Some("serverless".into());
        app.clear_remote_startup_phase();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
        let identity = TurnIdentity {
            runtime_generation: "live".into(),
            turn_id: 1,
        };
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity.clone(),
            },
            &mut remote,
        );
        let scoped = |event| ServerEvent::TurnEvent {
            identity: identity.clone(),
            event: Box::new(event),
        };
        app.handle_server_event(scoped(serverless_identity_event(0, None)), &mut remote);
        // Price the observed response, not the requested hosted model.
        let served = serde_json::from_value(serde_json::json!({
            "type": "upstream_provider", "provider": "openai", "model": "gpt-5.4"
        }))
        .unwrap();
        app.handle_server_event(scoped(served), &mut remote);
        let usage = |input, output| {
            scoped(ServerEvent::TokenUsage {
                input,
                output,
                cache_read_input: None,
                cache_creation_input: None,
                effective_budget: None,
            })
        };

        // At $15/M, each 400-byte chunk adds a $0.0015 preview. Even a
        // duplicate report replaces that preview instead of billing it.
        let chunk = || {
            scoped(ServerEvent::TextDelta {
                text: "word".repeat(100),
            })
        };
        for (event, price) in [
            (chunk(), "~$0.0015"),
            // The server can flush a response with no prompt count. A
            // subsequent prompt report must not bill that output again.
            (usage(0, 1_000), "$0.0150"),
            (usage(0, 1_000), "$0.0150"),
            (usage(1_000, 1_000), "$0.0175"),
            (chunk(), "~$0.0190"),
            (usage(1_000, 2_000), "$0.0325"),
            (chunk(), "~$0.0340"),
            (usage(1_000, 2_000), "$0.0325"),
        ] {
            app.handle_server_event(event, &mut remote);
            let frame = render_and_snap(&app, &mut terminal);
            let footer = frame.lines().last().unwrap();
            assert!(footer.contains("API key"), "{footer}");
            assert!(
                footer.split_whitespace().any(|s| s == price),
                "expected {price} in {footer}"
            );
        }
        assert_eq!(app.token_accounting.total_output_tokens, 2_000);
        assert!((app.cost.total_cost - 0.0325).abs() < 1e-6);

        app.handle_server_event(
            scoped(serverless_identity_event(0, Some("work"))),
            &mut remote,
        );
        app.handle_server_event(usage(1_000, 3_000), &mut remote);
        app.handle_server_event(chunk(), &mut remote);
        assert!((app.cost.total_cost - 0.0325).abs() < 1e-6);
        let frame = render_and_snap(&app, &mut terminal);
        let footer = frame.lines().last().unwrap();
        assert!(
            footer.contains("OAuth") && !footer.contains('$'),
            "{footer}"
        );
    });
}

#[test]
fn direct_live_api_cost_drops_drafts_and_keeps_reported_calls() {
    use crate::protocol::ServerEvent;
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("openai".into());
        app.remote_provider_model = Some("gpt-5.4".into());
        app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
        app.clear_remote_startup_phase();
        app.is_processing = true;
        app.current_message_id = Some(42);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let report = || ServerEvent::TokenUsage {
            input: 1_000,
            output: 1_000,
            cache_read_input: None,
            cache_creation_input: None,
            effective_budget: None,
        };
        app.handle_server_event(report(), &mut remote);
        app.handle_server_event(
            ServerEvent::ReasoningDelta {
                text: "test".repeat(100),
            },
            &mut remote,
        );
        let info = app.info_widget_data().usage_info.unwrap();
        assert!((info.estimated_output_cost - 0.0015).abs() < 1e-6);
        assert!((info.total_cost - 0.0175).abs() < 1e-6);
        app.handle_server_event(
            ServerEvent::RetryRollback { attempt: 2, max: 3 },
            &mut remote,
        );
        assert_eq!(
            app.info_widget_data()
                .usage_info
                .unwrap()
                .estimated_output_cost,
            0.0
        );
        app.handle_server_event(report(), &mut remote);
        app.handle_server_event(report(), &mut remote);
        assert!((app.cost.total_cost - 0.035).abs() < 1e-6);
        app.begin_remote_kv_cache_request(App::kv_cache_request_signature(&[], &[], "system", ""));
        app.handle_server_event(report(), &mut remote);
        app.handle_server_event(
            ServerEvent::TextDelta {
                text: "tail".repeat(100),
            },
            &mut remote,
        );
        app.handle_server_event(ServerEvent::Done { id: 42 }, &mut remote);
        assert!(!app.is_processing);
        let info = app.info_widget_data().usage_info.unwrap();
        assert_eq!(info.estimated_output_cost, 0.0);
        assert!((info.total_cost - 0.0525).abs() < 1e-6);
        assert_eq!(info.output_tokens, 3_000);
        app.clear_live_usage_state();
        assert_eq!(app.cost.total_cost, 0.0);
    });
}

#[test]
fn local_live_api_cost_settles_split_reports_once_per_call() {
    with_temp_jcode_home(|| {
        let _env = EnvRestoreGuard::capture(["JCODE_RUNTIME_PROVIDER"]);
        crate::env::set_var("JCODE_RUNTIME_PROVIDER", "openai-api");
        let mut app = create_named_provider_test_app("openai", "gpt-5.4");
        app.is_processing = true;
        let mut usage = jcode_provider_core::SimpleCompletionUsage::default();
        usage.observe(Some(1_000), None, None, None);
        app.preview_local_usage(&usage);
        app.note_output_for_cost(&"word".repeat(100));
        let info = app.info_widget_data().usage_info.unwrap();
        assert!((info.total_cost - 0.0025).abs() < 1e-6);
        assert!((info.estimated_output_cost - 0.0015).abs() < 1e-6);
        assert_eq!(app.cost.total_cost, 0.0);
        let mut observed = 0;
        for _ in 0..2 {
            usage.observe(None, Some(1_000), None, None);
            app.preview_local_usage(&usage);
            app.accumulate_streaming_output_tokens(1_000, &mut observed);
        }
        let info = app.info_widget_data().usage_info.unwrap();
        assert_eq!(info.estimated_output_cost, 0.0);
        assert!((info.total_cost - 0.0175).abs() < 1e-6);
        app.settle_local_call(&usage);
        app.streaming.response_output.reset();
        app.preview_local_usage(&usage);
        app.settle_local_call(&usage);
        app.note_output_for_cost("no provider usage on the final call");
        app.settle_local_call(&Default::default());
        super::local::finish_turn(&mut app);
        assert!((app.cost.total_cost - 0.035).abs() < 1e-6);
        assert_eq!(app.token_accounting.total_input_tokens, 2_000);
        assert_eq!(app.token_accounting.total_output_tokens, 2_000);
    });
}
