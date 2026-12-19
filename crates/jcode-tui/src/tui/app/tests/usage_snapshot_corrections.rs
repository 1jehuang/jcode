fn corrected_report(input: u64, output: u64) -> crate::protocol::ServerEvent {
    use crate::protocol::{ServerEvent, UsagePricingStatus};
    ServerEvent::TokenUsage {
        input,
        output,
        prompt_tokens: Some(input),
        response_only: false,
        cache_read_input: None,
        cache_creation_input: None,
        cache_write_ttls: None,
        pricing: Some(UsagePricingStatus::Metered { nanos: 1 }),
        effective_budget: None,
    }
}

fn usage_kv_start() -> crate::protocol::ServerEvent {
    crate::protocol::ServerEvent::KvCacheRequest {
        system_static_hash: 1,
        tools_hash: 2,
        messages_hash: 3,
        message_hashes: vec![11],
        message_count: 1,
        tool_count: 1,
        system_static_chars: 10,
        tools_json_chars: 20,
        messages_json_chars: 30,
        ephemeral_hash: None,
        ephemeral_chars: 0,
        ephemeral_message_count: 0,
    }
}

#[test]
fn streaming_tps_silent_call_can_only_be_repaired_before_boundary() {
    use crate::protocol::ServerEvent;
    let streaming = || ServerEvent::ConnectionPhase {
        phase: "streaming".into(),
    };
    for late_report in [false, true] {
        let mut app = cache_accounting_openai_app();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(streaming(), &mut remote);
        app.streaming.streaming_tps_start = Some(Instant::now() - Duration::from_secs(2));
        app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
        assert_eq!(app.compute_streaming_tps(), None);
        if late_report {
            app.handle_server_event(corrected_report(10, 5), &mut remote);
            assert!(app.compute_streaming_tps().is_some());
        }
        for event in [usage_kv_start(), streaming(), corrected_report(20, 9)] {
            app.handle_server_event(event, &mut remote);
        }
        assert_eq!(app.compute_streaming_tps().is_some(), late_report);
        assert_eq!(app.total_session_tokens().is_some(), late_report);
        app.handle_server_event(ServerEvent::Done { id: 4 }, &mut remote);
        assert!(!app.is_processing && app.cost.remote_call.closed);
        for event in [usage_kv_start(), streaming()] {
            app.handle_server_event(event, &mut remote);
        }
        app.streaming.streaming_tps_start = Some(Instant::now() - Duration::from_secs(2));
        app.handle_server_event(corrected_report(30, 7), &mut remote);
        assert_eq!(app.streaming.streaming_tps_observed_output_tokens, 7);
        assert!(app.compute_streaming_tps().is_some());
        assert_eq!(app.total_session_tokens().is_some(), late_report);
    }
}

#[test]
fn live_api_cost_legacy_placeholders_do_not_report_free_or_rewind_sparse_usage() {
    use crate::protocol::ServerEvent;
    let mut app = cache_accounting_openai_app();
    app.remote_provider_model = Some("gpt-5.4".into());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(live_cost_report(0, 0, None, None), &mut remote);
    assert_eq!(app.total_session_tokens(), None);
    assert!(!app.cost.priced && app.cost.remote_call.usage.is_empty());
    app.handle_server_event(live_cost_report(0, 12, None, None), &mut remote);
    assert_eq!(app.total_session_tokens(), None);
    assert_eq!(app.cost.remote_call.usage.input_tokens, None);
    app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
    assert!(app.cost.tokens_partial());
    app.handle_server_event(live_cost_report(60, 0, Some(30), None), &mut remote);
    assert_eq!(app.total_session_tokens(), Some((60, 12)));
    app.handle_server_event(live_cost_report(0, 0, Some(40), None), &mut remote);
    assert_eq!(app.total_session_tokens(), Some((60, 12)));
    assert_eq!(app.token_accounting.total_cache_read_tokens, 40);
    let mut zero = corrected_report(0, 0);
    if let ServerEvent::TokenUsage { pricing, .. } = &mut zero {
        *pricing = None;
    }
    app.handle_server_event(zero, &mut remote);
    assert_eq!(app.total_session_tokens(), Some((0, 0)));
    assert_eq!(app.token_accounting.total_cache_read_tokens, 0);
}

#[test]
fn live_api_cost_token_overflow_is_not_a_price_withdrawal_or_permanent() {
    let mut app = cache_accounting_openai_app();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.remote_total_tokens = Some((1, 1));
    for (input, output) in [(1, u64::MAX), (u64::MAX, 1)] {
        app.handle_server_event(corrected_report(input, output), &mut remote);
        assert_eq!(app.total_session_tokens(), None);
        let info = app.info_widget_data().usage_info.unwrap();
        assert!(info.tokens_partial && info.available);
        assert!(cache_accounting_stats(&mut app).contains("total_input_tokens: unknown"));
        app.handle_server_event(corrected_report(4, 7), &mut remote);
        assert_eq!(app.total_session_tokens(), Some((5, 8)));
        assert_eq!(app.cost.total_cost, 1e-9);
    }
    app.token_accounting.total_cache_prompt_tokens = u64::MAX;
    assert_eq!(app.total_session_tokens(), None);
}

#[test]
fn live_api_cost_cache_withdrawal_and_repair_preserve_original_ttl() {
    use crate::protocol::{ServerEvent, UsagePricingStatus};
    let mut app = cache_accounting_openai_app();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(corrected_report(200, 10), &mut remote);
    let original = Instant::now() - Duration::from_secs(12);
    app.kv_cache
        .kv_cache_baseline
        .as_mut()
        .unwrap()
        .completed_at = original;
    for _ in 0..2 {
        let mut partial = live_cost_report(0, 0, None, None);
        if let ServerEvent::TokenUsage { pricing, .. } = &mut partial {
            *pricing = Some(UsagePricingStatus::Partial);
        }
        app.handle_server_event(partial, &mut remote);
        assert_eq!(app.token_accounting.cache_next_optimal_input_tokens, None);
        assert!(app.kv_cache.kv_cache_baseline.is_none());
        assert!(app.last_api_completed.is_none());
        assert_eq!(app.current_stream_context_tokens(), None);
        assert!(app.cache_ttl_status().is_none());
    }
    app.handle_server_event(corrected_report(75, 5), &mut remote);
    let baseline = app.kv_cache.kv_cache_baseline.as_ref().unwrap();
    assert_eq!(baseline.completed_at, original);
    assert_eq!(baseline.input_tokens, 75);
    assert_eq!(app.total_session_tokens(), Some((75, 5)));
    assert_eq!(app.current_stream_context_tokens(), Some(75));
}
