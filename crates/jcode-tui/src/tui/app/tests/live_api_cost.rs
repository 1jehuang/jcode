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
        let usage = |output| {
            scoped(ServerEvent::TokenUsage {
                input: 1_000,
                output,
                cache_read_input: None,
                cache_creation_input: None,
                effective_budget: None,
            })
        };

        // Cumulative reports for one call, including a duplicate final snapshot.
        for (output, price) in [(1_000, "$0.0175"), (2_000, "$0.0325"), (2_000, "$0.0325")] {
            app.handle_server_event(usage(output), &mut remote);
            let frame = render_and_snap(&app, &mut terminal);
            let footer = frame.lines().last().unwrap();
            assert!(footer.contains("API key"), "{footer}");
            assert!(footer.contains(price), "expected {price} in {footer}");
        }

        app.handle_server_event(
            scoped(serverless_identity_event(0, Some("work"))),
            &mut remote,
        );
        app.handle_server_event(usage(3_000), &mut remote);
        let frame = render_and_snap(&app, &mut terminal);
        let footer = frame.lines().last().unwrap();
        assert!(
            footer.contains("OAuth") && !footer.contains('$'),
            "{footer}"
        );
    });
}
