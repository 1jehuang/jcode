include!("usage_snapshot_corrections.rs");

#[test]
fn receipt_history_footer_keeps_free_tiny_and_incomplete_distinct() {
    use crate::protocol::UsagePricingStatus::{Metered, Partial, Unpriced};
    let mut app = create_test_app();
    app.cost.remote_call.prompt_tokens = Some(0);
    for (status, expected) in [
        (Metered { nanos: 0 }, "↑0 ↓0 · $0 at API rates"),
        (Metered { nanos: 1 }, "↑0 ↓0 · <$0.0001 at API rates"),
        (Unpriced, "↑0 ↓0 · unpriced"),
        (Partial, "partial usage"),
    ] {
        app.cost.remote_call.pricing = Some(status);
        assert_eq!(app.build_turn_footer(None).as_deref(), Some(expected));
    }
    app.cost.remote_call.pricing = Some(Unpriced);
    app.cost.remote_call.prompt_tokens = Some(150);
    app.streaming.streaming_input_tokens = 50;
    assert!(app.build_turn_footer(None).unwrap().starts_with("↑150 ↓0"));
    app.add_live_tokens(0, 0);
    assert_eq!(app.total_session_tokens(), Some((0, 0)));
    app.add_live_tokens(1, 0);
    app.add_live_tokens(u64::MAX, 0);
    assert_eq!(app.total_session_tokens(), None);
}

#[test]
fn receipt_history_replaces_previews_and_separates_missing_from_free() {
    use crate::protocol::{
        ServerEvent,
        UsagePricingStatus::{Metered, Partial, Unpriced},
    };
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        app.remote_provider_model = Some("gpt-5.4".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let report = |input, output, pricing| ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            input,
            output,
            pricing,
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            effective_budget: None,
        };
        app.handle_server_event(report(0, 50, Some(Partial)), &mut remote);
        assert!(app.cost.tokens_partial());
        assert!(!app.info_widget_data().usage_info.unwrap().available);
        assert_eq!(app.response_api_value(), None);
        app.handle_server_event(report(200, 50, None), &mut remote);
        assert!(app.cost.total_cost > 0.0);
        app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
        for _ in 0..2 {
            app.handle_server_event(
                report(200, 50, Some(Metered { nanos: 150_000_000 })),
                &mut remote,
            );
            assert_eq!(app.cost.total_cost, 0.15);
            assert_eq!(app.response_api_value(), Some(0.15));
            assert_eq!(app.total_session_tokens(), Some((200, 50)));
        }
        app.handle_server_event(report(200, 50, Some(Unpriced)), &mut remote);
        assert_eq!(app.cost.total_cost, 0.0);
        assert_eq!(app.response_api_value(), None);
        assert!(cache_accounting_stats(&mut app).contains("total_cost_usd: unknown"));
        app.handle_server_event(report(200, 50, Some(Metered { nanos: 0 })), &mut remote);
        assert_eq!(app.response_api_value(), Some(0.0));
        assert!(app.info_widget_data().usage_info.unwrap().available);
        app.mark_stream_usage_call_boundary();
        app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
        assert!(app.cost.tokens_partial());
        app.handle_server_event(report(0, 0, Some(Metered { nanos: 0 })), &mut remote);
        assert!(!app.cost.tokens_partial());
        assert!(app.info_widget_data().usage_info.unwrap().available);
        app.mark_stream_usage_call_boundary();
        app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
        app.mark_stream_usage_call_boundary();
        app.handle_server_event(report(8, 3, Some(Metered { nanos: 130 })), &mut remote);
        assert!(app.cost.tokens_partial() && app.cost.incomplete);
        assert!(!app.info_widget_data().usage_info.unwrap().available);
        assert_eq!(app.total_session_tokens(), None);
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());
    });
}

#[test]
fn receipt_history_delta_is_a_full_snapshot_not_a_new_charge() {
    use crate::protocol::{ServerEvent, TokenUsageTotals, UsagePricingStatus};
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let id = "ses_receipt";
        app.remote_session_id = Some(id.into());
        app.advertised_history_base = Some(crate::tui::app::AdvertisedHistoryBase {
            session_id: id.into(),
            base: crate::protocol::HistoryBase {
                count: 1,
                fingerprint: 0,
                images_fingerprint: None,
                recent_messages: None,
            },
            prefix: Some(vec![DisplayMessage::assistant("old")]),
            images: None,
        });
        let totals = TokenUsageTotals {
            messages_with_token_usage: 2,
            input_tokens: 51,
            output_tokens: 3,
            cache_reported_input_tokens: 1,
            cache_prompt_tokens: Some(100),
            cache_read_input_tokens: 99,
            metered_cost_nanos: Some(125_000_000),
            ..Default::default()
        };
        let history = |base| {
            let mut e = delta_history_event(
                id,
                vec![crate::protocol::HistoryMessage {
                    role: "assistant".into(),
                    content: "new".into(),
                    tool_calls: None,
                    tool_data: None,
                    response_stats: None,
                }],
                base,
            );
            if let ServerEvent::History {
                token_usage_totals,
                total_tokens,
                provider_name,
                provider_model,
                resolved_credential,
                ..
            } = &mut e
            {
                *token_usage_totals = Some(totals);
                *total_tokens = Some((51, 3)); // previous raw input protocol
                *provider_name = Some("OpenAI".into());
                *provider_model = Some("unknown-alias".into());
                *resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
            }
            e
        };
        app.handle_server_event(history(Some(1)), &mut remote);
        assert_eq!(app.total_session_tokens(), Some((150, 3)));
        assert_eq!(app.cost.total_cost, 0.125);
        app.is_processing = true;
        app.current_message_id = Some(42);
        let live = |nanos| ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            input: 70,
            output: 5,
            cache_read_input: Some(50),
            cache_creation_input: None,
            cache_write_ttls: None,
            effective_budget: None,
            pricing: Some(UsagePricingStatus::Metered { nanos }),
        };
        app.handle_server_event(live(250_000_000), &mut remote);
        app.handle_server_event(history(None), &mut remote);
        app.handle_server_event(live(500_000_000), &mut remote);
        assert_eq!(app.total_session_tokens(), Some((220, 8)));
        assert_eq!(app.cost.total_cost, 0.625);
        let info = app.info_widget_data().usage_info.unwrap();
        assert_eq!((info.input_tokens, info.output_tokens), (220, 8));
        assert!(info.available && !info.tokens_partial);
        app.handle_server_event(delta_history_event("ses_new", vec![], None), &mut remote);
        assert_eq!(app.observed_session_tokens(), (0, 0));
        assert_eq!(app.total_session_tokens(), None);
        assert!(!app.cost.priced);
        assert_eq!(app.cost.total_cost, 0.0);
        assert!(app.cost.remote_call.usage.is_empty());
        assert!(app.remote_token_usage_totals.is_none());
    });
}

#[test]
fn usage_card_keeps_recorded_value_when_quota_check_fails() {
    with_temp_jcode_home(|| {
        crate::provider_activity::record_openai_oauth_usage_with_writes(
            "capture",
            "gpt-6.3-astra",
            None,
            Some(100_000),
            Some(2_000),
            Some(80_000),
            Some(15_000),
        );
        let mut report = crate::usage::ProviderUsage {
            provider_name: "OpenAI".into(),
            error: Some("Quota unavailable".into()),
            extra_info: crate::provider_activity::openai_oauth_usage_summary("capture"),
            ..Default::default()
        };
        report.extra_info.push(("Balance".into(), "stale".into()));
        let card = App::format_usage_provider_card(&report);
        assert!(card.contains("! Quota unavailable"));
        assert!(card.contains(": Today\t100,000 in"));
        assert!(card.contains(": Lifetime\t100,000 in"));
        assert_eq!(card.matches("$0.30 est.").count(), 2);
        assert!(!card.contains("stale"));
    });
}

#[test]
fn live_api_cost_uses_served_model_granted_speed_and_request_size() {
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        app.remote_provider_model = Some("alias".into());
        app.remote_service_tier = Some("priority".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.observe_serving_route("openai".into(), "gpt-6.3-astra", None);
        app.handle_server_event(
            crate::protocol::ServerEvent::ServiceTierReported {
                requested: Some("priority".into()),
                tier: "default".into(),
            },
            &mut remote,
        );
        app.handle_server_event(
            live_cost_report(272_001, 1_000, Some(250_000), Some(20_000)),
            &mut remote,
        );
        assert!(
            (app.cost.total_cost - 0.692016).abs() < 1e-6,
            "{:?}",
            app.cost
        );
        assert!((app.response_api_value().unwrap() - 0.692016).abs() < 1e-6);
        app.mark_stream_usage_call_boundary();
        app.handle_server_event(
            live_cost_report(272_001, 1_000, Some(250_000), Some(20_000)),
            &mut remote,
        );
        assert!((app.cost.total_cost - 2.076048).abs() < 1e-6);
        drop(app);
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());
    });
}

#[test]
fn live_api_cost_charges_only_the_current_messages_write_mix() {
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        app.remote_provider_name = Some("anthropic".into());
        app.remote_provider_model = Some("claude-sonnet-4-5".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let mut wire = serde_json::json!({
            "type":"tokens", "input":100, "output":5, "cache_read_input":20,
            "cache_creation_input":30, "cache_write_ttls":{"five_minutes":10,"one_hour":20}
        });
        app.handle_server_event(serde_json::from_value(wire.clone()).unwrap(), &mut remote);
        assert!(
            (app.cost.total_cost - 0.0005385).abs() < 1e-9,
            "{:?}",
            app.cost
        );
        assert!((app.response_api_value().unwrap() - 0.0005385).abs() < 1e-9);
        app.mark_stream_usage_call_boundary();
        wire.as_object_mut().unwrap().remove("cache_write_ttls");
        app.handle_server_event(serde_json::from_value(wire).unwrap(), &mut remote);
        assert!(app.cost.remote_call.unpriced);
        assert!(app.response_api_value().is_none());
    });
}

#[test]
fn live_api_cost_never_prices_unknown_ids_at_the_previous_or_a_generic_rate() {
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        app.remote_provider_model = Some("gpt-6.3-astra".into());
        app.cost
            .remote_call
            .usage
            .observe(Some(100_000), Some(1_000), None, None);
        app.reprice_remote_call();
        assert!((app.cost.total_cost - 0.84).abs() < 1e-6);
        app.remote_provider_model = Some("unpriced-future-model".into());
        app.reprice_remote_call();
        assert_eq!(app.cost.total_cost, 0.0);
        assert!(app.response_api_value().is_none());
        assert!(!app.info_widget_data().usage_info.unwrap().available);
    });
}

#[test]
fn serverless_live_api_cost_requires_local_evidence_and_never_a_prior_credential() {
    use crate::protocol::{
        ServerEvent, TurnIdentity,
        UsagePricingStatus::{Metered, Partial, Unpriced},
    };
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
        let identity = |turn_id| TurnIdentity {
            runtime_generation: "live".into(),
            turn_id,
        };
        let scoped = |turn, event| ServerEvent::TurnEvent {
            identity: identity(turn),
            event: Box::new(event),
        };
        let model = || ServerEvent::UpstreamProvider {
            provider: "openai".into(),
            model: Some("gpt-5.4".into()),
            auth_method: None,
        };
        let report = |response_only, pricing| ServerEvent::TokenUsage {
            response_only,
            input: 1_000,
            output: 1_000,
            prompt_tokens: Some(1000),
            cache_read_input: None,
            cache_creation_input: None,
            pricing,
            cache_write_ttls: None,
            effective_budget: None,
        };
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity(1),
            },
            &mut remote,
        );
        app.handle_server_event(scoped(1, serverless_identity_event(0, None)), &mut remote);
        app.handle_server_event(scoped(1, model()), &mut remote);
        // A legacy daemon may send estimated counters. Even a matching
        // account and model do not establish the response's TTL or tier.
        app.handle_server_event(
            scoped(
                1,
                ServerEvent::TextDelta {
                    text: "word".repeat(100),
                },
            ),
            &mut remote,
        );
        app.handle_server_event(scoped(1, report(false, None)), &mut remote);
        assert_eq!(app.observed_session_tokens(), (0, 0));
        assert_eq!(app.streaming.response_output.estimated_output_cost(), 0.0);
        assert_eq!(app.response_api_value(), None);
        let frame = render_and_snap(&app, &mut terminal);
        let footer = frame.lines().last().unwrap();
        assert!(
            footer.contains("API key") && !footer.contains('$'),
            "{footer}"
        );
        // Model-only next turn: the previous API key used to settle $0.0175.
        app.handle_server_event(
            ServerEvent::TurnStarted {
                identity: identity(2),
            },
            &mut remote,
        );
        app.handle_server_event(scoped(2, model()), &mut remote);
        for (pricing, expected) in [
            (None, None),
            (Some(Metered { nanos: 123 }), Some(123.0 / 1e9)),
            (Some(Metered { nanos: 0 }), Some(0.0)),
            (Some(Unpriced), None),
            (Some(Partial), None),
        ] {
            app.handle_server_event(scoped(2, report(true, pricing)), &mut remote);
            assert_eq!(app.cost.remote_call.pricing, pricing);
            assert_eq!(app.response_api_value(), expected);
            assert_eq!(app.observed_session_tokens(), (1000, 1000));
            assert!(app.cost.tokens_partial() && !app.cost.price_available());
            assert_eq!(app.total_session_tokens(), None);
            assert_eq!(app.cost.total_cost, 0.0);
            let footer = app.build_turn_footer(None).unwrap();
            assert!(footer.contains("last response"), "{footer}");
            assert_eq!(footer.contains('$'), expected.is_some(), "{footer}");
            assert_eq!(footer.contains("unpriced"), pricing == Some(Unpriced));
        }
        app.handle_server_event(
            scoped(2, serverless_identity_event(0, Some("work"))),
            &mut remote,
        );
        let frame = render_and_snap(&app, &mut terminal);
        let footer = frame.lines().last().unwrap();
        assert!(
            footer.contains("OAuth") && !footer.contains('$'),
            "{footer}"
        );
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());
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
            response_only: false,
            prompt_tokens: None,
            input: 1_000,
            output: 1_000,
            cache_read_input: None,
            cache_creation_input: None,
            pricing: None,
            cache_write_ttls: None,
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
        app.settle_local_call(&usage, true);
        app.streaming.response_output.reset();
        app.preview_local_usage(&usage);
        app.settle_local_call(&usage, true);
        app.note_output_for_cost("no provider usage on the final call");
        app.settle_local_call(&Default::default(), false);
        super::local::finish_turn(&mut app);
        assert!((app.cost.total_cost - 0.035).abs() < 1e-6);
        assert_eq!(app.token_accounting.total_input_tokens, 2_000);
        assert_eq!(app.token_accounting.total_output_tokens, 2_000);
    });
}

fn live_cost_report(
    input: u64,
    output: u64,
    read: Option<u64>,
    write: Option<u64>,
) -> crate::protocol::ServerEvent {
    crate::protocol::ServerEvent::TokenUsage {
        response_only: false,
        prompt_tokens: None,
        input,
        output,
        cache_read_input: read,
        cache_creation_input: write,
        pricing: None,
        cache_write_ttls: None,
        effective_budget: None,
    }
}

#[test]
fn live_api_cost_corrected_snapshots_replace_tokens_cache_tps_and_price() {
    use crate::protocol::{
        ServerEvent,
        UsagePricingStatus::{Metered, Partial},
    };
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut app = cache_accounting_openai_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let report = |input, output, read, pricing, response_only| ServerEvent::TokenUsage {
            input,
            output,
            response_only,
            prompt_tokens: (pricing != Partial).then_some(input),
            cache_read_input: read,
            cache_creation_input: None,
            cache_write_ttls: None,
            pricing: Some(pricing),
            effective_budget: None,
        };
        let first = Metered { nanos: 125_000_000 };
        app.resume_streaming_tps();
        app.streaming.streaming_tps_start = Some(Instant::now() - Duration::from_secs(2));
        app.handle_server_event(report(100, 20, Some(50), first, false), &mut remote);
        app.begin_remote_kv_cache_request(App::kv_cache_request_signature(&[], &[], "system", ""));
        remote.reset_call_output_tokens_seen();
        app.resume_streaming_tps();
        app.handle_server_event(report(200, 80, Some(150), first, false), &mut remote);
        assert_eq!(app.cost.total_cost, 0.25);
        for _ in 0..2 {
            app.handle_server_event(
                report(40, 7, None, Metered { nanos: 0 }, false),
                &mut remote,
            );
            assert_eq!(app.observed_session_tokens(), (140, 27));
            assert_eq!(app.token_accounting.total_cache_read_tokens, 50);
            assert_eq!(app.token_accounting.total_cache_reported_input_tokens, 100);
            assert_eq!(app.token_accounting.total_cache_prompt_tokens, 100);
            assert_eq!(app.streaming.streaming_cache_read_tokens, None);
            assert_eq!(app.streaming.streaming_tps_observed_output_tokens, 27);
            assert!(app.compute_streaming_tps().is_some());
            assert_eq!(app.cost.total_cost, 0.125);
        }
        app.handle_server_event(report(0, 0, None, Partial, false), &mut remote);
        assert_eq!(app.observed_session_tokens(), (100, 20));
        assert_eq!(app.compute_streaming_tps(), None);
        assert!(app.cost.tokens_partial());
        app.handle_server_event(report(30, 3, Some(5), first, false), &mut remote);
        assert_eq!(app.total_session_tokens(), Some((130, 23)));
        assert_eq!(app.cost.total_cost, 0.25);
        app.handle_server_event(report(30, 3, Some(5), first, true), &mut remote);
        assert_eq!(app.cost.total_cost, 0.125);
        assert_eq!(app.response_api_value(), Some(0.125));
        assert_eq!(app.total_session_tokens(), None);
        assert_eq!(app.compute_streaming_tps(), None);
        assert!(!app.build_turn_footer(None).unwrap().contains("tps"));
        app.mark_stream_usage_call_boundary();
        app.handle_server_event(report(10, 2, None, first, false), &mut remote);
        assert_eq!(app.compute_streaming_tps(), None);
        app.reset_streaming_tps();
        assert!(!app.streaming.streaming_tps_incomplete);
    });
}

#[test]
fn live_api_cost_reprices_late_cache_and_settles_only_at_request_boundaries() {
    use crate::protocol::ServerEvent;
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        app.remote_provider_model = Some("gpt-5.4".into());
        app.current_message_id = Some(42);
        app.is_processing = true;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        // 10k prompt + 1k output. The provider only classifies the cached
        // part of the prompt after MessageEnd, with another 1k output.
        app.handle_server_event(live_cost_report(10_000, 1_000, None, None), &mut remote);
        assert!((app.cost.total_cost - 0.040).abs() < 1e-6);
        app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
        app.handle_server_event(ServerEvent::Done { id: 41 }, &mut remote);
        for _ in 0..2 {
            app.handle_server_event(
                live_cost_report(10_000, 2_000, Some(8_000), None),
                &mut remote,
            );
            assert!((app.cost.total_cost - 0.037).abs() < 1e-6);
        }
        app.note_output_for_cost(&"word".repeat(100));
        app.handle_server_event(live_cost_report(10_000, 1_000, Some(0), None), &mut remote);
        app.handle_server_event(live_cost_report(0, 0, None, None), &mut remote);
        assert!((app.cost.total_cost - 0.037).abs() < 1e-6);
        assert_eq!(app.streaming.response_output.unreported_bytes, 400);
        app.handle_compaction_event(crate::compaction::CompactionEvent {
            trigger: "semantic".into(),
            pre_tokens: Some(10_000),
            post_tokens: Some(1_000),
            tokens_saved: None,
            duration_ms: None,
            messages_dropped: None,
            messages_compacted: Some(10),
            summary_chars: Some(100),
            active_messages: Some(3),
        });
        // Output-only update on the *same* call, even after compaction.
        app.handle_server_event(live_cost_report(0, 3_000, None, None), &mut remote);
        assert!((app.cost.total_cost - 0.052).abs() < 1e-6);
        assert_eq!(app.token_accounting.total_input_tokens, 10_000);
        assert_eq!(app.token_accounting.total_output_tokens, 3_000);
        assert_eq!(app.token_accounting.total_cache_read_tokens, 8_000);
        assert!(app.kv_cache.kv_cache_baseline.is_none());
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());

        app.begin_remote_kv_cache_request(App::kv_cache_request_signature(&[], &[], "system", ""));
        // No cache read carried over. Late OpenAI writes replace fresh input
        // at 1.25x rather than adding another 1.25x to the full price.
        app.handle_server_event(live_cost_report(4_000, 1_000, None, None), &mut remote);
        assert!((app.cost.total_cost - 0.077).abs() < 1e-6);
        app.handle_server_event(
            live_cost_report(4_000, 1_000, None, Some(2_000)),
            &mut remote,
        );
        assert!((app.cost.total_cost - 0.07825).abs() < 1e-6);
        app.note_output_for_cost(&"word".repeat(100));
        app.handle_server_event(ServerEvent::Done { id: 42 }, &mut remote);
        app.handle_server_event(live_cost_report(4_000, 2_000, None, None), &mut remote);
        app.handle_server_event(ServerEvent::Done { id: 42 }, &mut remote);
        assert!(app.cost.remote_call.closed);
        assert!((app.cost.total_cost - 0.07825).abs() < 1e-6);
        drop(app);
        // The native transport owns this charge, not an attached client.
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());
    });
}

#[test]
fn live_api_cost_keeps_history_and_rounds_only_the_latest_report() {
    use crate::protocol::{ServerEvent, TokenUsageTotals};
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let history = || {
            let mut event = delta_history_event("ses_live_usage", vec![], None);
            if let ServerEvent::History {
                provider_name,
                provider_model,
                resolved_credential,
                token_usage_totals,
                ..
            } = &mut event
            {
                *provider_name = Some("openai".into());
                *provider_model = Some("gpt-5.4".into());
                *resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
                *token_usage_totals = Some(TokenUsageTotals {
                    messages_with_token_usage: 10,
                    cache_prompt_tokens: Some(0),
                    metered_cost_nanos: Some(100_000_000_000),
                    input_tokens: 40_000_000,
                    ..Default::default()
                });
            }
            event
        };
        app.handle_server_event(history(), &mut remote);
        assert_eq!(app.cost.total_cost, 100.0);
        app.is_processing = true;
        app.current_message_id = Some(42);
        for output in 1_000..=2_000 {
            app.handle_server_event(live_cost_report(10_000, output, None, None), &mut remote);
        }
        assert_eq!(format!("{:.4}", app.cost.total_cost), "100.0550");
        app.handle_server_event(history(), &mut remote);
        assert_eq!(format!("{:.4}", app.cost.total_cost), "100.0550");
        app.handle_server_event(
            live_cost_report(10_000, 3_000, Some(8_000), None),
            &mut remote,
        );
        assert_eq!(format!("{:.4}", app.cost.total_cost), "100.0520");
        assert_eq!(app.token_accounting.total_input_tokens, 10_000);
        assert_eq!(app.token_accounting.total_output_tokens, 3_000);
        drop(app);
        // The native transport owns this charge, not an attached client.
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());
    });
}

#[test]
fn live_api_cost_ignores_stale_turns_and_never_rebills_on_exit() {
    use crate::protocol::{ServerEvent, TurnIdentity};
    with_temp_jcode_home(|| {
        let mut app = cache_accounting_openai_app();
        app.remote_provider_model = Some("gpt-5.4".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        let identity = |turn_id| TurnIdentity {
            runtime_generation: "live".into(),
            turn_id,
        };
        let scoped = |turn_id, event| ServerEvent::TurnEvent {
            identity: identity(turn_id),
            event: Box::new(event),
        };
        for event in [
            ServerEvent::TurnStarted {
                identity: identity(1),
            },
            scoped(1, live_cost_report(10_000, 1_000, None, None)),
            scoped(
                1,
                ServerEvent::Error {
                    id: 1,
                    message: "provider failed".into(),
                    retry_after_secs: None,
                },
            ),
            ServerEvent::TurnStarted {
                identity: identity(2),
            },
            scoped(2, live_cost_report(0, 1_000, None, None)),
            scoped(1, live_cost_report(10_000, 9_000, None, None)),
            live_cost_report(10_000, 9_000, None, None),
            ServerEvent::TurnStarted {
                identity: identity(2),
            },
            scoped(2, live_cost_report(0, 1_000, None, None)),
        ] {
            app.handle_server_event(event, &mut remote);
        }
        app.note_output_for_cost(&"word".repeat(100));
        assert!((app.cost.total_cost - 0.055).abs() < 1e-6);
        drop(app);
        // The native transport owns this charge, not an attached client.
        assert!(crate::provider_activity::spend_snapshot("openai:api-key").is_none());
    });
}

#[test]
fn local_live_api_cost_reprices_split_cache_without_rewinding_output() {
    with_temp_jcode_home(|| {
        let _env = EnvRestoreGuard::capture(["JCODE_RUNTIME_PROVIDER"]);
        crate::env::set_var("JCODE_RUNTIME_PROVIDER", "openai-api");
        let mut app = create_named_provider_test_app("openai", "gpt-5.4");
        let mut usage = jcode_provider_core::SimpleCompletionUsage::default();
        for (input, output, read, expected) in [
            (Some(10_000), Some(1_000), None, 0.040),
            (None, None, Some(8_000), 0.022),
            (None, Some(2_000), None, 0.037),
            (None, Some(1_000), Some(0), 0.037),
        ] {
            if super::misc_ui::observe_call_usage(&mut usage, input, output, read, None) {
                app.preview_local_usage(&usage);
            }
            assert!((app.streaming.response_output.pending_cost - expected).abs() < 1e-6);
        }
        app.settle_local_call(&usage, true);
        assert!((app.cost.total_cost - 0.037).abs() < 1e-6);
    });
}

/// A priced request followed by an unpriced or partial one flips
/// `price_available` to false: the usage row shows "price unknown", and the
/// Overview's separate spend row must not present the positive subtotal as
/// the session price. `session_cost` only flows when the price is complete.
#[test]
fn partial_pricing_hides_the_session_spend_row_amount() {
    let mut app = create_test_app();
    app.cost.total_cost = 1.25;
    app.cost.priced = true;
    // One unpriced request after the priced one: the subtotal is incomplete.
    app.cost.incomplete = true;
    let data = app.info_widget_data();
    assert!(
        data.session_cost.is_none(),
        "an incomplete price must not render as the session price"
    );

    // The incomplete flag clearing restores the spend amount.
    app.cost.incomplete = false;
    let data = app.info_widget_data();
    assert_eq!(
        data.session_cost,
        Some(1.25),
        "a complete price reaches the spend row"
    );
}

/// A turn with a silent or partial request leaves nonzero observed tok/s
/// counters, but `compute_streaming_tps` rejects that window. The turn-end
/// recording must reject it the same way: an incomplete sample entering the
/// recent-window average would bend the next ten turns' avg tok/s row.
#[test]
fn incomplete_stream_windows_do_not_enter_the_average() {
    let mut app = create_test_app();
    app.streaming.streaming_tps_observed_output_tokens = 900;
    app.streaming.streaming_tps_observed_elapsed = Duration::from_secs(3);
    app.streaming.streaming_tps_incomplete = true;
    super::local::record_turn_stream_window(&mut app);
    assert_eq!(
        app.info_widget_data().avg_tokens_per_second,
        None,
        "an incomplete window must not feed the avg tok/s row"
    );

    // The remote-call flavor of incompleteness is rejected too.
    app.streaming.streaming_tps_incomplete = false;
    app.cost.remote_call.tps_timed = true;
    app.cost.remote_call.tps_overflow = true;
    super::local::record_turn_stream_window(&mut app);
    assert_eq!(
        app.info_widget_data().avg_tokens_per_second,
        None,
        "a tps_overflow window must not feed the avg tok/s row"
    );

    // A complete window still records.
    app.cost.remote_call.tps_timed = false;
    app.cost.remote_call.tps_overflow = false;
    super::local::record_turn_stream_window(&mut app);
    assert_eq!(
        app.info_widget_data().avg_tokens_per_second,
        Some(300.0),
        "a complete window must reach the avg tok/s row"
    );
}
