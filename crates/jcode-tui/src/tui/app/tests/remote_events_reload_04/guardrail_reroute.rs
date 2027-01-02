use super::*;
use jcode_core::provider_block::ProviderBlock;

#[test]
fn provider_block_is_identified_before_json_compaction_for_local_and_remote_errors() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let raw = r#"OpenAI API error 400 Bad Request: {"error":{"message":"Request rejected","code":"content_policy_violation"}}"#;
    for remote_mode in [false, true] {
        let mut app = create_test_app();
        app.is_remote = remote_mode;
        if remote_mode {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.mark_history_loaded();
            app.handle_server_event(
                crate::protocol::ServerEvent::Error {
                    id: 0,
                    message: raw.into(),
                    retry_after_secs: None,
                },
                &mut remote,
            );
        } else {
            app.handle_turn_error(raw);
        }
        let errors: Vec<_> = app
            .display_messages()
            .iter()
            .filter(|m| m.role == "error")
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(
            errors[0].title.as_deref(),
            Some(ProviderBlock::ContentPolicy.detail())
        );
        assert_eq!(errors[0].content, raw, "Copy keeps the original diagnostic");
    }
}

#[test]
fn provider_block_distinguishes_a_refusal_from_a_transient_empty_response() {
    use crate::protocol::ServerEvent;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.is_remote = true;
    app.remote_model_options = vec![
        openai_oauth_route("gpt-5.5"),
        claude_oauth_route("claude-opus-4-8"),
    ];
    let empty = "The model ended its turn without any visible output. This is usually a transient upstream failure rather than a content filter.";
    app.handle_server_event(
        ServerEvent::ProviderGuardrail {
            stop_reason: Some("end_turn".into()),
            message: empty.into(),
        },
        &mut remote,
    );
    let row = app.display_messages().last().unwrap();
    assert_eq!(row.content, empty);
    assert_eq!(row.title, None);
    assert!(app.turn_guardrail_stopped, "preserve the loop breaker");
    assert!(app.pending_fallback_offer.is_none());

    app.turn_guardrail_stopped = false;
    app.is_processing = true;
    app.current_message_id = Some(8);
    app.handle_server_event(
        ServerEvent::TextDelta {
            text: "First part".into(),
        },
        &mut remote,
    );
    app.handle_server_event(
        ServerEvent::ProviderGuardrail {
            stop_reason: Some("refusal".into()),
            message: "Declined".into(),
        },
        &mut remote,
    );
    assert!(app.turn_guardrail_stopped);
    app.handle_server_event(ServerEvent::Done { id: 8 }, &mut remote);
    let rows = app.display_messages();
    let index = rows
        .iter()
        .position(|m| m.title.as_deref() == Some(ProviderBlock::Refusal.detail()))
        .unwrap();
    assert_eq!(rows[index - 1].role, "assistant");
    assert_eq!(rows[index - 1].content, "First part");
    assert_eq!(rows.iter().filter(|m| m.content == "First part").count(), 1);
}

#[test]
fn provider_block_coalesces_a_typed_stop_and_its_terminal_error() {
    use crate::protocol::{ServerEvent, TurnStopReason};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for (reason, provider_stop_reason, diagnostic, block) in [
        (
            TurnStopReason::ProviderGuardrail,
            Some("refusal".into()),
            "private diagnostic",
            ProviderBlock::Refusal,
        ),
        (
            TurnStopReason::Failure,
            None,
            "invalid_request (cyber_policy): private diagnostic",
            ProviderBlock::CyberPolicy,
        ),
    ] {
        let mut app = create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();
        app.is_remote = true;
        app.is_processing = true;
        app.current_message_id = Some(9);
        app.handle_server_event(
            ServerEvent::TurnStopped {
                reason,
                provider_stop_reason,
                message: diagnostic.into(),
            },
            &mut remote,
        );
        assert!(app.is_processing);
        assert!(!app.turn_guardrail_stopped && app.pending_fallback_offer.is_none());
        app.handle_server_event(
            ServerEvent::Error {
                id: 9,
                message: diagnostic.into(),
                retry_after_secs: None,
            },
            &mut remote,
        );
        assert!(!app.is_processing);
        let mut rows = app
            .display_messages()
            .iter()
            .filter(|m| m.content.contains("private diagnostic"));
        assert_eq!(rows.next().unwrap().title.as_deref(), Some(block.detail()));
        assert!(rows.next().is_none());
    }
}

#[test]
fn terminal_cyber_policy_error_never_starts_a_client_retry_or_route_switch() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for (auto_poke, auto_retry, retry_after_secs) in [
        (true, true, Some(1)),
        (true, true, None),
        (false, false, None),
    ] {
        let mut app = create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.is_remote = true;
        app.is_processing = true;
        app.current_message_id = Some(22);
        app.auto_poke_incomplete_todos = auto_poke;
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_provider_model = Some("gpt-5.5".into());
        app.remote_model_options = vec![
            openai_oauth_route("gpt-5.5"),
            claude_oauth_route("claude-sonnet-4"),
        ];
        app.rate_limit_pending_message = Some(test_pending_remote_message(
            "finish the tests",
            false,
            auto_retry,
            0,
        ));
        app.queued_messages = vec![
            crate::todo::build_auto_poke_message(1),
            "user follow-up".into(),
        ];

        let message = "invalid_request (cyber_policy): rejected";
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 22,
                message: message.into(),
                retry_after_secs,
            },
            &mut remote,
        );

        assert!(!app.is_processing);
        assert!(app.rate_limit_reset.is_none());
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.pending_fallback_offer.is_none());
        assert!(app.pending_fallback_resend.is_none());
        assert_eq!(app.queued_messages(), &["user follow-up"]);
        assert_eq!(app.input, "finish the tests");
        assert_eq!(app.auto_poke_incomplete_todos, auto_poke);
        assert!(app.display_messages().iter().any(|row| row.role == "error"
            && row.content == message
            && row.title.as_deref() == Some(ProviderBlock::CyberPolicy.detail())));
    }
}

#[test]
fn test_provider_guardrail_event_offers_opus_reroute_with_resend_payload() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.5".to_string());
    app.remote_model_options = vec![
        openai_oauth_route("gpt-5.5"),
        claude_oauth_route("claude-sonnet-4"),
        claude_oauth_route("claude-opus-4-8"),
    ];
    app.rate_limit_pending_message =
        Some(test_pending_remote_message("please help", false, false, 0));
    app.last_submitted_input = Some("please help".to_string());

    app.handle_server_event(
        crate::protocol::ServerEvent::ProviderGuardrail {
            stop_reason: Some("refusal".to_string()),
            message: "Provider guardrail stopped the response (stop_reason: refusal). The model declined to answer this request.".to_string(),
        },
        &mut remote,
    );

    let offer = app
        .pending_fallback_offer
        .as_ref()
        .expect("guardrail event should arm a reroute offer");
    assert_eq!(offer.selection.model, "claude-opus-4-8");
    assert_eq!(offer.selection.provider_label, "Anthropic");
    let resend = offer
        .remote_resend
        .as_ref()
        .expect("offer should capture the refused payload for resend");
    assert_eq!(resend.content, "please help");
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("Reroute available")),
        "reroute offer message should be shown"
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("[guardrail]")),
        "guardrail notice itself should still be shown"
    );
}

/// The reroute offer must prefer native Anthropic auth over aggregator routes
/// that also expose claude-opus-4-8.
#[test]
fn test_guardrail_reroute_prefers_native_anthropic_route() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.5".to_string());
    app.remote_model_options = vec![
        openai_oauth_route("gpt-5.5"),
        crate::provider::ModelRoute {
            model: "claude-opus-4-8".to_string(),
            provider: "OpenRouter".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        },
        claude_oauth_route("claude-opus-4-8"),
    ];

    app.handle_server_event(
        crate::protocol::ServerEvent::ProviderGuardrail {
            stop_reason: Some("refusal".to_string()),
            message: "refused".to_string(),
        },
        &mut remote,
    );

    let offer = app
        .pending_fallback_offer
        .as_ref()
        .expect("guardrail event should arm a reroute offer");
    assert_eq!(offer.selection.provider_label, "Anthropic");
    assert_eq!(offer.selection.api_method, "claude-oauth");
}

/// No reroute offer when the session is already on claude-opus-4-8: there is
/// nothing stronger to hop to, so only the guardrail notice should appear.
#[test]
fn test_guardrail_reroute_not_offered_when_already_on_opus() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.remote_provider_name = Some("Anthropic".to_string());
    app.remote_provider_model = Some("claude-opus-4-8".to_string());
    app.remote_model_options = vec![
        claude_oauth_route("claude-opus-4-8"),
        claude_oauth_route("claude-sonnet-4"),
    ];

    app.handle_server_event(
        crate::protocol::ServerEvent::ProviderGuardrail {
            stop_reason: Some("refusal".to_string()),
            message: "refused".to_string(),
        },
        &mut remote,
    );

    assert!(
        app.pending_fallback_offer.is_none(),
        "no reroute offer when already on the reroute target"
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("[guardrail]")),
        "guardrail notice should still be shown"
    );
}

/// No reroute offer when no claude-opus-4-8 route exists in the catalog.
#[test]
fn test_guardrail_reroute_not_offered_without_opus_route() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.5".to_string());
    app.remote_model_options = vec![openai_oauth_route("gpt-5.5"), openai_oauth_route("gpt-5.4")];

    app.handle_server_event(
        crate::protocol::ServerEvent::ProviderGuardrail {
            stop_reason: Some("refusal".to_string()),
            message: "refused".to_string(),
        },
        &mut remote,
    );

    assert!(app.pending_fallback_offer.is_none());
}
