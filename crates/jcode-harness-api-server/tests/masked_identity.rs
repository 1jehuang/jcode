use jcode_harness_api::ApiEvent;
use jcode_harness_api_server::translate::{BridgeState, Outbound};
use serde_json::{Value, json};

fn state_with_identity(snapshot: Value) -> BridgeState {
    let mut state = BridgeState::default();
    state.session_id = Some("s1".into());
    let request = state.api_request_to_legacy(&json!({
        "req": "get_runtime_info", "id": 1, "session_id": "s1"
    }));
    let [Outbound::Legacy(request)] = &request[..] else {
        panic!("cold runtime info must request a catalog")
    };
    let mut history = snapshot;
    history["type"] = json!("history");
    history["id"] = request["id"].clone();
    state.legacy_event_to_api(&history);
    state
}

fn runtime(state: &mut BridgeState) -> ApiEvent {
    let mut replies = state.api_request_to_legacy(&json!({
        "req": "get_runtime_info", "id": 2, "session_id": "s1"
    }));
    match replies.remove(0) {
        Outbound::Reply(frame) => frame.event,
        other => panic!("expected cached runtime identity, got {other:?}"),
    }
}

#[test]
fn masked_email_tracks_effective_provider_account_in_runtime_and_model_info() {
    let mut state = state_with_identity(json!({
        "provider_name":"anthropic", "resolved_credential":"oauth",
        "provider_oauth_masked_email":"j***1@example.com",
        "provider_oauth_email":"jeremy1@example.com",
        "provider_oauth_account_label":"otter"
    }));
    assert!(matches!(runtime(&mut state), ApiEvent::RuntimeInfo {
        account_masked_email: Some(email), ..
    } if email == "j***1@example.com"));
    let frames = state.legacy_event_to_api(&json!({
        "type":"model_changed", "id":99, "model":"next",
        "provider_oauth_masked_email":"w***k@example.com", "resolved_credential":"oauth"
    }));
    assert!(matches!(&frames[0].event, ApiEvent::ModelInfo {
        account_masked_email: Some(email), ..
    } if email == "w***k@example.com"));
    assert!(matches!(runtime(&mut state), ApiEvent::RuntimeInfo {
        account_masked_email: Some(email), ..
    } if email == "w***k@example.com"));
}

#[test]
fn masked_email_clears_without_guessing_from_raw_email_or_account_label() {
    for snapshot in [
        json!({"provider_oauth_masked_email":null}),
        json!({"provider_oauth_email":"raw@example.com", "provider_oauth_account_label":"raw@example.com"}),
        json!({"provider_oauth_masked_email":"raw@example.com"}),
        json!({"provider_oauth_masked_email":"j***1@example.com", "resolved_credential":"api_key"}),
    ] {
        let mut state = state_with_identity(json!({
            "provider_oauth_masked_email":"j***1@example.com", "resolved_credential":"oauth"
        }));
        let mut changed = snapshot;
        changed["type"] = json!("model_changed");
        changed["id"] = json!(99);
        changed["model"] = json!("next");
        let frames = state.legacy_event_to_api(&changed);
        assert!(matches!(
            &frames[0].event,
            ApiEvent::ModelInfo {
                account_masked_email: None,
                ..
            }
        ));
        assert!(matches!(
            runtime(&mut state),
            ApiEvent::RuntimeInfo {
                account_masked_email: None,
                ..
            }
        ));
    }
}

#[test]
fn old_harness_packets_default_masked_identity_to_unknown() {
    let mut state = state_with_identity(json!({}));
    let frames = state.legacy_event_to_api(&json!({
        "type":"model_changed", "id":99, "model":"next"
    }));
    for event in [runtime(&mut state), frames[0].event.clone()] {
        let mut wire = serde_json::to_value(event).unwrap();
        wire.as_object_mut().unwrap().remove("account_masked_email");
        let decoded: ApiEvent = serde_json::from_value(wire).unwrap();
        assert!(matches!(
            decoded,
            ApiEvent::RuntimeInfo {
                account_masked_email: None,
                ..
            } | ApiEvent::ModelInfo {
                account_masked_email: None,
                ..
            }
        ));
    }
}
