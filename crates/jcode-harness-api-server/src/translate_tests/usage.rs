use super::*;
use jcode_harness_api::UsagePricingStatus::{Metered, Partial, Unpriced};

fn acknowledged_turn(state: &mut BridgeState) -> Value {
    let out = state.api_request_to_legacy(
        &json!({"req":"send_message", "id":2, "session_id":"s1", "content":"hi"}),
    );
    let id = &legacy_out(&out)["id"];
    let accepted = state.legacy_event_to_api(&json!({"type":"ack", "id":id}));
    assert!(matches!(
        accepted[0].event,
        ApiEvent::MessageAccepted { .. }
    ));
    json!({"type":"done", "id":id})
}

#[test]
fn token_usage_silent_latest_attempt_replaces_only_this_turns_prior_receipt() {
    let mut state = state_with_session();
    for boundary in ["retry_rollback", "kv_cache_request"] {
        let done = acknowledged_turn(&mut state);
        let first = state.legacy_event_to_api(&json!({
            "type":"tokens", "input":10, "output":2, "prompt_tokens":15,
            "cache_read_input":5, "effective_budget":100, "pricing":{"status":"metered", "nanos":42}
        }));
        assert!(matches!(
            first[0].event,
            ApiEvent::TokenUsage {
                pricing: Some(Metered { nanos: 42 }),
                ..
            }
        ));
        assert!(
            state
                .legacy_event_to_api(&json!({"type":boundary}))
                .is_empty()
        );
        state.legacy_event_to_api(&json!({"type":"text_delta", "text":"answer"}));
        let end = state.legacy_event_to_api(&json!({"type":"message_end"}));
        assert_eq!(end.len(), 1);
        assert!(matches!(end[0].event, ApiEvent::TextDone { .. }));
        let frames = state.legacy_event_to_api(&done);
        assert_eq!(frames.len(), 2, "{boundary}: {frames:?}");
        assert_eq!(
            json!(frames[0]),
            json!({"v":1, "ev":"token_usage", "session_id":"s1",
                "input":0, "output":0, "pricing":{"status":"partial"}})
        );
        assert!(matches!(frames[1].event, ApiEvent::TurnDone { .. }));
        assert!(state.legacy_event_to_api(&done).is_empty());

        // Legacy turns without a single receipt must still have no usage.
        let done = acknowledged_turn(&mut state);
        state.legacy_event_to_api(&json!({"type":boundary}));
        let frames = state.legacy_event_to_api(&done);
        assert_eq!(frames.len(), 1);
        assert!(matches!(frames[0].event, ApiEvent::TurnDone { .. }));
    }
}

#[test]
fn token_usage_late_zero_or_daemon_partial_prevents_synthetic_replacement() {
    use jcode_base::protocol::{ServerEvent, UsagePricingStatus as Daemon};

    for (pricing, prompt, expected) in [
        (
            Some(Daemon::Metered { nanos: 0 }),
            Some(0),
            Some(Metered { nanos: 0 }),
        ),
        (Some(Daemon::Partial), None, Some(Partial)),
        (None, Some(0), None),
    ] {
        let mut state = state_with_session();
        let done = acknowledged_turn(&mut state);
        state.legacy_event_to_api(&json!({"type":"tokens", "input":10, "output":2}));
        for kind in ["retry_rollback", "kv_cache_request", "message_end"] {
            assert!(state.legacy_event_to_api(&json!({"type":kind})).is_empty());
        }
        let receipt = state.legacy_event_to_api(&json!(ServerEvent::TokenUsage {
            response_only: false,
            input: 0,
            output: 0,
            prompt_tokens: prompt,
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            pricing,
            effective_budget: None,
        }));
        assert!(matches!(receipt[0].event, ApiEvent::TokenUsage {
            input: 0, output: 0, prompt_tokens, pricing, ..
        } if prompt_tokens == prompt && pricing == expected));
        let frames = state.legacy_event_to_api(&done);
        assert_eq!(frames.len(), 1);
        assert!(matches!(frames[0].event, ApiEvent::TurnDone { .. }));
    }
}

#[test]
fn token_usage_response_only_keeps_exact_price_until_replaced() {
    use jcode_base::protocol::{ServerEvent, UsagePricingStatus as Daemon};

    let mut state = state_with_session();
    let done = acknowledged_turn(&mut state);
    let snapshot = ServerEvent::TokenUsage {
        response_only: true,
        input: 8,
        output: 2,
        prompt_tokens: Some(12),
        cache_read_input: Some(4),
        cache_creation_input: None,
        cache_write_ttls: None,
        pricing: Some(Daemon::Metered { nanos: u64::MAX }),
        effective_budget: None,
    };
    let frames = state.legacy_event_to_api(&json!(snapshot));
    assert_eq!(
        json!(frames),
        json!([{"v":1,"ev":"token_usage","session_id":"s1","input":8,"output":2,
            "prompt_tokens":12,"cache_read_input":4,
            "pricing":{"status":"metered","nanos":"18446744073709551615"}}])
    );

    // The next response can arrive after the text ends, without a price.
    for kind in ["kv_cache_request", "message_end"] {
        assert!(state.legacy_event_to_api(&json!({"type":kind})).is_empty());
    }
    let replacement = state.legacy_event_to_api(&json!({
        "type":"tokens", "response_only":true, "input":1, "output":0, "prompt_tokens":1
    }));
    assert_eq!(
        json!(replacement),
        json!([{"v":1,"ev":"token_usage","session_id":"s1","input":1,"output":0,"prompt_tokens":1}])
    );
    let frames = state.legacy_event_to_api(&done);
    assert_eq!(frames.len(), 1);
    assert!(matches!(frames[0].event, ApiEvent::TurnDone { .. }));
}

#[test]
fn token_usage_translates_only_the_current_daemon_receipt() {
    use jcode_base::protocol::{ServerEvent, UsagePricingStatus as Daemon};

    let mut state = state_with_session();
    for (pricing, expected) in [
        (
            Some(Daemon::Metered { nanos: 0 }),
            Some(Metered { nanos: 0 }),
        ),
        (Some(Daemon::Unpriced), Some(Unpriced)),
        (Some(Daemon::Partial), Some(Partial)),
        (None, None),
    ] {
        let snapshot = ServerEvent::TokenUsage {
            response_only: false,
            input: 0,
            output: 0,
            prompt_tokens: Some(0),
            cache_read_input: None,
            cache_creation_input: None,
            cache_write_ttls: None,
            effective_budget: None,
            pricing,
        };
        let frames = state.legacy_event_to_api(&serde_json::to_value(snapshot).unwrap());
        assert_eq!(frames.len(), 1);
        assert!(matches!(
            frames[0].event,
            ApiEvent::TokenUsage { prompt_tokens: Some(0), pricing, .. } if pricing == expected
        ));
    }
    assert!(
        state
            .legacy_event_to_api(&json!({"type":"metered_cost", "nanos":1}))
            .is_empty()
    );
}

#[test]
fn token_usage_never_prices_missing_or_malformed_counters_as_free() {
    let mut state = state_with_session();
    for mut event in [
        json!({"output":1}),
        json!({"input":0}),
        json!({"input":null, "output":2}),
        json!({"input":-1, "output":2}),
        json!({"input":3, "output":"0"}),
        json!({"input":3, "output":0.5}),
        json!({"input":3, "output":0, "prompt_tokens":"0"}),
        json!({"input":3, "output":0, "prompt_tokens":-1}),
        json!({"input":3, "output":0, "cache_read_input":-1}),
        json!({"input":3, "output":0, "cache_creation_input":"0"}),
        json!({"input":3, "output":0, "cache_write_ttls":{"one_hour":0}}),
    ] {
        event["type"] = json!("tokens");
        for pricing in [None, Some(json!({"status":"metered", "nanos":0}))] {
            if let Some(receipt) = pricing {
                event["pricing"] = receipt;
            }
            let frames = state.legacy_event_to_api(&event);
            assert!(
                matches!(
                    frames[0].event,
                    ApiEvent::TokenUsage {
                        prompt_tokens: None,
                        cache_read_input: None,
                        cache_creation_input: None,
                        cache_write_ttls: None,
                        pricing: Some(Partial),
                        ..
                    }
                ),
                "{event}"
            );
        }
    }
}

#[test]
fn token_usage_downgrades_bad_receipts_without_losing_counts() {
    let mut state = state_with_session();
    for price in [
        json!({"status":"metered"}),
        json!({"status":"metered", "nanos":-1}),
        json!({"status":"metered", "nanos":0.5}),
        json!({"status":"metered", "nanos":"0"}),
        json!({"status":"future", "nanos":0}),
    ] {
        let frames = state.legacy_event_to_api(&json!({
            "type":"tokens", "input":3, "output":5, "pricing":price
        }));
        assert!(matches!(
            frames[0].event,
            ApiEvent::TokenUsage {
                input: 3,
                output: 5,
                pricing: Some(Partial),
                ..
            }
        ));
    }
}

#[test]
fn token_usage_ignores_incomplete_ttls_without_losing_the_write_total() {
    let mut state = state_with_session();
    for split in [
        json!({"five_minutes":0}),
        json!({"five_minutes":1,"one_hour":-1}),
        Value::Null,
    ] {
        let frames = state.legacy_event_to_api(&json!({
            "type":"tokens", "input":10, "output":5, "cache_creation_input":42, "cache_write_ttls":split
        }));
        assert!(matches!(
            frames[0].event,
            ApiEvent::TokenUsage {
                cache_creation_input: Some(42),
                cache_write_ttls: None,
                ..
            }
        ));
    }
}

#[test]
fn token_usage_preserves_cache_creation_and_missing_counters() {
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        ..Default::default()
    };
    for cache_creation_input in [None, Some(0), Some(42)] {
        let mut legacy = json!({
            "type": "tokens", "input": 10, "output": 5, "cache_read_input": 2
        });
        if let Some(tokens) = cache_creation_input {
            legacy["cache_creation_input"] = json!(tokens);
        }
        let frames = state.legacy_event_to_api(&legacy);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].event,
            ApiEvent::TokenUsage {
                session_id: "s1".into(),
                input: 10,
                output: 5,
                prompt_tokens: None,
                cache_read_input: Some(2),
                cache_creation_input,
                cache_write_ttls: None,
                pricing: None,
                effective_budget: None,
            }
        );
    }
}

#[test]
fn kv_cache_miss_is_forwarded_with_session() {
    let mut state = BridgeState {
        session_id: Some("s1".into()),
        ..Default::default()
    };
    let wire = serde_json::to_value(jcode_protocol_like_kv_miss()).unwrap();
    let frames = state.legacy_event_to_api(&wire);
    assert_eq!(
        frames.iter().map(|f| f.event.clone()).collect::<Vec<_>>(),
        vec![ApiEvent::KvCacheMiss {
            session_id: "s1".into(),
            reason: "prefix_changed".into(),
            harness_caused: true,
            missed_tokens: 46_000,
            expected_tokens: 50_000,
            read_tokens: 4_000,
            documented_cause: None,
            message: "KV cache miss: ~46K tokens resent".into(),
        }]
    );
}

fn jcode_protocol_like_kv_miss() -> Value {
    json!({
        "type": "kv_cache_miss", "reason": "prefix_changed", "harness_caused": true,
        "missed_tokens": 46_000, "expected_tokens": 50_000, "read_tokens": 4_000,
        "message": "KV cache miss: ~46K tokens resent"
    })
}

#[test]
fn history_response_stats_roundtrip_and_active_turn_suppression() {
    for active in [false, true] {
        let mut state = state_with_session();
        let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":44}));
        let Outbound::Legacy(request) = &out[0] else {
            panic!("expected history request")
        };
        let stats = json!({"input_tokens":30,"output_tokens":4,"cache_read_tokens":6,"cache_creation_tokens":8,
            "prompt_tokens":37,"metered_cost_nanos":0});
        let frames = state.legacy_event_to_api(&json!({
            "type":"history", "id":request["id"], "session_id":"s1",
            "messages":[
                {"role":"user","content":"earlier"},
                {"role":"assistant","content":"earlier answer","response_stats":stats},
                {"role":"user","content":"current"},
                {"role":"assistant","content":"current answer","response_stats":stats}
            ], "activity":{"is_processing":active}
        }));
        let ApiEvent::History { messages, .. } = &frames[0].event else {
            panic!("expected history")
        };
        assert!(messages[0].response_stats.is_none());
        let previous = messages[1].response_stats.as_ref().unwrap();
        assert_eq!(previous.input_tokens, Some(30));
        assert_eq!(previous.output_tokens, Some(4));
        assert_eq!(previous.prompt_tokens, Some(37));
        assert_eq!(previous.metered_cost_nanos, Some(0));
        assert_eq!(previous.cache_read_tokens, Some(6));
        assert_eq!(previous.cache_creation_tokens, Some(8));
        assert_eq!(previous.duration_secs, None);
        assert_eq!(messages[3].response_stats.is_some(), !active);
    }
}

#[test]
fn history_response_stats_old_and_malformed_fields_are_optional() {
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":45}));
    let Outbound::Legacy(request) = &out[0] else {
        panic!("expected history request")
    };
    let frames =
        state.legacy_event_to_api(&json!({"type":"history", "id":request["id"], "messages":[
            {"role":"assistant","content":"old"},
            {"role":"assistant","content":"bad","response_stats":{"input_tokens":"oops"}},
            {"role":"assistant","content":"invalid extras","response_stats":{
                "input_tokens":12,"output_tokens":0,"prompt_tokens":"0","metered_cost_nanos":-1}},
            {"role":"assistant","content":"incomplete","response_stats":{
                "output_tokens":3,"prompt_tokens":0,"metered_cost_nanos":0}}
        ]}));
    let ApiEvent::History { messages, .. } = &frames[0].event else {
        panic!("expected history")
    };
    assert!(
        messages[..2]
            .iter()
            .all(|message| message.response_stats.is_none())
    );
    for (message, output) in messages[2..].iter().zip([0, 3]) {
        let stats = message.response_stats.as_ref().unwrap();
        assert_eq!(stats.output_tokens, Some(output));
        assert_eq!(stats.prompt_tokens, None);
        assert_eq!(stats.metered_cost_nanos, None);
    }
}

#[test]
fn history_response_stats_cross_real_render_protocol_and_sdk_boundary() {
    let mut session = jcode_base::session::Session::create(None, None);
    session.messages = serde_json::from_value(json!([
        {"id":"u","role":"user","content":[{"type":"text","text":"question"}]},
        {"id":"a","role":"assistant","content":[{"type":"text","text":"answer"}],
            "token_usage":{"input_tokens":123,"output_tokens":45,"cache_read_input_tokens":7,"cache_creation_input_tokens":8,
                "prompt_tokens":138,"metered_cost_nanos":u64::MAX}},
        {"id":"u2","role":"user","content":[{"type":"text","text":"remote question"}]},
        {"id":"a2","role":"assistant","content":[{"type":"text","text":"remote answer"}],
            "token_usage":{"response_only":true,"input_tokens":8,"output_tokens":2,"cache_read_input_tokens":4,
                "cache_creation_input_tokens":0,"prompt_tokens":12,"metered_cost_nanos":42}}
    ])).unwrap();
    let legacy: Vec<_> = jcode_base::session::render_messages(&session)
        .into_iter()
        .map(|row| jcode_base::protocol::HistoryMessage {
            role: row.role,
            content: row.content,
            tool_calls: None,
            tool_data: row.tool_data,
            response_stats: row.response_stats,
        })
        .collect();
    let mut state = state_with_session();
    let out = state.api_request_to_legacy(&json!({"req":"get_history", "id":46}));
    let Outbound::Legacy(request) = &out[0] else {
        panic!("expected history request")
    };
    let frames = state.legacy_event_to_api(&json!({"type":"history", "id":request["id"],
        "messages":legacy,"activity":{"is_processing":false}}));
    let wire = serde_json::to_value(&frames[0]).unwrap();
    assert_eq!(
        wire["messages"][1]["response_stats"]["metered_cost_nanos"],
        "18446744073709551615"
    );
    let decoded: jcode_harness_api::ServerFrame = serde_json::from_value(wire).unwrap();
    let ApiEvent::History { messages, .. } = &decoded.event else {
        panic!("expected history")
    };
    // A complete last-response receipt does not cover a remote turn.
    assert_eq!(messages[3].content, "remote answer");
    assert!(messages[3].response_stats.is_none());
    let stats = messages[1].response_stats.as_ref().unwrap();
    assert_eq!(stats.input_tokens, Some(123));
    assert_eq!(stats.output_tokens, Some(45));
    assert_eq!(stats.prompt_tokens, Some(138));
    assert_eq!(stats.metered_cost_nanos, Some(u64::MAX));
    assert_eq!(stats.cache_read_tokens, Some(7));
    assert_eq!(stats.cache_creation_tokens, Some(8));
    assert_eq!(stats.duration_secs, None);
}

/// The account router's choice reaches remote clients so they can show which
/// OAuth account a session bills against. A later event that omits the key
/// keeps the known label, and an explicit null clears it.
#[test]
fn account_label_follows_the_daemons_routed_account() {
    let mut state = state_with_session();
    let frames = state.legacy_event_to_api(&json!({
        "type": "model_changed", "id": 99, "model": "m",
        "provider_oauth_account_label": "work",
    }));
    assert!(
        matches!(&frames[0].event, ApiEvent::ModelInfo { account_label, .. }
        if account_label.as_deref() == Some("work"))
    );
    assert!(
        matches!(state.runtime_info(), ApiEvent::RuntimeInfo { account_label, .. }
        if account_label.as_deref() == Some("work"))
    );

    let frames =
        state.legacy_event_to_api(&json!({"type": "model_changed", "id": 99, "model": "m2"}));
    assert!(
        matches!(&frames[0].event, ApiEvent::ModelInfo { account_label, .. }
        if account_label.as_deref() == Some("work"))
    );

    state.note_models(&json!({"provider_oauth_account_label": null}));
    assert!(state.current_account.is_none());
}
