use super::*;

#[test]
fn scoped_context_rejection_replies_once_without_ending_a_turn() {
    for active in [false, true] {
        let mut state = state_with_session();
        state.legacy_event_to_api(&json!({
            "type":"turn_state", "session_id":"s1", "runtime_generation":"runtime",
            "latest_turn_id":1, "turn_id":active.then_some(1),
        }));
        let out = state.api_request_to_legacy(&json!({
            "req":"send_message", "id":28, "session_id":"s1",
            "content":"context", "no_reply":true,
        }));
        let id = legacy_out(&out)["id"].as_u64().unwrap();
        let rejected =
            json!({"type":"error", "id":id, "message":"agent busy", "retry_after_secs":1});
        for unrelated in [
            json!({"type":"ack", "id":id}),
            json!({"type":"error", "id":id+1, "message":"other request"}),
            json!({"type":"done", "id":id}),
        ] {
            assert!(state.legacy_event_to_api(&unrelated).is_empty());
        }
        assert_eq!(
            state.legacy_event_to_api(&rejected),
            [ServerFrame::reply(
                28,
                ApiEvent::Error {
                    code: ErrorCode::Internal,
                    message: "agent busy".into(),
                }
            )]
        );
        assert!(state.legacy_event_to_api(&rejected).is_empty());
        assert!(
            state
                .legacy_event_to_api(&json!({"type":"context_message_added", "id":id}))
                .is_empty()
        );
        assert!(state.pending_no_reply_message_id.is_none());
        assert_eq!(state.observed_turn_active, active);
        assert_eq!(state.turn_fence.active(), active);
    }
}

#[test]
fn mobile_close_requires_an_idle_current_attachment_and_short_deadline() {
    let expires_at_ms = BridgeState::now_ms() + 5_000;
    let close = json!({"type":"mobile_session_close_requested", "session_id":"s1", "expires_at_ms":expires_at_ms});
    assert!(
        BridgeState::default()
            .legacy_event_to_api(&close)
            .is_empty()
    );
    let mut state = state_with_session();
    assert!(state.legacy_event_to_api(&close).is_empty());
    let client = "jcode-desktop-panel/test/mobile_session_close_v1";
    state.client_name = Some(format!("{client}/global-events"));
    assert!(state.legacy_event_to_api(&close).is_empty());
    let attached = || BridgeState {
        client_name: Some(client.into()),
        ..state_with_session()
    };
    let mut state = attached();
    assert_eq!(
        state.legacy_event_to_api(&close),
        [ServerFrame::event(ApiEvent::MobileSessionCloseRequested {
            session_id: "s1".into(),
            expires_at_ms,
        })]
    );
    assert!(!state.observed_turn_active);
    for (field, value) in [
        ("session_id", json!("s2")),
        ("session_id", Value::Null),
        ("expires_at_ms", json!(1)),
        ("expires_at_ms", json!(u64::MAX)),
        ("expires_at_ms", Value::Null),
    ] {
        let mut invalid = close.clone();
        invalid[field] = value;
        assert!(state.legacy_event_to_api(&invalid).is_empty());
    }
    state.api_request_to_legacy(&json!({"req":"attach_session", "session_id":"s2", "id":3}));
    assert!(state.legacy_event_to_api(&close).is_empty());
    let mut state = attached();
    state.api_request_to_legacy(
        &json!({"req":"send_message", "session_id":"s1", "id":4, "content":"hi"}),
    );
    assert!(state.legacy_event_to_api(&close).is_empty());
    let mut state = attached();
    state.legacy_event_to_api(&json!({"type":"peer_user_message", "content":"hi"}));
    assert!(state.legacy_event_to_api(&close).is_empty());

    let mut state = attached();
    state.owns_attachment = true;
    assert_eq!(state.legacy_event_to_api(&close).len(), 1);
    state.api_request_to_legacy(&json!({"req":"detach_session", "session_id":"s1", "id":5}));
    assert!(state.legacy_event_to_api(&close).is_empty());
    assert!(
        state.eof_cleanup().is_none(),
        "detach must not archive or cancel"
    );
}

#[test]
fn peer_user_message_streams_once_on_the_observing_attachment() {
    let content = "  question from another window\n世界  ";
    let peer = json!({"type":"peer_user_message", "content":content});
    for scoped in [false, true] {
        let mut state = state_with_session();
        let identity = json!({"runtime_generation":"runtime", "turn_id":1});
        if scoped {
            state.legacy_event_to_api(&json!({"type":"turn_started", "identity":identity}));
        }
        // Broadcast lifecycle notifications do not identify this attachment.
        state.legacy_event_to_api(&json!({"type":"session", "session_id":"elsewhere"}));
        assert_eq!(
            state.legacy_event_to_api(&peer),
            [ServerFrame::event(ApiEvent::PeerUserMessage {
                session_id: "s1".into(),
                content: content.into(),
            })]
        );
        // Even a peer turn with no model text can finish normally.
        let mut done = json!({"type":"done", "id":42});
        if scoped {
            done = json!({"type":"turn_event", "identity":identity, "event":done});
        }
        assert!(matches!(
            state.legacy_event_to_api(&done).as_slice(),
            [ServerFrame { event: ApiEvent::TurnDone { session_id, .. }, .. }] if session_id == "s1"
        ));
        assert!(state.legacy_event_to_api(&done).is_empty());
    }
}

#[test]
fn peer_user_message_requires_content_and_an_unambiguous_attachment() {
    let peer = json!({"type":"peer_user_message", "content":"hello"});
    assert!(BridgeState::default().legacy_event_to_api(&peer).is_empty());
    let mut state = state_with_session();
    for content in [Value::Null, json!(42), json!(" \n")] {
        let invalid = json!({"type":"peer_user_message", "content":content});
        assert!(state.legacy_event_to_api(&invalid).is_empty());
    }
    state.api_request_to_legacy(&json!({"req":"attach_session", "session_id":"s2", "id":3}));
    assert!(state.legacy_event_to_api(&peer).is_empty());
    assert!(!state.observed_turn_active);
}
