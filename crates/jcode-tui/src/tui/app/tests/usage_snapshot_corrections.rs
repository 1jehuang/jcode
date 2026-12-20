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
fn live_api_cost_failed_remote_attempt_keeps_usage_not_provisional_context() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    for terminal in [
        ServerEvent::RetryRollback { attempt: 2, max: 3 },
        ServerEvent::Interrupted,
        ServerEvent::Error {
            id: 42,
            message: "provider failed hard".into(),
            retry_after_secs: None,
        },
    ] {
        for input in [75, 0] {
            let mut app = cache_accounting_openai_app();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.current_message_id = Some(42);
            app.is_processing = true;
            app.handle_server_event(corrected_report(200, 10), &mut remote);
            let original = app.last_api_completed.unwrap();
            app.handle_server_event(usage_kv_start(), &mut remote);
            app.handle_server_event(corrected_report(100, 6), &mut remote);
            app.handle_server_event(corrected_report(input, 5), &mut remote);
            assert_eq!(app.current_stream_context_tokens(), Some(input));
            app.handle_server_event(terminal.clone(), &mut remote);
            assert_eq!(app.info_widget_data().observed_context_tokens, Some(200));
            assert_eq!(app.cache_ttl_status().unwrap().cached_tokens, Some(200));
            assert_eq!(app.last_api_completed, Some(original));
            assert_eq!(
                app.kv_cache
                    .kv_cache_baseline
                    .as_ref()
                    .unwrap()
                    .completed_at,
                original
            );
            assert_eq!(
                app.token_accounting.cache_next_optimal_input_tokens,
                Some(200)
            );
            assert_eq!(app.total_session_tokens(), Some((200 + input, 15)));
            assert_eq!(app.cost.total_cost, 2e-9);
            assert_eq!(app.streaming_tokens(), (0, 0));
            if matches!(terminal, ServerEvent::RetryRollback { .. }) {
                app.handle_server_event(corrected_report(81, 4), &mut remote);
                assert_eq!(app.current_stream_context_tokens(), Some(81));
                assert_eq!(app.total_session_tokens(), Some((281 + input, 19)));
                let baseline = app.kv_cache.kv_cache_baseline.as_ref().unwrap();
                assert_eq!(baseline.signature.as_ref().unwrap().messages_hash, 3);
            }
        }
    }
}

#[test]
fn live_api_cost_usage_only_network_retry_keeps_the_last_accepted_prompt() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    for phase in [
        crate::message::ConnectionPhase::Retrying { attempt: 2, max: 3 }.to_string(),
        crate::network_retry::waiting_for_network_connection_phase("offline"),
    ] {
        for signature in [true, false] {
            let mut app = cache_accounting_openai_app();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.is_processing = true;
            app.handle_server_event(corrected_report(200, 10), &mut remote);
            let original = app.last_api_completed.unwrap();
            app.handle_server_event(usage_kv_start(), &mut remote);
            app.resume_streaming_tps();
            app.handle_server_event(corrected_report(100, 0), &mut remote);
            // Daemon recovery emits no RetryRollback if there is no draft,
            // and can send the retry phase both before and after backoff.
            for _ in 0..2 {
                app.handle_server_event(
                    ServerEvent::ConnectionPhase {
                        phase: phase.clone(),
                    },
                    &mut remote,
                );
                assert_eq!(app.current_stream_context_tokens(), Some(200));
                assert_eq!(app.last_api_completed, Some(original));
                assert_eq!(app.streaming_tokens(), (0, 0));
                assert!(app.streaming.streaming_tps_start.is_none());
                assert_eq!(app.total_session_tokens(), Some((300, 10)));
            }
            if signature {
                app.handle_server_event(usage_kv_start(), &mut remote);
            }
            app.handle_server_event(corrected_report(81, 4), &mut remote);
            app.handle_server_event(ServerEvent::Interrupted, &mut remote);
            assert_eq!(app.current_stream_context_tokens(), Some(200));
            assert_eq!(app.last_api_completed, Some(original));
            assert_eq!(app.cache_ttl_status().unwrap().cached_tokens, Some(200));
            assert_eq!(app.total_session_tokens(), Some((381, 14)));
            assert!((app.cost.total_cost - 3e-9).abs() < 1e-16);
        }
    }
}

#[test]
fn live_api_cost_remote_silent_retry_and_late_accepted_prompt_are_distinct() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut app = cache_accounting_openai_app();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(corrected_report(200, 10), &mut remote);
    let original = app.last_api_completed;
    let end = || ServerEvent::MessageEnd { stop_reason: None };
    for signature in [true, false] {
        if signature {
            app.handle_server_event(usage_kv_start(), &mut remote);
        } else {
            app.mark_stream_usage_call_boundary();
        }
        app.handle_server_event(end(), &mut remote);
        assert_eq!(app.current_stream_context_tokens(), None);
        assert!(app.cost.tokens_partial());
        app.handle_server_event(
            ServerEvent::RetryRollback { attempt: 2, max: 3 },
            &mut remote,
        );
        assert_eq!(app.total_session_tokens(), Some((200, 10)));
        assert_eq!(app.current_stream_context_tokens(), Some(200));
        assert_eq!(app.last_api_completed, original);
        assert!(app.cost.price_available());
    }
    app.handle_server_event(end(), &mut remote);
    let mut late = corrected_report(250, 2);
    if let ServerEvent::TokenUsage {
        cache_read_input, ..
    } = &mut late
    {
        *cache_read_input = Some(150);
    }
    app.handle_server_event(late, &mut remote);
    assert_eq!(
        app.token_accounting.last_cache_optimal_input_tokens,
        Some(200)
    );
    app.handle_server_event(
        ServerEvent::ConnectionPhase {
            phase: crate::message::ConnectionPhase::Retrying { attempt: 2, max: 3 }.to_string(),
        },
        &mut remote,
    );
    app.handle_server_event(ServerEvent::Interrupted, &mut remote);
    assert_eq!(app.current_stream_context_tokens(), Some(250));
    assert_eq!(app.total_session_tokens(), Some((450, 12)));
    assert_eq!(app.cost.total_cost, 2e-9);
}

#[test]
fn live_api_cost_silent_rollback_after_compaction_keeps_coverage_not_context() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut app = cache_accounting_openai_app();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(corrected_report(200, 10), &mut remote);
    app.handle_server_event(usage_kv_start(), &mut remote);
    app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
    app.invalidate_kv_cache_after_compaction();
    app.handle_server_event(
        ServerEvent::RetryRollback { attempt: 2, max: 3 },
        &mut remote,
    );
    assert_eq!(app.current_stream_context_tokens(), None);
    assert!(app.cache_ttl_status().is_none());
    assert!(app.cost.price_available());
    assert_eq!(app.total_session_tokens(), Some((200, 10)));
}

#[test]
fn live_api_cost_remote_debug_clears_with_snapshot_and_history_replacement() {
    use crate::protocol::{ServerEvent, UsagePricingStatus};
    use crate::tui::backend::DebugEvent;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut app = cache_accounting_openai_app();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let mut events = app.enable_debug_socket();
    for replacement in 0..3 {
        app.handle_server_event(corrected_report(0, 0), &mut remote);
        assert!(app.cost.observed_tokens);
        assert!(matches!(
            events.try_recv(),
            Ok(DebugEvent::TokenUsage {
                input_tokens: Some(0),
                output_tokens: Some(0),
                ..
            })
        ));
        match replacement {
            0 => {
                let mut missing = live_cost_report(0, 0, None, None);
                if let ServerEvent::TokenUsage { pricing, .. } = &mut missing {
                    *pricing = Some(UsagePricingStatus::Partial);
                }
                app.handle_server_event(missing, &mut remote);
                assert!(app.cost.tokens_partial());
            }
            1 => app.apply_history_usage(None, Some((25, 4)), true, true),
            _ => app.reset_session_usage(),
        }
        assert!(!app.cost.observed_tokens);
        assert!(matches!(
            events.try_recv(),
            Ok(DebugEvent::TokenUsage {
                input_tokens: None,
                output_tokens: None,
                ..
            })
        ));
    }
}

#[test]
fn live_api_cost_compaction_fences_late_frames_until_a_new_request() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    for signature in [false, true] {
        for early in [false, true] {
            let mut app = cache_accounting_openai_app();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            if signature {
                app.handle_server_event(usage_kv_start(), &mut remote);
            }
            if early {
                app.handle_server_event(corrected_report(100, 2), &mut remote);
            }
            app.invalidate_kv_cache_after_compaction();
            for (input, output) in [(0, 0), (75, 5)] {
                app.handle_server_event(corrected_report(input, output), &mut remote);
                app.push_turn_footer(None);
                assert_eq!(app.total_session_tokens(), Some((input, output)));
                assert_eq!(app.cost.total_cost, 1e-9);
                assert_eq!(app.current_stream_context_tokens(), None);
                assert!(app.last_turn_input_tokens.is_none());
                assert!(app.kv_cache.kv_cache_baseline.is_none());
                assert!(
                    app.token_accounting
                        .cache_next_optimal_input_tokens
                        .is_none()
                );
            }
            app.handle_server_event(
                crate::protocol::ServerEvent::RetryRollback { attempt: 2, max: 3 },
                &mut remote,
            );
            app.handle_server_event(corrected_report(88, 3), &mut remote);
            assert_eq!(app.current_stream_context_tokens(), None);
            assert_eq!(app.total_session_tokens(), Some((163, 8)));
            app.handle_server_event(usage_kv_start(), &mut remote);
            app.handle_server_event(corrected_report(12, 1), &mut remote);
            assert_eq!(app.current_stream_context_tokens(), Some(12));
            assert_eq!(app.total_session_tokens(), Some((175, 9)));
            assert_eq!(
                app.token_accounting.cache_next_optimal_input_tokens,
                Some(12)
            );
        }
    }
}

#[test]
fn live_api_cost_malformed_correction_hides_rates_and_repairs_without_renewal() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = rt.enter();
    let mut app = cache_accounting_openai_app();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let report = |read| {
        let mut event = corrected_report(100, 10);
        if let ServerEvent::TokenUsage {
            cache_read_input, ..
        } = &mut event
        {
            *cache_read_input = Some(read);
        }
        event
    };
    for _ in 0..3 {
        app.handle_server_event(usage_kv_start(), &mut remote);
        app.handle_server_event(report(50), &mut remote);
    }
    let original = app.last_api_completed.unwrap();
    app.handle_server_event(report(101), &mut remote);
    let info = app.info_widget_data().cache_hit_info.unwrap();
    assert!(info.hit_ratio().is_none() && info.optimal_ratio().is_none());
    assert!(info.last_ratio().is_none());
    assert!(app.cost.price_available() && app.cost.tokens_partial());
    assert!(app.last_api_completed.is_none());
    assert_eq!(app.current_stream_context_tokens(), None);
    let stats = cache_accounting_stats(&mut app);
    assert!(stats.contains("cache_read_pct_of_effective_prompt: unknown"));
    assert!(stats.contains("cache_read_pct_of_optimal_input: None"));
    app.handle_server_event(report(20), &mut remote);
    let info = app.info_widget_data().cache_hit_info.unwrap();
    assert_eq!(info.hit_ratio(), Some(0.4));
    assert_eq!(info.optimal_ratio(), Some(0.6));
    assert_eq!(app.last_api_completed, Some(original));
    assert_eq!(app.total_session_tokens(), Some((300, 30)));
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
    for (zero, read) in [(false, None), (false, Some(17)), (true, None)] {
        let mut replacement = if zero {
            corrected_report(0, 0)
        } else {
            live_cost_report(0, 0, read, None)
        };
        if !zero && let ServerEvent::TokenUsage { pricing, .. } = &mut replacement {
            *pricing = Some(UsagePricingStatus::Partial);
        }
        app.handle_server_event(replacement, &mut remote);
        assert_eq!(app.token_accounting.cache_next_optimal_input_tokens, None);
        assert!(app.kv_cache.kv_cache_baseline.is_none());
        assert!(app.last_api_completed.is_none());
        assert_eq!(app.current_stream_context_tokens(), zero.then_some(0));
        assert_eq!(app.cost.remote_call.usage.input_tokens, zero.then_some(0));
        assert_eq!(app.cost.remote_call.usage.output_tokens, zero.then_some(0));
        assert_eq!(
            app.token_accounting.total_cache_read_tokens,
            read.unwrap_or(0)
        );
        assert!(app.cache_ttl_status().is_none());
        app.handle_server_event(corrected_report(75, 5), &mut remote);
        assert_eq!(
            app.kv_cache
                .kv_cache_baseline
                .as_ref()
                .unwrap()
                .completed_at,
            original
        );
        assert_eq!(app.total_session_tokens(), Some((75, 5)));
        assert_eq!(app.token_accounting.total_cache_read_tokens, 0);
    }
    let baseline = app.kv_cache.kv_cache_baseline.as_ref().unwrap();
    assert_eq!(baseline.completed_at, original);
    assert_eq!(baseline.input_tokens, 75);
    assert_eq!(app.total_session_tokens(), Some((75, 5)));
    assert_eq!(app.current_stream_context_tokens(), Some(75));
}
