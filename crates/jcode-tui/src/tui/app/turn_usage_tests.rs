use super::*;
use crate::tui::TuiState;
use crate::tui::backend::DebugEvent;

fn report(input_tokens: Option<u64>, output_tokens: Option<u64>) -> StreamEvent {
    StreamEvent::TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
    }
}

async fn seed_prompt(app: &mut App) -> Instant {
    app.begin_kv_cache_request(&[Message::user("previous")], &[], "system", "");
    app.apply_stream_usage_input_report(Some(700), Some(77), None);
    app.cost.remote_call.prompt_tokens = Some(777);
    app.add_live_tokens(700, 8);
    app.push_turn_footer(None);
    app.registry
        .compaction()
        .write()
        .await
        .update_observed_input_tokens(777);
    crate::session_telemetry::save_context(&app.session, 777, None, "inline-test", None, None);
    app.kv_cache
        .kv_cache_baseline
        .as_ref()
        .unwrap()
        .completed_at
}

async fn assert_previous_prompt(app: &App, original: Instant) {
    assert_eq!(app.current_stream_context_tokens(), Some(777));
    assert_eq!(app.streaming.streaming_cache_read_tokens, Some(77));
    assert_eq!(
        app.kv_cache
            .kv_cache_baseline
            .as_ref()
            .unwrap()
            .completed_at,
        original
    );
    assert_eq!(
        app.registry
            .compaction()
            .read()
            .await
            .stats()
            .observed_input_tokens,
        Some(777)
    );
    assert_eq!(
        crate::session_telemetry::load_context(&app.session)
            .unwrap()
            .context_tokens,
        777
    );
}

#[tokio::test]
async fn inline_usage_real_submission_preserves_context_not_request_counters() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let (mut app, _) = fixture(&Script::new(Mode::Raw, vec![start("inline_probe"), end()])).await;
    let original = seed_prompt(&mut app).await;
    app.cost
        .remote_call
        .usage
        .observe(Some(700), Some(8), Some(77), None);
    app.is_processing = false;
    app.input = "continue with this request".into();
    app.cursor_pos = app.input.len();
    let mut debug = app.enable_debug_socket();
    app.submit_input();
    assert!(app.pending_turn);
    assert_previous_prompt(&app, original).await;
    assert_eq!(app.streaming_tokens(), (0, 0));
    assert_eq!(app.streaming_cache_tokens(), (None, None));
    assert!(app.cost.remote_call.usage.is_empty());
    assert!(app.build_turn_footer(None).is_none());
    assert!(
        std::iter::from_fn(|| debug.try_recv().ok()).any(|event| matches!(
            event,
            DebugEvent::TokenUsage {
                input_tokens: None,
                output_tokens: None,
                ..
            }
        ))
    );
    let error = app
        .run_inline_turn(
            wait::InlineView::default(),
            &mut futures::stream::pending(),
            None,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains(INFERENCE_NO_REPLAY));
    assert_previous_prompt(&app, original).await;
    assert_eq!(app.observed_session_tokens(), (777, 8));
    Ok(())
}

#[tokio::test]
async fn inline_usage_cancelling_native_or_recovery_wait_settles_exactly_once() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for trigger in [native(), fault()] {
        for (counters, receipt) in [(false, false), (true, true), (false, true)] {
            let mut frames = Vec::new();
            if counters {
                frames.push(report(Some(23), Some(4)));
            }
            if receipt {
                frames.push(StreamEvent::MeteredCost(Some(250_000_000)));
            }
            frames.push(trigger.clone());
            let mut script = Script::new(Mode::Raw, frames);
            let (sender, mut rx) = tokio::sync::mpsc::channel(1);
            script.sender = Some(sender);
            let (keys, mut events) = futures::channel::mpsc::unbounded();
            script.cancel_at_wait = Some(keys);
            let (mut app, effects) = fixture(&script).await;
            let original = seed_prompt(&mut app).await;
            tokio::time::timeout(
                Duration::from_secs(3),
                app.run_inline_turn(wait::InlineView::default(), &mut events, None),
            )
            .await??;
            assert!(rx.try_recv().is_err());
            assert_eq!(effects.0.load(Ordering::SeqCst), 0);
            assert_eq!(script.requests.load(Ordering::SeqCst), 1);
            assert!(
                app.display_messages
                    .iter()
                    .any(|row| row.content == "Interrupted")
            );
            assert_previous_prompt(&app, original).await;
            assert_eq!(
                app.observed_session_tokens(),
                if counters { (800, 12) } else { (777, 8) }
            );
            assert_eq!(app.cost.total_cost, if receipt { 0.25 } else { 0.0 });
            assert_eq!(app.cost.priced, receipt);
            assert!(app.cost.price_available());
            assert_eq!(app.cost.tokens_partial(), receipt && !counters);
            assert!(!app.session.has_omitted_response_since(0));
        }
    }
    Ok(())
}

#[tokio::test]
async fn inline_usage_validates_tool_stream_before_replacing_the_previous_prompt() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for tail in [
        vec![start("inline_probe"), end()],
        vec![
            start("inline_probe"),
            StreamEvent::ToolUseEnd,
            StreamEvent::MessageEnd {
                stop_reason: Some("max_tokens".into()),
            },
        ],
        vec![
            StreamEvent::ToolResult {
                tool_use_id: "orphan".into(),
                content: "ran".into(),
                is_error: false,
            },
            end(),
        ],
    ] {
        for observed in [false, true] {
            let mut events = Vec::new();
            if observed {
                events.extend([
                    report(Some(12), Some(3)),
                    StreamEvent::MeteredCost(Some(125_000_000)),
                ]);
            }
            events.extend(tail.clone());
            let (mut app, effects) = fixture(&Script::new(Mode::Raw, events)).await;
            let original = seed_prompt(&mut app).await;
            let mut input = futures::stream::pending();
            let error = app
                .run_inline_turn(wait::InlineView::default(), &mut input, None)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(INFERENCE_NO_REPLAY), "{error:#}");
            assert_eq!(effects.0.load(Ordering::SeqCst), 0);
            assert_previous_prompt(&app, original).await;
            assert_eq!(app.cost.total_cost, if observed { 0.125 } else { 0.0 });
            assert_eq!(
                app.observed_session_tokens(),
                if observed { (789, 11) } else { (777, 8) }
            );
            assert!(!app.cost.tokens_partial());
            assert!(!app.session.has_omitted_response_since(0));
        }
    }
    Ok(())
}

#[tokio::test]
async fn inline_usage_silent_output_only_and_zero_have_distinct_context_and_debug_evidence()
-> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for (input, output) in [
        (None, None),
        (None, Some(9)),
        (None, Some(0)),
        (Some(0), Some(0)),
    ] {
        let mut events = vec![StreamEvent::TextDelta("answer".into()), end()];
        if output.is_some() {
            events.push(report(input, output));
        }
        let (mut app, _) = fixture(&Script::new(Mode::Raw, events)).await;
        seed_prompt(&mut app).await;
        let mut debug = app.enable_debug_socket();
        let mut keys = futures::stream::pending();
        app.run_inline_turn(wait::InlineView::default(), &mut keys, None)
            .await?;
        assert_eq!(app.current_stream_context_tokens(), input);
        assert_eq!(app.last_turn_input_tokens, input);
        assert_eq!(
            app.registry
                .compaction()
                .read()
                .await
                .stats()
                .observed_input_tokens,
            input
        );
        assert_eq!(
            crate::session_telemetry::load_context(&app.session).map(|v| v.context_tokens),
            input
        );
        assert!(app.last_api_completed.is_none() && app.kv_cache.kv_cache_baseline.is_none());
        assert!(
            app.token_accounting
                .cache_next_optimal_input_tokens
                .is_none()
        );
        assert_eq!(app.cost.tokens_partial(), input.is_none());
        assert_eq!(
            app.observed_session_tokens(),
            (777, 8 + output.unwrap_or(0))
        );
        let mut updates = vec![];
        while let Ok(event) = debug.try_recv() {
            if let DebugEvent::TokenUsage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            } = event
            {
                updates.push((
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                ));
            }
        }
        assert_eq!(updates, vec![(input, output, None, None)]);
        let snapshot = serde_json::to_value(app.create_debug_snapshot())?;
        assert_eq!(snapshot["input_tokens"], serde_json::json!(input));
        assert_eq!(snapshot["output_tokens"], serde_json::json!(output));
        assert!(snapshot["cache_read_input_tokens"].is_null());
    }
    Ok(())
}

#[tokio::test]
async fn inline_usage_failed_relay_start_does_not_poison_complete_totals() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for events in [vec![fault()], vec![rollback(), fault()]] {
        let (mut app, _) = fixture(&Script::new(Mode::Relay, events)).await;
        let original = seed_prompt(&mut app).await;
        app.cost.priced = true;
        app.cost.total_cost = 0.25;
        let mut input = futures::stream::pending();
        assert!(
            app.run_inline_turn(wait::InlineView::default(), &mut input, None)
                .await
                .is_err()
        );
        assert_previous_prompt(&app, original).await;
        assert!(!app.cost.remote_call.response_only);
        app.mark_stream_usage_call_boundary();
        assert!(app.cost.price_available() && !app.cost.tokens_partial());
        assert_eq!(app.cost.total_cost, 0.25);
        assert_eq!(app.observed_session_tokens(), (777, 8));
    }
    Ok(())
}

#[tokio::test]
async fn inline_usage_terminal_error_settles_observed_attempt_not_preview() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let script = Script::new(
        Mode::Raw,
        vec![
            report(Some(12), Some(3)),
            StreamEvent::MeteredCost(Some(125_000_000)),
            StreamEvent::ServingAccount {
                account_key: "fixture".into(),
            },
            end(),
        ],
    );
    let (mut app, _) = fixture(&script).await;
    let original = seed_prompt(&mut app).await;
    let view = wait::InlineView {
        fail_after_receipt: true,
        ..Default::default()
    };
    let error = app
        .run_inline_turn(view, &mut futures::stream::pending(), None)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "terminal disconnected");
    assert_previous_prompt(&app, original).await;
    assert_eq!(app.observed_session_tokens(), (789, 11));
    assert_eq!(app.cost.total_cost, 0.125);
    assert_eq!(app.streaming.response_output.pending_cost, 0.0);
    Ok(())
}

#[tokio::test]
async fn inline_usage_rollback_resets_debug_but_keeps_each_attempt_cost() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let events = vec![
        report(Some(20), Some(3)),
        StreamEvent::MeteredCost(Some(125_000_000)),
        rollback(),
        StreamEvent::MeteredCost(Some(250_000_000)),
        start("inline_probe"),
        end(),
    ];
    let (mut app, _) = fixture(&Script::new(Mode::Raw, events)).await;
    let original = seed_prompt(&mut app).await;
    let mut debug = app.enable_debug_socket();
    assert!(
        app.run_inline_turn(
            wait::InlineView::default(),
            &mut futures::stream::pending(),
            None
        )
        .await
        .is_err()
    );
    assert_previous_prompt(&app, original).await;
    assert_eq!(app.observed_session_tokens(), (797, 11));
    assert_eq!(app.cost.total_cost, 0.375);
    assert!(app.cost.price_available() && app.cost.tokens_partial());
    let mut updates = vec![];
    while let Ok(event) = debug.try_recv() {
        if let DebugEvent::TokenUsage {
            input_tokens,
            output_tokens,
            ..
        } = event
        {
            updates.push((input_tokens, output_tokens));
        }
    }
    assert_eq!(updates, vec![(Some(20), Some(3)), (None, None)]);
    Ok(())
}

#[tokio::test]
async fn inline_usage_only_checked_prompts_seed_context_or_cache() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for (inclusive, input, read, write, expected) in [
        (true, Some(5), 9, 0, None),
        (false, Some(10), 1, u64::MAX, None),
        (false, None, 6, 2, None),
        (false, Some(30), 0, 0, Some(30)),
        (false, Some(0), 6, 2, Some(8)),
    ] {
        let events = vec![
            StreamEvent::InputIncludesCache(inclusive),
            StreamEvent::TokenUsage {
                input_tokens: input,
                output_tokens: Some(3),
                cache_read_input_tokens: Some(read),
                cache_creation_input_tokens: Some(write),
            },
            StreamEvent::TextDelta("answer".into()),
            end(),
        ];
        let (mut app, _) = fixture(&Script::new(Mode::Raw, events)).await;
        seed_prompt(&mut app).await;
        app.run_inline_turn(
            wait::InlineView::default(),
            &mut futures::stream::pending(),
            None,
        )
        .await?;
        assert_eq!(app.current_stream_context_tokens(), expected);
        assert_eq!(app.last_turn_input_tokens, expected);
        assert_eq!(
            app.registry
                .compaction()
                .read()
                .await
                .stats()
                .observed_input_tokens,
            expected
        );
        assert_eq!(
            crate::session_telemetry::load_context(&app.session).map(|v| v.context_tokens),
            expected
        );
        assert_eq!(app.cost.tokens_partial(), expected.is_none());
        assert_eq!(app.token_accounting.total_cache_read_tokens, 77 + read);
        assert_eq!(app.token_accounting.total_cache_creation_tokens, write);
        assert_eq!(app.token_accounting.last_cache_prompt_tokens, expected);
        let reusable = expected == Some(8);
        assert_eq!(app.kv_cache.kv_cache_baseline.is_some(), reusable);
        assert_eq!(app.last_api_completed.is_some(), reusable);
        assert_eq!(
            app.token_accounting.cache_next_optimal_input_tokens,
            reusable.then_some(8)
        );
        if expected.is_none() {
            assert!(
                app.info_widget_data()
                    .cache_hit_info
                    .unwrap()
                    .hit_ratio()
                    .is_none()
            );
            assert_eq!(
                app.observed_session_tokens(),
                (777 + input.unwrap_or(8), 11)
            );
            assert!(app.session.token_usage_totals().partial);
        }
    }
    Ok(())
}

#[tokio::test]
async fn inline_usage_mid_call_compaction_prevents_revival_not_settlement() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for late_output in [false, true] {
        let (mut app, _) = fixture(&Script::new(Mode::Raw, vec![])).await;
        seed_prompt(&mut app).await;
        let request = receipts::InlineRequest::capture(&app);
        app.begin_kv_cache_request(&[Message::user("long prompt")], &[], "system", "");
        let mut usage = jcode_provider_core::SimpleCompletionUsage {
            request_provider: Some("inline-test".into()),
            input_includes_cache: Some(false),
            ..Default::default()
        };
        usage.observe(Some(20), Some(4), Some(30), None);
        app.preview_local_usage(&usage);
        app.handle_compaction_event(crate::compaction::CompactionEvent {
            trigger: "semantic".into(),
            pre_tokens: Some(777),
            post_tokens: Some(12),
            tokens_saved: None,
            duration_ms: None,
            messages_dropped: None,
            messages_compacted: Some(3),
            summary_chars: Some(12),
            active_messages: Some(2),
        });
        if late_output {
            usage.observe(None, Some(6), None, None);
            app.preview_local_usage(&usage);
        }
        assert_eq!(app.current_stream_context_tokens(), None);
        app.observe_local_receipt(Some(125_000_000));
        let stored = app
            .finish_inline_attempt(usage, true, &request, Duration::from_secs(2))
            .await
            .unwrap();
        app.push_turn_footer(None);
        assert_eq!(stored.prompt_tokens, Some(50));
        assert_eq!(stored.metered_cost_nanos, Some(125_000_000));
        assert_eq!(
            app.observed_session_tokens(),
            (827, if late_output { 14 } else { 12 })
        );
        assert_eq!(app.token_accounting.total_cache_read_tokens, 107);
        assert_eq!(app.current_stream_context_tokens(), None);
        assert!(!app.cost.tokens_partial() && app.cost.price_available());
        assert!(app.last_api_completed.is_none() && app.kv_cache.kv_cache_baseline.is_none());
        assert!(
            app.token_accounting
                .cache_next_optimal_input_tokens
                .is_none()
        );
        assert!(
            app.registry
                .compaction()
                .read()
                .await
                .stats()
                .observed_input_tokens
                .is_none()
        );
        assert!(crate::session_telemetry::load_context(&app.session).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn inline_usage_late_receipt_never_prices_incomplete_history_or_duplicates() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for (receipt, counters, duplicate) in [
        (Some(0), None, false),
        (Some(125_000_000), Some(9), false),
        (None, Some(9), false),
        (Some(125_000_000), None, true),
    ] {
        let mut events = vec![
            StreamEvent::TextDelta("answer".into()),
            end(),
            StreamEvent::MeteredCost(receipt),
        ];
        if duplicate {
            events.push(StreamEvent::MeteredCost(receipt));
        }
        if counters.is_some() {
            events.push(report(None, counters));
        }
        let (mut app, result) = run(&Script::new(Mode::Raw, events), 0, 1).await;
        result?;
        let priced = receipt.is_some() && !duplicate;
        assert_eq!(app.cost.price_available(), priced);
        assert_eq!(app.cost.priced, priced);
        assert_eq!(
            app.cost.total_cost,
            if priced {
                receipt.unwrap() as f64 / 1e9
            } else {
                0.0
            }
        );
        assert_eq!(app.cost.observed_tokens, counters.is_some());
        assert!(app.cost.tokens_partial());
        assert!(app.compute_streaming_tps().is_none());
        let footer = app.build_turn_footer(None).unwrap();
        assert!(footer.contains("partial usage"));
        assert_eq!(footer.contains("at API rates"), priced);
        assert_eq!(footer.contains("unpriced"), receipt.is_none());
        let totals = Session::load(&app.session.id)?.token_usage_totals();
        assert!(totals.partial && totals.metered_cost_nanos.is_none());
    }
    let events = vec![
        StreamEvent::TextDelta("answer".into()),
        end(),
        StreamEvent::MeteredCost(Some(250_000_000)),
        StreamEvent::CacheWriteTtls(crate::message::CacheWriteTtls {
            five_minutes: 0,
            one_hour: 0,
        }),
        report(Some(12), Some(3)),
    ];
    let (app, result) = run(&Script::new(Mode::Raw, events), 0, 1).await;
    result?;
    assert_eq!(app.cost.total_cost, 0.25);
    assert_eq!(app.observed_session_tokens(), (12, 3));
    assert_eq!(
        app.session.token_usage_totals().complete_cost_nanos(),
        Some(250_000_000)
    );
    Ok(())
}
