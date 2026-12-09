use super::*;

#[test]
fn context_cap_requests_reply_broadcast_and_validate() {
    let mut state = state_with_session();
    for cap in [json!(100_000), json!(0), Value::Null] {
        let out = state.api_request_to_legacy(&json!({
            "id": 1971, "req": "set_context_cap", "session_id": "s1",
            "max_context_tokens": cap,
        }));
        let [Outbound::Legacy(request)] = &out[..] else {
            panic!("{out:?}")
        };
        assert_eq!(request["type"], "set_context_cap");
        assert_eq!(request["session_id"], "s1");
        assert_eq!(request["max_context_tokens"], cap);
        let frames = state.legacy_event_to_api(&json!({
            "type": "context_cap_changed", "id": request["id"], "session_id": "s1",
            "max_context_tokens": cap, "effective_budget": 90_000,
        }));
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().any(|f| f.reply_to == Some(1971)));
        assert!(frames.iter().any(|f| f.reply_to.is_none()));
        for frame in frames {
            assert!(
                matches!(frame.event, ApiEvent::ContextCapChanged { effective_budget: 90_000, max_context_tokens, .. }
                if max_context_tokens == cap.as_u64().map(|n| n as usize).filter(|n| *n != 0))
            );
        }
    }
    for cap in [json!(-1), json!(1.5), json!("1000")] {
        let out = state.api_request_to_legacy(&json!({
            "id": 4, "req": "set_context_cap", "session_id": "s1", "max_context_tokens": cap,
        }));
        assert!(
            matches!(&out[..], [Outbound::Reply(frame)] if matches!(frame.event, ApiEvent::Error { code: ErrorCode::InvalidRequest, .. }))
        );
    }
    let frames =
        state.legacy_event_to_api(&json!({ "type": "tokens", "effective_budget": 90_000 }));
    assert!(matches!(
        frames[0].event,
        ApiEvent::TokenUsage {
            effective_budget: Some(90_000),
            ..
        }
    ));
}

/// The account router's choice reaches remote clients so they can show which
/// OAuth account a session bills against. A later event that omits the key
/// keeps the known label, and an explicit null clears it.
