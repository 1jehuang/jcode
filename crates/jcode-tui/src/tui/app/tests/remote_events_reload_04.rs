#[path = "remote_events_reload_04/debug_frames.rs"]
mod debug_frames;
#[path = "remote_events_reload_04/guardrail_reroute.rs"]
mod guardrail_reroute;
#[path = "remote_events_reload_04/hosted_history.rs"]
mod hosted_history;

fn test_pending_remote_message(
    content: &str,
    is_system: bool,
    auto_retry: bool,
    retry_attempts: u8,
) -> PendingRemoteMessage {
    PendingRemoteMessage {
        jarvis_voice: false,
        content: content.to_string(),
        images: vec![],
        is_system,
        system_reminder: None,
        auto_retry,
        retry_attempts,
        retry_at: None,
    }
}

#[test]
fn test_remote_error_without_retry_recovers_pending_followups() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    app.rate_limit_pending_message = Some(test_pending_remote_message("retry me", false, false, 0));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.current_message_id = Some(10);
    app.interleave_message = Some("unsent interleave".to_string());
    app.pending_soft_interrupts = vec!["acked interleave".to_string()];
    app.pending_soft_interrupt_requests = vec![(88, "acked interleave".to_string())];
    app.queued_messages.push("queued later".to_string());

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 10,
            message: "provider failed hard".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.interleave_message.is_none());
    assert_eq!(
        app.queued_messages(),
        &["unsent interleave", "queued later"]
    );
    assert_eq!(app.pending_soft_interrupts, vec!["acked interleave"]);
    assert_eq!(
        app.pending_soft_interrupt_requests,
        vec![(88, "acked interleave".to_string())]
    );

    rt.block_on(remote::process_remote_followups(&mut app, &mut remote));

    assert!(app.pending_soft_interrupts.is_empty());
    assert!(app.pending_soft_interrupt_requests.is_empty());
    assert!(app.queued_messages().is_empty());
    assert!(app.is_processing);
    assert!(matches!(app.status, ProcessingStatus::Sending));

    let last = app
        .display_messages()
        .last()
        .expect("missing error message");
    assert_eq!(last.role, "user");
    assert_eq!(last.content, "queued later");
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "error" && m.content == "provider failed hard")
    );
}

#[test]
fn test_remote_error_with_retryable_pending_schedules_retry() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.rate_limit_pending_message = Some(test_pending_remote_message("retry me", true, true, 0));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 11,
            message: "provider failed hard".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    let pending = app
        .rate_limit_pending_message
        .as_ref()
        .expect("retryable continuation should remain pending");
    assert!(pending.auto_retry);
    assert_eq!(pending.retry_attempts, 1);
    assert!(pending.retry_at.is_some());
    assert!(app.rate_limit_reset.is_some());
    let retry_notice = app
        .display_messages()
        .iter()
        .find(|message| message.title.as_deref() == Some("Connection"))
        .expect("retry should surface a connection status message");
    assert_eq!(retry_notice.role, "system");
    assert!(retry_notice.content.contains("Connection lost - retrying"));
    assert!(
        retry_notice
            .content
            .contains(&format!("attempt 1/{}", App::AUTO_RETRY_MAX_ATTEMPTS))
    );
    assert!(retry_notice.content.contains("Remote request failed"));
}

#[test]
fn hosted_turn_uncertainty_does_not_replay_pending_input() {
    for message in [
        "hosted turn outcome unknown: could not verify original turn result: error sending request for url (https://example.org/sessions/private-id/turns/123/result): client",
        "hosted turn outcome unknown: turn stream interrupted: https://example.org/sessions/private-id",
        "hosted turn outcome unknown: turn stream ended without a result",
        "hosted turn outcome unknown: turn stream interrupted: tool outcome unknown: SDK callback timed out",
        "tool outcome unknown: SDK callback timed out after 120s. HTTP 429",
        "hosted turn outcome unknown: lost submission response",
        "turn failed (409 Conflict): session already has an active turn",
        "turn failed (409 Conflict): session already owned or unavailable",
        "turn failed (409 Conflict): invalid or unavailable handoff",
    ] {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("original", true, true, 0));
        let before = app.display_messages().len();
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 11,
                message: message.to_string(),
                retry_after_secs: Some(5),
            },
            &mut remote,
        );
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.rate_limit_reset.is_none());
        assert!(app.pending_fallback_offer.is_none());
        let messages = app.display_messages();
        let notices = &messages[before..];
        if message.contains("private-id") || message.ends_with("without a result") {
            assert_eq!(notices.len(), 1);
            let text = &notices[0].content;
            assert!(text.contains("Could not confirm"));
            assert!(text.contains("did not resend"));
            assert!(!text.contains("https://") && !text.contains("private-id"));
        } else {
            assert!(notices.iter().any(|m| m.content.contains(message)));
        }
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("Check the session"))
        );
    }
}

#[test]
fn hosted_terminal_failure_is_not_a_whole_turn_retry_or_poke_off() {
    for marker in [
        crate::network_retry::HOSTED_NO_REPLAY,
        crate::network_retry::HOSTED_RETRIES_EXHAUSTED,
    ] {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.auto_poke_incomplete_todos = true;
        app.auto_poke_default_on = true;
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("original", false, true, 0));
        app.handle_server_event(crate::protocol::ServerEvent::Error {
            id: 11,
            message: format!("turn failed (429 Too Many Requests): turn execution or persistence failed: {marker} connection reset"),
            retry_after_secs: Some(1),
        }, &mut remote);
        assert!(app.auto_poke_default_on && app.auto_poke_incomplete_todos);
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.rate_limit_reset.is_none());
        assert!(app.pending_fallback_offer.is_none());
        assert_eq!(app.input, "original");
    }
}

#[test]
fn committed_inference_cannot_start_payload_context_or_account_recovery() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for reason in [
        "413 Payload Too Large",
        "context_length_exceeded: prompt is too long",
        "429 Too Many Requests",
    ] {
        let mut app = create_test_app();
        let error = format!("{}: {reason}", crate::network_retry::INFERENCE_NO_REPLAY);
        assert!(!is_request_payload_too_large_error(&error));
        assert!(!is_context_limit_error(&error));
        assert!(!app.offer_fallback_after_error(&error));
        app.last_submitted_input = Some("original".into());
        app.queued_messages.push("user follow-up".into());
        app.handle_turn_error(error);
        assert_eq!(app.input, "original");
        assert_eq!(app.queued_messages, ["user follow-up"]);
        assert!(app.pending_provider_failover.is_none());
        assert!(app.pending_fallback_offer.is_none());
        assert!(app.rate_limit_reset.is_none());
    }
}

#[test]
fn hosted_stop_and_failed_vault_repair_restore_input_without_replay() {
    for message in [
        "turn failed (502 Bad Gateway): turn execution or persistence failed: hosted inference retries exhausted: connection reset by peer",
        "turn failed (409 Conflict): turn execution or persistence failed: turn explicitly cancelled",
        "The selected account is missing from the cloud vault. Check /login.",
        "No AI provider account is signed in on this machine.",
    ] {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("original", false, true, 0));
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 11,
                message: message.into(),
                retry_after_secs: None,
            },
            &mut remote,
        );
        assert_eq!(app.input, "original");
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.rate_limit_reset.is_none());
        assert!(app.pending_fallback_offer.is_none());
    }
}

#[test]
fn hosted_provider_rejections_restore_input_without_retrying_or_switching() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for (status, detail, hint) in [
        (
            "400 Bad Request",
            "The model provider rejected the input during content safety screening (HTTP 422). Review the message and included context against the provider's policy before sending again.",
            "safety screening",
        ),
        (
            "400 Bad Request",
            "The selected model is temporarily unavailable at the provider. Wait for service to recover or choose an available model with /model.",
            "temporarily unavailable",
        ),
        (
            "409 Conflict",
            "The model provider rejected your API key. Update the key for that provider with /login key or select a different login with /model.",
            "/login key",
        ),
        (
            "409 Conflict",
            "OpenRouter cannot reserve the maximum cost of this request with the available credits. Shorten the prompt, lower JCODE_OPENROUTER_MAX_TOKENS, or choose a lower-cost model with /model.",
            "maximum cost",
        ),
        (
            "409 Conflict",
            jcode_provider_core::transport::BEDROCK_CREDENTIALS_NOT_LOADED,
            "/login bedrock",
        ),
    ] {
        for retry_after_secs in [None, Some(1)] {
            let mut app = create_test_app();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.is_remote = true;
            app.is_processing = true;
            app.current_message_id = Some(22);
            app.auto_poke_incomplete_todos = true;
            app.remote_provider_name = Some("OpenAI".into());
            app.remote_provider_model = Some("gpt-5.5".into());
            app.remote_model_options = vec![
                openai_oauth_route("gpt-5.5"),
                claude_oauth_route("claude-sonnet-4"),
            ];
            app.rate_limit_pending_message =
                Some(test_pending_remote_message("original", false, true, 0));
            app.queued_messages = vec![
                crate::todo::build_auto_poke_message(1),
                "user follow-up".into(),
            ];
            let prefix = if retry_after_secs.is_some() {
                "Stream error: "
            } else {
                ""
            };
            app.handle_server_event(
                crate::protocol::ServerEvent::Error {
                    id: 22,
                    message: format!(
                        "{prefix}turn failed ({status}): turn execution or persistence failed: {detail}"
                    ),
                    retry_after_secs,
                },
                &mut remote,
            );
            assert!(!app.is_processing);
            assert!(app.rate_limit_reset.is_none(), "{detail}");
            assert!(app.rate_limit_pending_message.is_none());
            assert!(app.pending_fallback_offer.is_none());
            assert!(app.pending_fallback_resend.is_none());
            assert!(app.pending_provider_failover.is_none());
            assert!(app.pending_automatic_failover_route.is_none());
            assert_eq!(app.queued_messages(), &["user follow-up"]);
            assert_eq!(app.input, "original");
            assert!(
                app.display_messages()
                    .iter()
                    .any(|m| m.role == "error" && m.content.contains(hint)),
                "{hint}"
            );
        }
    }
}

#[test]
fn hosted_provider_rejections_do_not_match_quoted_status_or_timed_limits() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let cooldown = jcode_provider_core::recovery::HOSTED_ACCOUNT_COOLDOWN;
    for message in [
        &format!(
            "quoted: turn failed (409 Conflict): turn execution or persistence failed: {cooldown}"
        ),
        &format!("turn failed (502 Bad Gateway): turn execution or persistence failed: {cooldown}"),
        "turn failed (429 Too Many Requests): turn execution or persistence failed: rate limited",
        "turn failed (502 Bad Gateway): turn execution or persistence failed: quoted turn failed (400 Bad Request): turn execution or persistence failed: invalid",
        "turn failed (502 Bad Gateway): turn execution or persistence failed: The model provider returned HTTP 429. Check the provider's service status.",
        "turn failed (502 Bad Gateway): turn execution or persistence failed: The model provider returned HTTP 5030. Check the provider's service status.",
        "turn failed (502 Bad Gateway): turn execution or persistence failed: quoted The model provider returned HTTP 503. Check the provider's service status.",
        "turn failed (502 Bad Gateway): turn execution or persistence failed: The model provider returned HTTP 503. Check the provider's service status. More details",
        "turn failed (503 Service Unavailable): turn execution or persistence failed: The model provider returned HTTP 503. Check the provider's service status.",
        "turn failed (409 Conflict): not an execution failure",
    ] {
        let mut app = create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("original", false, true, 0));
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 11,
                message: message.into(),
                retry_after_secs: Some(2),
            },
            &mut remote,
        );
        assert!(app.rate_limit_reset.is_some(), "{message}");
        assert_eq!(
            app.rate_limit_pending_message
                .as_ref()
                .unwrap()
                .retry_attempts,
            1
        );
    }
}

#[test]
fn hosted_route_rejection_explains_receipt_and_never_replays_the_same_route() {
    for (status, detail, hint) in [
        (
            "409 Conflict",
            jcode_provider_core::recovery::HOSTED_ACCOUNT_COOLDOWN,
            "temporarily unavailable",
        ),
        (
            "409 Conflict",
            "None of the accounts enabled for automatic switching are available. Check /account for usage and reset times, or select an account with /model.",
            "automatic pool",
        ),
        (
            "409 Conflict",
            "selected serverless account is cooling down",
            "temporarily unavailable",
        ),
        (
            "429 Too Many Requests",
            "selected serverless account has exhausted its usage quota",
            "out of quota",
        ),
        (
            "502 Bad Gateway",
            r#"OpenAI API error 400 Bad Request: {"detail":"The model is not supported when using Codex with a ChatGPT account."}"#,
            "cannot use",
        ),
    ] {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("original", false, true, 0));
        app.auto_poke_incomplete_todos = true;
        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 11,
                message: format!(
                    "turn failed ({status}): turn execution or persistence failed: {detail}"
                ),
                retry_after_secs: None,
            },
            &mut remote,
        );
        assert!(app.rate_limit_pending_message.is_none());
        assert!(app.rate_limit_reset.is_none());
        assert!(!app.auto_poke_incomplete_todos);
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("received your message")
                    && m.content.contains(hint)
                    && m.content.contains("/model")),
            "{detail}"
        );
    }
}

fn start_hosted_retry_test(
    rt: &tokio::runtime::Runtime,
    system: bool,
) -> (App, crate::tui::backend::RemoteConnection) {
    let mut app = create_test_app();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    app.is_remote = true;
    app.remote_provider_name = Some("serverless".into());
    app.remote_provider_model = Some("gpt-5.5".into());
    app.remote_model_options = vec![
        openai_oauth_route("gpt-5.4"),
        claude_oauth_route("claude-sonnet-4"),
    ];
    app.auto_poke_incomplete_todos = true;
    app.auto_poke_default_on = true;
    if system {
        rt.block_on(remote::begin_remote_send(
            &mut app,
            &mut remote,
            String::new(),
            vec![],
            true,
            Some("continue".into()),
            true,
            0,
        ))
        .unwrap();
    } else {
        app.last_submitted_input = Some("original".into());
        rt.block_on(app.begin_remote_send(&mut remote, "original".into(), vec![], false))
            .unwrap();
    }
    app.queued_messages = vec![
        crate::todo::build_auto_poke_message(1),
        "my follow-up".into(),
    ];
    (app, remote)
}

#[test]
fn worker_provider_failure_does_not_restart_the_transport_budget() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for (code, retry_after_secs) in [(503, None), (500, Some(1)), (529, None), (599, Some(2))] {
        for system in [true, false] {
            let (mut app, mut remote) = start_hosted_retry_test(&rt, system);
            let detail = format!(
                "The model provider returned HTTP {code}. Check the provider's service status."
            );
            let prefix = if system { "Stream error: " } else { "" };
            app.handle_server_event(
                crate::protocol::ServerEvent::Error {
                    id: app.current_message_id.unwrap(),
                    message: format!("{prefix}turn failed (502 Bad Gateway): turn execution or persistence failed: {detail}"),
                    retry_after_secs,
                },
                &mut remote,
            );
            if app.rate_limit_reset.is_some() {
                app.rate_limit_reset = Some(Instant::now());
            }
            assert!(
                !rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut remote)),
                "resubmitted after {code}"
            );
            assert!(!app.is_processing && app.current_message_id.is_none());
            assert!(app.rate_limit_pending_message.is_none() && app.rate_limit_reset.is_none());
            assert_eq!(app.queued_messages(), &["my follow-up"]);
            assert!(app.auto_poke_default_on && app.auto_poke_incomplete_todos);
            assert!(app.pending_automatic_failover_route.is_none());
            assert!(app.pending_provider_failover.is_none());
            assert!(app.pending_fallback_resend.is_none());
            assert_eq!(app.input, if system { "" } else { "original" });
            // Only the typed draft retains the existing opt-in switch offer.
            assert_eq!(app.pending_fallback_offer.is_some(), !system);
            assert!(
                app.display_messages()
                    .iter()
                    .any(|m| m.role == "error" && m.content.contains(&detail))
            );
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|m| m.content.contains("Connection lost"))
            );
        }
    }
}

#[test]
fn hosted_account_refusals_stop_continuations_without_switching_or_losing_input() {
    use jcode_provider_core::recovery::{HOSTED_ACCOUNT_COOLDOWN, HOSTED_POOL_UNAVAILABLE};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for detail in [HOSTED_ACCOUNT_COOLDOWN, HOSTED_POOL_UNAVAILABLE] {
        for system in [false, true] {
            let (mut app, mut remote) = start_hosted_retry_test(&rt, system);
            app.handle_server_event(
                crate::protocol::ServerEvent::Error {
                    id: app.current_message_id.unwrap(),
                    message: format!("Stream error: turn failed (409 Conflict): turn execution or persistence failed: {detail}"),
                    // Even a stale timer must not re-arm a refused human turn.
                    retry_after_secs: (!system).then_some(1),
                },
                &mut remote,
            );
            assert!(!app.is_processing);
            assert_eq!(app.input, if system { "" } else { "original" });
            assert_eq!(app.queued_messages(), &["my follow-up"]);
            assert!(!app.auto_poke_incomplete_todos && !app.auto_poke_default_on);
            assert!(app.pending_automatic_failover_route.is_none());
            assert!(app.pending_fallback_offer.is_none());
            assert!(app.pending_provider_failover.is_none());
            assert!(app.rate_limit_pending_message.is_none());
            assert!(app.rate_limit_reset.is_none());
            assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut remote)));
        }
    }
}

fn gateway_byok_rate_limit_error(status: &str) -> String {
    format!(
        "turn failed ({status}): turn execution or persistence failed: Anthropic BYOK error (429 Too Many Requests): This request would exceed your account's rate limit. Please try again later."
    )
}

#[test]
fn test_gateway_byok_rate_limit_without_hint_pauses_and_restores_input() {
    for status in ["502 Bad Gateway", "429 Too Many Requests"] {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.is_remote = true;
        app.remote_model_options.clear();
        app.current_message_id = Some(11);
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.auto_poke_incomplete_todos = true;
        app.auto_poke_default_on = true;
        app.last_submitted_input = Some("please help".to_string());
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("please help", false, true, 0));

        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 11,
                message: gateway_byok_rate_limit_error(status),
                retry_after_secs: None,
            },
            &mut remote,
        );

        assert!(!app.is_processing, "{status}");
        assert!(app.rate_limit_pending_message.is_none(), "{status}");
        assert!(app.rate_limit_reset.is_none(), "{status}");
        assert!(!app.auto_poke_incomplete_todos, "{status}");
        assert!(!app.auto_poke_default_on, "{status}");
        assert_eq!(app.input, "please help", "{status}");
        assert!(app.pending_fallback_offer.is_none(), "{status}");
        assert!(
            app.display_messages().iter().any(|m| m
                .content
                .contains("gateway's upstream provider is rate limited")),
            "{status}"
        );
        assert!(
            !app.display_messages()
                .iter()
                .any(|m| m.content.contains("Connection lost")),
            "{status}"
        );
    }
}

#[test]
fn test_gateway_byok_rate_limit_with_retry_hint_keeps_timed_retry() {
    for status in ["502 Bad Gateway", "429 Too Many Requests"] {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.current_message_id = Some(11);
        app.is_processing = true;
        app.auto_poke_incomplete_todos = true;
        app.last_submitted_input = Some("please help".to_string());
        app.rate_limit_pending_message =
            Some(test_pending_remote_message("please help", false, true, 0));
        let before = Instant::now();

        app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 11,
                message: gateway_byok_rate_limit_error(status),
                retry_after_secs: Some(30),
            },
            &mut remote,
        );

        let pending = app
            .rate_limit_pending_message
            .as_ref()
            .expect("timed retry remains held");
        assert_eq!(pending.retry_attempts, 1, "{status}");
        assert!(
            app.rate_limit_reset.unwrap() >= before + Duration::from_secs(30),
            "{status}"
        );
        assert!(app.auto_poke_incomplete_todos, "{status}");
        assert!(app.input.is_empty(), "{status}");
        assert!(
            !app.display_messages()
                .iter()
                .any(|m| m.content.contains("Connection lost")),
            "{status}"
        );
    }
}

#[test]
fn test_remote_non_retryable_error_gets_short_auto_poke_retry() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.auto_poke_incomplete_todos = true;
    app.queued_messages
        .push("You have 1 incomplete todo. Keep working on them.".to_string());
    app.rate_limit_pending_message = Some(test_pending_remote_message(
        "You have 1 incomplete todo. Keep working on them.",
        true,
        true,
        0,
    ));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 12,
            message: "OpenAI API error 400 Bad Request: {\"error\":{\"message\":\"Invalid 'input[0].encrypted_content': string too long. Expected a string with maximum length 10485760, but got a string with length 11237432 instead.\",\"type\":\"invalid_request_error\",\"code\":\"string_above_max_length\"}}".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    assert!(app.auto_poke_incomplete_todos);
    let pending = app
        .rate_limit_pending_message
        .as_ref()
        .expect("deterministic error should get a short retry budget");
    assert_eq!(pending.retry_attempts, 1);
    assert!(app.rate_limit_reset.is_some());
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("attempt 1/2"))
    );

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 13,
            message: "OpenAI API error 400 Bad Request: {\"error\":{\"type\":\"invalid_request_error\",\"code\":\"string_above_max_length\"}}".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    assert!(app.auto_poke_incomplete_todos);
    let pending = app
        .rate_limit_pending_message
        .as_ref()
        .expect("second deterministic error should still get final retry");
    assert_eq!(pending.retry_attempts, 2);
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("attempt 2/2"))
    );
}

#[test]
fn test_remote_non_retryable_error_stops_auto_poke_after_short_retry_budget() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.auto_poke_incomplete_todos = true;
    app.queued_messages
        .push("You have 1 incomplete todo. Keep working on them.".to_string());
    app.rate_limit_pending_message = Some(test_pending_remote_message(
        "You have 1 incomplete todo. Keep working on them.",
        true,
        true,
        2,
    ));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 14,
            message: "OpenAI API error 400 Bad Request: {\"error\":{\"type\":\"invalid_request_error\",\"code\":\"string_above_max_length\"}}".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    assert!(!app.auto_poke_incomplete_todos);
    assert!(app.queued_messages().is_empty());
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.rate_limit_reset.is_none());
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("we stopped poking"))
    );
}

#[test]
fn test_remote_fatal_model_endpoint_error_fails_fast_without_retry_budget() {
    // Volcengine Ark coding-plan endpoint returning 404 UnsupportedModel can
    // never succeed on resend, so the recovery/reconnect continuation must NOT
    // burn the auto-retry budget on it (#387).
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.auto_poke_incomplete_todos = true;
    app.queued_messages
        .push("You have 1 incomplete todo. Keep working on them.".to_string());
    app.rate_limit_pending_message = Some(test_pending_remote_message("continue", true, true, 0));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 21,
            message: "OpenAI-compatible chat request failed\n  endpoint: https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions\n  model: volcengine:ark-code-latest\n  auth: ARK_API_KEY\n  status: 404 Not Found\n  response: {\"error\":{\"code\":\"UnsupportedModel\",\"message\":\"The requested model does not support the coding plan feature.\"}}".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    // No retry scheduled: pending cleared immediately, no backoff timer set.
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.rate_limit_reset.is_none());
    // Auto-poke is stopped, and an actionable hint is shown.
    assert!(!app.auto_poke_incomplete_todos);
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("Not retrying")),
        "expected a fail-fast model/endpoint hint, got: {:?}",
        app.display_messages()
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
    );
    // It must not have produced a "retrying (attempt N/M)" message.
    assert!(
        !app.display_messages()
            .iter()
            .any(|m| m.content.contains("attempt 1/"))
    );
}

#[test]
fn test_remote_connectivity_error_waits_for_network_with_bounded_retry_budget() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.auto_poke_incomplete_todos = true;
    app.queued_messages
        .push("You have 1 incomplete todo. Keep working on them.".to_string());
    app.rate_limit_pending_message = Some(test_pending_remote_message(
        "You have 1 incomplete todo. Keep working on them.",
        true,
        true,
        0,
    ));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 15,
            message: "Failed to send OpenAI-compatible chat request\n  endpoint: https://api.groq.com/openai/v1/chat/completions\n  model: llama-3.1-8b-instant\n  auth: GROQ_API_KEY\nHint: check network connectivity, DNS/TLS, and that the base URL includes the API version (usually /v1).: error sending request for url (https://api.groq.com/openai/v1/chat/completions): client error (Connect): dns error: failed to lookup address information: Name or service not known".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    assert!(app.auto_poke_incomplete_todos);
    assert!(!app.queued_messages().is_empty());
    let pending = app
        .rate_limit_pending_message
        .as_ref()
        .expect("provider failure should be held for bounded network recovery");
    assert_eq!(pending.retry_attempts, 1);
    assert!(app.rate_limit_reset.is_some());
    assert!(matches!(
        app.status,
        ProcessingStatus::WaitingForNetwork { .. }
    ));
    assert_eq!(
        app.status_detail.as_deref(),
        Some("offline; waiting for network before retry")
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("Network appears offline"))
    );
    assert!(
        !app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("attempt 1/2"))
    );
}

#[test]
fn test_remote_connectivity_error_without_auto_retry_still_waits_for_network() {
    // Regression: an auto-poke continuation that carries a visible message gets
    // auto_retry=false. A transient DNS failure must still hold the turn for
    // network recovery instead of permanently stopping auto-poke.
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.auto_poke_incomplete_todos = true;
    app.queued_messages
        .push("You have 1 incomplete todo. Keep working on them.".to_string());
    app.rate_limit_pending_message = Some(test_pending_remote_message(
        "Continue working on the task.",
        true,
        false,
        0,
    ));
    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;

    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 16,
            message: "Failed to send request to Anthropic API: error sending request for url (https://api.anthropic.com/v1/messages): client error (Connect): dns error: failed to lookup address information: Name or service not known".to_string(),
            retry_after_secs: None,
        },
        &mut remote,
    );

    // Auto-poke must stay enabled and queued work preserved.
    assert!(app.auto_poke_incomplete_todos);
    assert!(!app.queued_messages().is_empty());
    let pending = app
        .rate_limit_pending_message
        .as_ref()
        .expect("offline turn should be held for network recovery");
    // Promoted to auto_retry so the tick-based resume re-sends it, with the
    // provider failure consuming one attempt rather than looping forever.
    assert!(pending.auto_retry);
    assert_eq!(pending.retry_attempts, 1);
    assert!(app.rate_limit_reset.is_some());
    assert!(matches!(
        app.status,
        ProcessingStatus::WaitingForNetwork { .. }
    ));
    assert!(
        !app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("we stopped poking"))
    );
}

include!("remote_failover_routes.rs");

#[test]
fn test_schedule_pending_remote_retry_respects_retry_limit() {
    let mut app = create_test_app();
    app.rate_limit_pending_message = Some(test_pending_remote_message(
        "retry me",
        true,
        true,
        App::AUTO_RETRY_MAX_ATTEMPTS,
    ));

    assert!(!app.schedule_pending_remote_retry("⚠ failed."));
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.rate_limit_reset.is_none());
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "error" && m.content.contains("Auto-retry limit reached"))
    );
}

/// A provider guardrail refusal (e.g. Anthropic stop_reason "refusal") should
/// arm a one-keypress reroute offer to claude-opus-4-8, carrying the refused
/// payload so accepting the offer resends it on the stronger route.
#[test]
fn test_info_widget_data_includes_connection_type() {
    let mut app = create_test_app();
    app.connection_type = Some("https".to_string());
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(data.connection_type.as_deref(), Some("https"));
}

#[test]
fn test_remote_tui_state_prefers_cached_model_during_brief_connecting_phase() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_otter_123";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("remote cached model".to_string()),
    );
    session.model = Some("gpt-5.4".to_string());
    session.save().expect("save remote session");

    let app = App::new_for_remote(Some(session_id.to_string()));

    assert_eq!(crate::tui::TuiState::provider_model(&app), "gpt-5.4");
    assert_eq!(crate::tui::TuiState::provider_name(&app), "openai");
    assert_eq!(
        crate::tui::TuiState::session_display_name(&app).as_deref(),
        Some("otter")
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn test_remote_tui_state_falls_back_to_cached_model_after_startup_phase_clears() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_otter_124";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("remote cached model".to_string()),
    );
    session.model = Some("gpt-5.4".to_string());
    session.save().expect("save remote session");

    let mut app = App::new_for_remote(Some(session_id.to_string()));
    app.clear_remote_startup_phase();

    assert_eq!(crate::tui::TuiState::provider_model(&app), "gpt-5.4");
    assert_eq!(crate::tui::TuiState::provider_name(&app), "openai");

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

#[test]
fn test_new_for_remote_uses_startup_stub_without_loading_full_transcript() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let session_id = "session_otter_stub_125";
    let mut session = crate::session::Session::create_with_id(
        session_id.to_string(),
        None,
        Some("remote cached model".to_string()),
    );
    session.model = Some("gpt-5.4".to_string());
    session.append_stored_message(crate::session::StoredMessage {
        id: "msg-startup-stub".to_string(),
        role: crate::message::Role::User,
        content: vec![crate::message::ContentBlock::Text {
            text: "hello from persisted history".to_string(),
            cache_control: None,
        }]
        .into(),
        display_role: None,
        timestamp: None,
        tool_duration_ms: None,
        token_usage: None,
    });
    session.save().expect("save remote session");

    let app = App::new_for_remote(Some(session_id.to_string()));
    assert_eq!(app.session_id(), session_id);
    assert_eq!(app.display_messages().len(), 1);
    assert_eq!(
        app.display_messages()[0].content,
        "hello from persisted history"
    );
    // The remote client renders persisted history into `display_messages`,
    // then calls `strip_transcript_for_remote_client()` to release the backing
    // transcript (the server is the source of truth for the live transcript).
    // So the stripped `session.messages` is expected to be empty here.
    assert_eq!(app.session.messages.len(), 0);
    assert_eq!(app.remote_session_id.as_deref(), Some(session_id));
    assert_eq!(crate::tui::TuiState::provider_model(&app), "gpt-5.4");

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}

/// Run `f` with the shared env lock held and `JCODE_MODEL`/`JCODE_PROVIDER`
/// neutralized. Remote header tests assert on startup-phase labels, which are
/// only shown when no model hint is known; a sibling test that persisted a
/// config `default_model` (shared test home) or exported `JCODE_MODEL` would
/// otherwise leak a concrete model into the header.
fn with_neutral_remote_model_hints<T>(f: impl FnOnce() -> T) -> T {
    let _guard = crate::storage::lock_test_env();
    let prev_model = jcode_env::var_os("JCODE_MODEL");
    let prev_provider = jcode_env::var_os("JCODE_PROVIDER");
    // "unknown" is sanitized to no-hint and, unlike removing the var, also
    // suppresses the config default_model fallback.
    crate::env::set_var("JCODE_MODEL", "unknown");
    crate::env::remove_var("JCODE_PROVIDER");

    let result = f();

    if let Some(prev_model) = prev_model {
        crate::env::set_var("JCODE_MODEL", prev_model);
    } else {
        crate::env::remove_var("JCODE_MODEL");
    }
    if let Some(prev_provider) = prev_provider {
        crate::env::set_var("JCODE_PROVIDER", prev_provider);
    } else {
        crate::env::remove_var("JCODE_PROVIDER");
    }
    result
}

#[test]
fn test_remote_tui_state_shows_connected_after_startup_phase_clears_without_model() {
    with_neutral_remote_model_hints(|| {
        let mut app = App::new_for_remote(None);
        app.remote_session_id = Some("session_connected_123".to_string());
        app.clear_remote_startup_phase();

        assert_eq!(crate::tui::TuiState::provider_model(&app), "connected");
        assert_eq!(crate::tui::TuiState::provider_name(&app), "");
    });
}

#[test]
fn test_remote_tui_state_hides_brief_connecting_phase_without_cached_model() {
    let _guard = crate::storage::lock_test_env();
    let prev_model = jcode_env::var_os("JCODE_MODEL");
    let prev_provider = jcode_env::var_os("JCODE_PROVIDER");
    crate::env::set_var("JCODE_MODEL", "unknown");
    crate::env::remove_var("JCODE_PROVIDER");

    let app = App::new_for_remote(None);

    assert_eq!(
        crate::tui::TuiState::provider_model(&app),
        "connecting to server…"
    );
    assert_eq!(crate::tui::TuiState::provider_name(&app), "");

    if let Some(prev_model) = prev_model {
        crate::env::set_var("JCODE_MODEL", prev_model);
    } else {
        crate::env::remove_var("JCODE_MODEL");
    }
    if let Some(prev_provider) = prev_provider {
        crate::env::set_var("JCODE_PROVIDER", prev_provider);
    } else {
        crate::env::remove_var("JCODE_PROVIDER");
    }
}

#[test]
fn test_remote_tui_state_prefers_configured_model_during_brief_connecting_phase() {
    let _guard = crate::storage::lock_test_env();
    let prev_model = jcode_env::var_os("JCODE_MODEL");
    let prev_provider = jcode_env::var_os("JCODE_PROVIDER");
    crate::env::set_var("JCODE_MODEL", "gpt-5.4");
    crate::env::set_var("JCODE_PROVIDER", "openai");

    let app = App::new_for_remote(None);

    assert_eq!(crate::tui::TuiState::provider_model(&app), "gpt-5.4");
    assert_eq!(crate::tui::TuiState::provider_name(&app), "openai");

    if let Some(prev_model) = prev_model {
        crate::env::set_var("JCODE_MODEL", prev_model);
    } else {
        crate::env::remove_var("JCODE_MODEL");
    }
    if let Some(prev_provider) = prev_provider {
        crate::env::set_var("JCODE_PROVIDER", prev_provider);
    } else {
        crate::env::remove_var("JCODE_PROVIDER");
    }
}

#[test]
fn test_remote_tui_state_shows_starting_server_phase_in_header() {
    let mut app = App::new_for_remote(None);
    app.set_server_spawning();

    assert_eq!(
        crate::tui::TuiState::provider_model(&app),
        "starting server…"
    );
}

#[test]
fn test_remote_tui_state_shows_loading_session_phase_in_header() {
    with_neutral_remote_model_hints(|| {
        let mut app = App::new_for_remote(None);
        app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::LoadingSession);

        assert_eq!(
            crate::tui::TuiState::provider_model(&app),
            "loading session…"
        );
    });
}

#[test]
fn test_remote_tui_state_shows_startup_elapsed_in_header() {
    with_neutral_remote_model_hints(|| {
        let mut app = App::new_for_remote(None);
        app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::Connecting);
        app.remote_startup_phase_started =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(5));

        assert_eq!(
            crate::tui::TuiState::provider_model(&app),
            "connecting to server… 5s"
        );
    });
}

#[test]
fn test_remote_startup_phase_does_not_require_duplicate_status_notice() {
    with_neutral_remote_model_hints(|| {
        let mut app = App::new_for_remote(None);
        app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::Connecting);

        assert_eq!(
            crate::tui::TuiState::provider_model(&app),
            "connecting to server…"
        );
        assert_eq!(app.status_notice(), None);

        app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::LoadingSession);
        assert_eq!(
            crate::tui::TuiState::provider_model(&app),
            "loading session…"
        );
        assert_eq!(app.status_notice(), None);
    });
}

#[test]
fn test_remote_tui_state_shows_reconnecting_phase_in_header() {
    let mut app = App::new_for_remote(None);
    app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::Reconnecting { attempt: 3 });

    assert_eq!(
        crate::tui::TuiState::provider_model(&app),
        "reconnecting (3)…"
    );
}

#[test]
fn test_remote_header_keeps_known_model_during_brief_loading_session_phase() {
    // Routine bootstrap: the model is already known (session stub / config
    // hint), so a short LoadingSession phase must not flash "loading session…"
    // over it. That pre-settle churn is exactly what made spawns look unstable.
    let mut app = App::new_for_remote(None);
    app.session.model = Some("claude-fable-5".to_string());
    app.set_remote_startup_phase(crate::tui::app::RemoteStartupPhase::LoadingSession);

    assert_eq!(crate::tui::TuiState::provider_model(&app), "claude-fable-5");

    // A genuinely stuck load still surfaces the phase label after the grace
    // period so the user can tell something is wrong.
    app.remote_startup_phase_started =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(5));
    assert_eq!(
        crate::tui::TuiState::provider_model(&app),
        "loading session… 5s"
    );
}

#[test]
fn test_remote_effort_identity_falls_back_to_session_model_before_history() {
    // Before the server History payload lands, remote_provider_name/model are
    // None, but the session stub already knows the model. Effort cycling must
    // work off that hint instead of reporting "not available".
    let mut app = App::new_for_remote(None);
    app.session.model = Some("claude-fable-5".to_string());
    assert!(app.remote_provider_name.is_none());
    assert!(app.remote_provider_model.is_none());

    let (provider, model) = app.remote_effort_identity();
    assert_eq!(model.as_deref(), Some("claude-fable-5"));
    let efforts =
        crate::tui::app::inferred_reasoning_efforts(provider.as_deref(), model.as_deref());
    assert!(
        !efforts.is_empty(),
        "pre-History effort cycling must resolve levels from the model hint"
    );
    assert!(efforts.contains(&"xhigh"));

    // Server-reported values still win once they arrive.
    app.remote_provider_name = Some("openai".to_string());
    app.remote_provider_model = Some("gpt-5.3-codex".to_string());
    let (provider, model) = app.remote_effort_identity();
    assert_eq!(provider.as_deref(), Some("openai"));
    assert_eq!(model.as_deref(), Some("gpt-5.3-codex"));
}

#[test]
fn test_openai_compatible_login_preserves_profile_for_runtime_activation() {
    let mut app = create_test_app();

    app.start_login_provider(crate::provider_catalog::ZAI_LOGIN_PROVIDER);

    match app.pending_login {
        Some(crate::tui::app::PendingLogin::ApiKeyProfile {
            provider,
            openai_compatible_profile: Some(profile),
            ..
        }) => {
            assert_eq!(provider, "Z.AI");
            assert_eq!(profile.id, crate::provider_catalog::ZAI_PROFILE.id);
        }
        ref other => panic!("unexpected pending login state: {other:?}"),
    }
}

#[test]
fn test_tui_login_providers_have_real_tui_handlers() {
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = runtime.enter();
    let unsupported_needles = [
        "CLI-only",
        "only available from the CLI",
        "currently CLI-only",
    ];

    for provider in crate::provider_catalog::tui_login_providers() {
        let mut app = create_test_app();

        app.start_login_provider(provider);

        let rendered_messages = app
            .display_messages()
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for needle in unsupported_needles {
            assert!(
                !rendered_messages.contains(needle),
                "TUI-visible login provider `{}` emitted unsupported surface message `{}`: {}",
                provider.id,
                needle,
                rendered_messages
            );
        }
    }
}

#[test]
fn test_tui_grok_build_login_starts_managed_oauth_flow() {
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = runtime.enter();
    let mut app = create_test_app();

    app.start_login_provider(crate::provider_catalog::GROK_BUILD_LOGIN_PROVIDER);

    assert!(matches!(app.pending_login, Some(PendingLogin::GrokBuild)));
    let rendered = app
        .display_messages()
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Grok Build login: requesting xAI device code"));
    assert!(rendered.contains("Type /cancel to abort."));
    assert!(!rendered.contains("run `jcode login"));
}

#[test]
fn test_info_widget_remote_openai_uses_remote_provider_for_usage_and_context() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.4".to_string());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    app.update_context_limit_for_model("gpt-5.4", None);

    let data = crate::tui::TuiState::info_widget_data(&app);

    assert_eq!(data.provider_name.as_deref(), Some("OpenAI"));
    assert_eq!(data.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(data.context_limit, Some(1_000_000));
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::OpenAIOAuth
    );
    assert_eq!(
        data.usage_info.as_ref().map(|info| info.provider),
        Some(crate::tui::info_widget::UsageProvider::OpenAI)
    );
}

#[test]
fn test_remote_context_limit_survives_a_later_local_re_derivation() {
    // The server resolves the window for a model chosen server-side and sends
    // it on attach. The startup and model-switch paths then call
    // update_context_limit_for_model with None, which for a model absent from
    // the static catalog fell through to the client's inert provider and the
    // generic 200_000 default, overwriting a correct 1M value. Measured on
    // stealth/space-bunny-alpha@Stealth: the panel showed 200000 while the
    // route carried 1000000.
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("OpenRouter".to_string());
    app.remote_provider_model = Some("stealth/space-bunny-alpha@Stealth".to_string());

    app.update_context_limit_for_model("stealth/space-bunny-alpha@Stealth", Some(1_000_000));
    assert_eq!(
        app.context_limit, 1_000_000,
        "server window must be adopted"
    );

    // A later local re-derivation must not undo it.
    app.update_context_limit_for_model("stealth/space-bunny-alpha@Stealth", None);
    assert_eq!(
        app.context_limit, 1_000_000,
        "a None call must not downgrade the window the server already reported"
    );

    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(data.context_limit, Some(1_000_000));

    // The compaction budget has to move with it, or a 1M route keeps triggering
    // compaction about five times too early.
    let compaction = app.registry.compaction();
    if let Ok(manager) = compaction.try_read() {
        assert_eq!(manager.token_budget(), 1_000_000);
    }
}

#[test]
fn test_info_widget_remote_model_falls_back_to_model_provider_detection() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_model = Some("gpt-5.4".to_string());
    app.update_context_limit_for_model("gpt-5.4", None);

    let data = crate::tui::TuiState::info_widget_data(&app);

    assert_eq!(data.context_limit, Some(1_000_000));
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::Unknown
    );
    assert!(
        data.usage_info.is_none(),
        "provider/model detection alone must not guess subscription billing"
    );
}

#[test]
fn test_info_widget_remote_opencode_shows_cost_based_usage() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("opencode".to_string());
    app.remote_provider_model = Some("qwen3-coder".to_string());
    app.token_accounting.total_input_tokens = 12_000;
    app.token_accounting.total_output_tokens = 3_400;

    let data = crate::tui::TuiState::info_widget_data(&app);

    assert_eq!(data.provider_name.as_deref(), Some("opencode"));
    let usage = data.usage_info.as_ref().expect("opencode usage info");
    assert_eq!(
        usage.provider,
        crate::tui::info_widget::UsageProvider::CostBased
    );
    assert!(!usage.available, "tokens alone are not a price");
    assert_eq!(usage.input_tokens, 12_000);
    assert_eq!(usage.output_tokens, 3_400);
}

#[test]
fn test_info_widget_remote_anthropic_api_key_shows_cost_based_usage() {
    // Remote Anthropic sessions billed via API key (server resolves
    // ResolvedCredential::ApiKey) should display cost-based usage instead of
    // subscription bars, mirroring local behavior. OAuth subscription sessions
    // (server resolves ResolvedCredential::Oauth) keep the subscription usage
    // provider.
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("Claude".to_string());
    app.remote_provider_model = Some("claude-sonnet-4-20250514".to_string());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
    app.token_accounting.total_input_tokens = 12_000;
    app.token_accounting.total_output_tokens = 3_400;

    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::AnthropicApiKey
    );
    let usage = data
        .usage_info
        .as_ref()
        .expect("remote anthropic api-key usage info");
    assert_eq!(
        usage.provider,
        crate::tui::info_widget::UsageProvider::CostBased
    );
    assert_eq!(usage.input_tokens, 12_000);
    assert_eq!(usage.output_tokens, 3_400);

    // OAuth subscription keeps subscription bars; the server now reports the
    // resolved credential directly, so the widget reflects AnthropicOAuth.
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::AnthropicOAuth
    );
    assert_eq!(
        data.usage_info.as_ref().map(|info| info.provider),
        Some(crate::tui::info_widget::UsageProvider::Anthropic)
    );
}

#[test]
fn test_info_widget_remote_openai_billing_follows_resolved_credential() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.4".to_string());
    app.token_accounting.total_input_tokens = 12_000;
    app.token_accounting.total_output_tokens = 3_400;

    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::OpenAIApiKey
    );
    let usage = data.usage_info.as_ref().expect("OpenAI API cost info");
    assert_eq!(
        usage.provider,
        crate::tui::info_widget::UsageProvider::CostBased
    );
    assert_eq!(usage.input_tokens, 12_000);
    assert_eq!(usage.output_tokens, 3_400);

    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::OpenAIOAuth
    );
    assert_eq!(
        data.usage_info.as_ref().map(|usage| usage.provider),
        Some(crate::tui::info_widget::UsageProvider::OpenAI)
    );

    app.remote_resolved_credential = None;
    app.session.route_api_method = None;
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::Unknown
    );
    assert!(data.usage_info.is_none());
}

#[test]
fn test_info_widget_remote_openai_uses_explicit_route_when_credential_is_missing() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("OpenAI".to_string());
    app.remote_provider_model = Some("gpt-5.4".to_string());
    app.remote_resolved_credential = None;

    app.session.route_api_method = Some("openai-api-key".to_string());
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::OpenAIApiKey
    );
    assert_eq!(
        data.usage_info.as_ref().map(|usage| usage.provider),
        Some(crate::tui::info_widget::UsageProvider::CostBased)
    );

    app.session.route_api_method = Some("openai-oauth".to_string());
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::OpenAIOAuth
    );
    assert_eq!(
        data.usage_info.as_ref().map(|usage| usage.provider),
        Some(crate::tui::info_widget::UsageProvider::OpenAI)
    );
}

#[path = "remote_events_reload_04/direct_api_usage.rs"]
mod direct_api_usage;

#[test]
fn test_anthropic_api_cost_accounts_for_split_cache_tokens() {
    // Anthropic reports usage with *split* accounting: `input_tokens` already
    // excludes cache-read and cache-creation tokens. The cost figure must
    //   - bill fresh input at the input rate,
    //   - bill cache-read tokens at the (cheaper) cache-read rate WITHOUT also
    //     subtracting them from the fresh input (double subtraction), and
    //   - bill cache-creation (cache-write) tokens, which Anthropic charges at a
    //     premium over the input rate.
    let _guard = crate::storage::lock_test_env();
    let saved_runtime = jcode_env::var_os("JCODE_RUNTIME_PROVIDER");
    crate::env::set_var("JCODE_RUNTIME_PROVIDER", "claude-api");
    crate::auth::AuthStatus::invalidate_cache();

    // claude-sonnet-4-6 API pricing: input $3/Mtok, output $15/Mtok,
    // cache-read $0.30/Mtok. Cache-write (1h TTL) is billed at 2x input = $6/Mtok.
    let mut app = create_named_provider_test_app("anthropic", "claude-sonnet-4-6");
    crate::provider::anthropic::set_cache_ttl_1h(true);

    // A representative cold turn: most of the prompt is freshly written to cache,
    // a little is read back, and only a small uncached remainder is fresh input.
    app.streaming.streaming_input_tokens = 1_000; // uncached fresh input
    app.streaming.streaming_cache_read_tokens = Some(40_000); // served from cache
    app.streaming.streaming_cache_creation_tokens = Some(100_000); // written to cache (premium)
    app.streaming.streaming_output_tokens = 2_000;
    app.cost.remote_call.cache_write_ttls = Some(crate::message::CacheWriteTtls {
        five_minutes: 0,
        one_hour: 100_000,
    });
    app.update_cost_impl();

    // Expected:
    //   fresh input:    1_000  * $3   / 1e6 = $0.003
    //   output:         2_000  * $15  / 1e6 = $0.030
    //   cache read:    40_000  * $0.3 / 1e6 = $0.012
    //   cache write:  100_000  * $6   / 1e6 = $0.600
    //   total                                = $0.645
    let expected = 0.003 + 0.030 + 0.012 + 0.600;
    assert!(
        (app.cost.total_cost - expected).abs() < 1e-4,
        "anthropic split-accounting cost should be ~${expected:.4}, got ${:.4}",
        app.cost.total_cost
    );

    if let Some(value) = saved_runtime {
        crate::env::set_var("JCODE_RUNTIME_PROVIDER", value);
    } else {
        crate::env::remove_var("JCODE_RUNTIME_PROVIDER");
    }
    crate::auth::AuthStatus::invalidate_cache();
}

#[test]
fn test_remote_anthropic_api_key_accrues_cost_from_token_usage() {
    // The default interactive TUI is a remote client: it receives per-call
    // ServerEvent::TokenUsage but never runs the local finish_turn cost path.
    // Anthropic API-key sessions must still accrue a dollar cost from those
    // events (the server reports tokens, not cost), and OAuth subscription
    // sessions must stay at $0.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("Claude".to_string());
    app.remote_provider_model = Some("claude-sonnet-4-6".to_string());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
    crate::provider::anthropic::set_cache_ttl_1h(true);

    // One completed call with split-accounting cache telemetry.
    app.handle_server_event(
        crate::protocol::ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: Some(crate::message::CacheWriteTtls {
                five_minutes: 0,
                one_hour: 100_000,
            }),
            effective_budget: None,
            input: 1_000,
            output: 2_000,
            cache_read_input: Some(40_000),
            cache_creation_input: Some(100_000),
        },
        &mut remote,
    );

    // Same expected math as the local split-accounting test:
    //   input 1_000 * $3 + output 2_000 * $15 + read 40_000 * $0.3
    //   + write 100_000 * ($3 * 2x) = $0.645
    let expected = 0.003 + 0.030 + 0.012 + 0.600;
    assert!(
        (app.cost.total_cost - expected).abs() < 1e-4,
        "remote anthropic api-key cost should be ~${expected:.4}, got ${:.4}",
        app.cost.total_cost
    );
    assert_eq!(app.token_accounting.total_input_tokens, 1_000);
    assert_eq!(app.token_accounting.total_output_tokens, 2_000);

    // OAuth subscription sessions are not metered per token; cost stays $0.
    let mut oauth_app = create_test_app();
    oauth_app.is_remote = true;
    oauth_app.remote_provider_name = Some("Claude".to_string());
    oauth_app.remote_provider_model = Some("claude-sonnet-4-6".to_string());
    oauth_app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    oauth_app.handle_server_event(
        crate::protocol::ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
            input: 1_000,
            output: 2_000,
            cache_read_input: Some(40_000),
            cache_creation_input: Some(100_000),
        },
        &mut remote,
    );
    assert_eq!(oauth_app.cost.total_cost, 0.0);
    assert_eq!(oauth_app.token_accounting.total_input_tokens, 1_000);
}

#[test]
fn test_resumed_session_seeds_cost_from_history_token_totals() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("Claude".into());
    app.remote_provider_model = Some("claude-sonnet-4-6".into());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
    let mut totals = crate::protocol::TokenUsageTotals {
        cache_prompt_tokens: Some(141_000),
        messages_with_token_usage: 3,
        input_tokens: 1_000,
        output_tokens: 2_000,
        cache_reported_input_tokens: 1_000,
        cache_read_input_tokens: 40_000,
        cache_creation_input_tokens: 100_000,
        ..Default::default()
    };
    app.seed_cost_from_history_totals(&totals);
    assert!(app.cost.incomplete, "no repricing of legacy aggregates");
    totals.metered_cost_nanos = Some(153_000_000);
    for credential in [
        jcode_provider_core::ResolvedCredential::ApiKey,
        jcode_provider_core::ResolvedCredential::Oauth,
    ] {
        app.remote_resolved_credential = Some(credential);
        app.seed_cost_from_history_totals(&totals);
        assert_eq!(
            app.cost.total_cost, 0.153,
            "a route switch cannot rewrite the past"
        );
        assert!(!app.cost.incomplete);
    }
    totals.metered_cost_nanos = Some(0);
    app.seed_cost_from_history_totals(&totals);
    assert!(app.cost.priced && !app.cost.incomplete);
    assert_eq!(app.cost.total_cost, 0.0);
}

#[test]
fn test_remote_fast_mode_tier_bills_premium_rates_and_reprices_on_toggle() {
    // `/fast on` (priority tier) bills premium per-token rates on Opus 4.6
    // ($30/$150 vs $5/$25). The pricing memo key includes the tier so toggling
    // fast mode mid-session re-resolves prices instead of reusing stale ones.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_provider_name = Some("Claude".to_string());
    app.remote_provider_model = Some("claude-opus-4-6".to_string());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);

    // Each TokenUsage below simulates a separate provider request.
    // Standard tier first: 1k in / 1k out = $0.005 + $0.025 = $0.030.
    app.remote_service_tier = None;
    app.mark_stream_usage_call_boundary();
    app.handle_server_event(
        crate::protocol::ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
            input: 1_000,
            output: 1_000,
            cache_read_input: None,
            cache_creation_input: None,
        },
        &mut remote,
    );
    let standard_cost = app.cost.total_cost;
    assert!(
        (standard_cost - 0.030).abs() < 1e-4,
        "standard-tier cost should be ~$0.030, got ${standard_cost:.4}"
    );

    // Fast mode on: same usage now bills $0.030 + $0.150 = $0.180.
    app.remote_service_tier = Some("auto".to_string());
    app.mark_stream_usage_call_boundary();
    app.handle_server_event(
        crate::protocol::ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
            input: 1_000,
            output: 1_000,
            cache_read_input: None,
            cache_creation_input: None,
        },
        &mut remote,
    );
    let fast_call_cost = app.cost.total_cost - standard_cost;
    assert!(
        (fast_call_cost - 0.180).abs() < 1e-4,
        "fast-mode call cost should be ~$0.180, got ${fast_call_cost:.4}"
    );

    // Fast mode off again: pricing drops back to standard rates.
    app.remote_service_tier = None;
    app.mark_stream_usage_call_boundary();
    let before = app.cost.total_cost;
    app.handle_server_event(
        crate::protocol::ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
            input: 1_000,
            output: 1_000,
            cache_read_input: None,
            cache_creation_input: None,
        },
        &mut remote,
    );
    let off_call_cost = app.cost.total_cost - before;
    assert!(
        (off_call_cost - 0.030).abs() < 1e-4,
        "post-toggle standard cost should be ~$0.030, got ${off_call_cost:.4}"
    );
}

#[test]
fn test_info_widget_local_gemini_shows_oauth_auth_method() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::TempDir::new().expect("create temp dir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());

    let path = crate::auth::gemini::tokens_path().expect("gemini tokens path");
    crate::storage::write_json_secret(
        &path,
        &serde_json::json!({
            "access_token": "at-123",
            "refresh_token": "rt-456",
            "expires_at": 4102444800000i64,
            "email": "user@example.com"
        }),
    )
    .expect("write gemini tokens");
    crate::auth::AuthStatus::invalidate_cache();

    let app = create_gemini_test_app();
    let data = crate::tui::TuiState::info_widget_data(&app);

    assert_eq!(data.provider_name.as_deref(), Some("gemini"));
    assert_eq!(data.model.as_deref(), Some("gemini-2.5-pro"));
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::GeminiOAuth
    );
    assert!(data.usage_info.is_none());

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
    crate::auth::AuthStatus::invalidate_cache();
}

#[test]
fn test_debug_command_message_respects_queue_mode() {
    let mut app = create_test_app();

    // Test 1: When not processing, should submit directly
    let initial_session_messages = app.session.messages.len();
    app.is_processing = false;
    let result = app.handle_debug_command("message:hello");
    assert!(
        result.starts_with("OK: submitted message"),
        "Expected submitted, got: {}",
        result
    );
    // The message should be processed for display/session storage while local
    // provider messages are not retained in `app.messages`.
    assert!(app.pending_turn);
    assert_eq!(app.messages.len(), 0);
    assert_eq!(app.display_messages.len(), 1);
    assert_eq!(app.session.messages.len(), initial_session_messages + 1);
    let submitted_message = app
        .session
        .messages
        .last()
        .expect("submitted debug message should be stored");
    assert_eq!(submitted_message.role, crate::message::Role::User);
    assert_eq!(submitted_message.display_role, None);
    assert_eq!(submitted_message.content_preview(), "hello");

    // Reset for next test
    app.pending_turn = false;
    app.messages.clear();
    app.display_messages.clear();
    app.session.messages.clear();

    // Test 2: When processing with queue_mode=true, should queue
    app.is_processing = true;
    app.queue_mode = true;
    let result = app.handle_debug_command("message:queued_msg");
    assert!(
        result.contains("queued"),
        "Expected queued, got: {}",
        result
    );
    assert_eq!(app.queued_count(), 1);
    assert_eq!(app.queued_messages()[0], "queued_msg");

    // Test 3: When processing with queue_mode=false, should interleave
    app.queued_messages.clear();
    app.queue_mode = false;
    let result = app.handle_debug_command("message:interleave_msg");
    assert!(
        result.contains("interleave"),
        "Expected interleave, got: {}",
        result
    );
    assert_eq!(app.interleave_message.as_deref(), Some("interleave_msg"));
}

#[test]
fn test_debug_command_side_panel_latency_bench_reports_immediate_redraw() {
    // run_side_panel_latency_bench mutates process-global mermaid/markdown
    // state (diagram-mode override, ACTIVE_DIAGRAMS snapshot/restore), so
    // serialize with the other diagram-mutating tests.
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    let result = app.handle_debug_command(
        r#"side-panel-latency:{"iterations":8,"warmup_iterations":2,"include_samples":false}"#,
    );
    let value: serde_json::Value =
        serde_json::from_str(&result).expect("side-panel latency bench should return JSON");

    assert_eq!(value.get("ok").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        value["summary"]["scroll_only_count"].as_u64(),
        Some(0),
        "side-panel latency bench should observe immediate redraw events"
    );
    assert_eq!(
        value["summary"]["unchanged_scroll_count"].as_u64(),
        Some(0),
        "each injected event should change effective side-pane scroll"
    );
    // Wall-clock budgets measure the host scheduler too: observed at 16.2ms
    // against 16.0ms purely from machine load, while passing in isolation. The
    // behavioral assertions above are the real subject, so gate only the timing
    // (refs #592).
    let p95 = value["summary"]["latency_ms"]["p95"]
        .as_f64()
        .unwrap_or(0.0);
    assert_perf_budget(p95 < 16.0, || {
        format!("side-panel p95 should stay within a 60fps frame budget: {result}")
    });
}

#[test]
fn test_debug_command_mermaid_flicker_bench_returns_json() {
    let mut app = create_test_app();
    let result = app.handle_debug_command("mermaid:flicker-bench 8");
    let value: serde_json::Value =
        serde_json::from_str(&result).expect("flicker bench should return JSON");

    assert_eq!(value["steps"].as_u64(), Some(8));
    assert!(
        value
            .get("protocol_supported")
            .and_then(|v| v.as_bool())
            .is_some(),
        "expected protocol_supported bool in result: {}",
        result
    );
    assert!(
        value.get("deltas").is_some(),
        "expected delta counters: {}",
        result
    );
}

#[test]
fn test_remote_transcript_send_uses_remote_submission_path() {
    let mut app = create_test_app();
    app.is_remote = true;
    let rt = tokio::runtime::Runtime::new().expect("runtime");

    rt.block_on(async {
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        super::remote::apply_remote_transcript_event(
            &mut app,
            &mut remote,
            "dictated hello".to_string(),
            crate::protocol::TranscriptMode::Send,
        )
        .await
    })
    .expect("remote transcript send should succeed");

    let last = app
        .display_messages()
        .last()
        .expect("user message displayed");
    assert_eq!(last.role, "user");
    assert_eq!(last.content, "[transcription] dictated hello");
    assert!(
        app.is_processing,
        "remote send should enter processing state"
    );
    assert!(matches!(app.status, ProcessingStatus::Sending));
    assert!(
        app.current_message_id.is_some(),
        "remote request id should be assigned"
    );
    assert!(
        app.last_stream_activity.is_some(),
        "remote send should start stall timer from a real send"
    );
    assert!(
        !app.pending_turn,
        "remote transcript send must not use local pending_turn path"
    );
    assert!(
        app.input.is_empty(),
        "submitted transcript should clear input"
    );
    assert!(
        app.rate_limit_pending_message.is_some(),
        "remote send should populate retry state for the in-flight request"
    );
}

#[test]
fn test_remote_review_shows_processing_until_split_response() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.input = "/review".to_string();
    app.cursor_pos = app.input.len();

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
        .expect("/review should launch split request");

    assert!(
        app.is_processing,
        "review launch should show client processing state"
    );
    assert!(matches!(app.status, ProcessingStatus::Sending));
    assert!(app.current_message_id.is_none());
    assert_eq!(app.status_notice(), Some("Review launching".to_string()));
    assert!(app.pending_split_startup_message.is_some());
    assert_eq!(app.pending_split_label.as_deref(), Some("Review"));
    assert!(!app.pending_split_request);

    app.handle_server_event(
        crate::protocol::ServerEvent::SplitResponse {
            id: 1,
            new_session_id: "session_review_child".to_string(),
            new_session_name: "review_child".to_string(),
        },
        &mut remote,
    );

    assert!(
        !app.is_processing,
        "split response should clear transient launch state"
    );
    assert!(matches!(app.status, ProcessingStatus::Idle));
    assert!(app.processing_started.is_none());
    assert!(app.pending_split_startup_message.is_none());
    assert!(app.pending_split_label.is_none());
}

#[test]
fn test_remote_super_space_routes_next_prompt_to_new_session() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.input = "hello from split".to_string();
        app.cursor_pos = app.input.len();

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        rt.block_on(app.handle_remote_key(KeyCode::Char(' '), KeyModifiers::SUPER, &mut remote))
            .expect("Super+Space should arm routing");
        assert!(app.route_next_prompt_to_new_session);

        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.processing_started = Some(std::time::Instant::now());
        let active_started = app.processing_started;

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("armed prompt should launch split request immediately");

        assert!(!app.route_next_prompt_to_new_session);
        assert!(app.pending_split_prompt.is_some());
        assert_eq!(app.pending_split_label.as_deref(), Some("Prompt"));
        assert!(!app.pending_split_request);
        assert!(app.is_processing);
        assert!(matches!(app.status, ProcessingStatus::Streaming));
        assert_eq!(app.processing_started, active_started);
        assert!(app.current_message_id.is_none());

        app.handle_server_event(
            crate::protocol::ServerEvent::SplitResponse {
                id: 1,
                new_session_id: "session_prompt_child".to_string(),
                new_session_name: "prompt_child".to_string(),
            },
            &mut remote,
        );

        let restored = App::restore_input_for_reload("session_prompt_child")
            .expect("new prompt session should have startup submission saved");
        assert_eq!(restored.input, "hello from split");
        assert!(restored.submit_on_restore);
        assert!(restored.pending_images.is_empty());
        assert!(app.pending_split_prompt.is_none());
        assert!(app.pending_split_label.is_none());
    });
}

#[test]
fn test_remote_judge_shows_processing_until_split_response() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.input = "/judge".to_string();
    app.cursor_pos = app.input.len();

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
        .expect("/judge should launch split request");

    assert!(
        app.is_processing,
        "judge launch should show client processing state"
    );
    assert!(matches!(app.status, ProcessingStatus::Sending));
    assert!(app.current_message_id.is_none());
    assert_eq!(app.status_notice(), Some("Judge launching".to_string()));
    assert!(app.pending_split_startup_message.is_some());
    assert_eq!(app.pending_split_label.as_deref(), Some("Judge"));
    assert!(!app.pending_split_request);

    app.handle_server_event(
        crate::protocol::ServerEvent::SplitResponse {
            id: 1,
            new_session_id: "session_judge_child".to_string(),
            new_session_name: "judge_child".to_string(),
        },
        &mut remote,
    );

    assert!(
        !app.is_processing,
        "split response should clear transient launch state"
    );
    assert!(matches!(app.status, ProcessingStatus::Idle));
    assert!(app.processing_started.is_none());
    assert!(app.pending_split_startup_message.is_none());
    assert!(app.pending_split_label.is_none());
}

// ====================================================================

/// Mirror the part of the remote tick loop that reveals paced stream text and
/// replays a deferred `Done` (see `remote.rs`), so tests can settle a turn
/// without spinning the real event loop.
fn drain_paced_stream_and_replay_deferred_done(
    app: &mut crate::tui::app::App,
    remote: &mut crate::tui::backend::RemoteConnection,
) {
    for _ in 0..2000 {
        // The pacer reveals against wall-clock time, so a tight loop would spin
        // without ever releasing a frame.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let backlog_was_empty = app.stream_buffer.is_empty();
        let ops = app.stream_buffer.flush_smooth_frame();
        app.apply_stream_ops(ops);
        if backlog_was_empty
            && app.stream_buffer.is_empty()
            && let Some(id) = app.deferred_stream_done_id.take()
        {
            app.handle_server_event(crate::protocol::ServerEvent::Done { id }, remote);
            return;
        }
        if app.stream_buffer.is_empty() && app.deferred_stream_done_id.is_none() {
            return;
        }
    }
    panic!("paced stream backlog never drained");
}

#[test]
fn test_externally_started_turn_adopts_processing_state_and_settles_on_done() {
    // A swarm wake / background-task wake / scheduled task can start a turn in
    // this session without this client sending a message. The client must show
    // the turn as in-progress (spinner) and settle it when the terminal Done
    // arrives, instead of staying visually idle while text streams in.
    let mut app = create_test_app();
    app.is_remote = true;
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    assert!(!app.is_processing);
    assert!(app.current_message_id.is_none());

    app.handle_server_event(
        crate::protocol::ServerEvent::TextDelta {
            text: "Wake turn streaming text".to_string(),
        },
        &mut remote,
    );

    assert!(
        app.is_processing,
        "stream events while idle must adopt the externally started turn"
    );
    assert!(
        app.processing_started.is_some(),
        "adopted turn should start the elapsed/spinner clock"
    );
    assert!(
        matches!(app.status, ProcessingStatus::Streaming),
        "adopted turn should show streaming status, got {:?}",
        app.status
    );

    app.handle_server_event(
        crate::protocol::ServerEvent::MessageEnd { stop_reason: None },
        &mut remote,
    );
    app.handle_server_event(crate::protocol::ServerEvent::Done { id: 0 }, &mut remote);

    // Streaming text is revealed at a paced rate, so a `Done` that arrives with
    // a backlog is deliberately deferred (`deferred_stream_done_id`) and replayed
    // by the remote tick loop once the pacer drains. Drive that drain here rather
    // than asserting mid-flight: without it the turn correctly stays in
    // `Streaming`, and the assertion below would be testing the pacer rather than
    // turn adoption.
    drain_paced_stream_and_replay_deferred_done(&mut app, &mut remote);

    assert!(
        !app.is_processing,
        "terminal Done must settle the adopted turn"
    );
    assert!(matches!(app.status, ProcessingStatus::Idle));
    assert!(app.processing_started.is_none());
    assert!(
        app.display_messages
            .iter()
            .any(|message| message.role == "assistant"
                && message.content.contains("Wake turn streaming text")),
        "adopted turn's streamed text should commit to the transcript"
    );
}

#[test]
fn test_externally_started_tool_turn_shows_running_tool_status() {
    let mut app = create_test_app();
    app.is_remote = true;
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    app.handle_server_event(
        crate::protocol::ServerEvent::ToolStart {
            id: "tool_1".to_string(),
            name: "bash".to_string(),
        },
        &mut remote,
    );

    assert!(app.is_processing);
    assert!(
        matches!(&app.status, ProcessingStatus::RunningTool(name) if name == "bash"),
        "adopted tool turn should show the running tool, got {:?}",
        app.status
    );
}

#[test]
fn test_remote_fork_with_prompt_stages_split_prompt() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.input = "/fork explore plan b".to_string();
        app.cursor_pos = app.input.len();

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("/fork <prompt> should launch split request");

        assert!(app.pending_split_prompt.is_some());
        assert_eq!(app.pending_split_label.as_deref(), Some("Prompt"));
        assert!(!app.pending_split_request);

        app.handle_server_event(
            crate::protocol::ServerEvent::SplitResponse {
                id: 1,
                new_session_id: "session_fork_prompt_child".to_string(),
                new_session_name: "fork_prompt_child".to_string(),
            },
            &mut remote,
        );

        let restored = App::restore_input_for_reload("session_fork_prompt_child")
            .expect("forked session should stage the prompt");
        assert_eq!(restored.input, "explore plan b");
        assert!(restored.submit_on_restore);
        assert!(app.pending_split_prompt.is_none());
    });
}

#[test]
fn test_remote_btw_stages_question_in_forked_session() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.input = "/btw what are we doing?".to_string();
        app.cursor_pos = app.input.len();

        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("/btw should launch split request");

        assert!(app.pending_split_prompt.is_some());

        app.handle_server_event(
            crate::protocol::ServerEvent::SplitResponse {
                id: 1,
                new_session_id: "session_btw_child".to_string(),
                new_session_name: "btw_child".to_string(),
            },
            &mut remote,
        );

        let restored = App::restore_input_for_reload("session_btw_child")
            .expect("btw fork should stage the question");
        assert_eq!(restored.input, "what are we doing?");
        assert!(restored.submit_on_restore);
    });
}

#[test]
fn test_remote_fork_without_prompt_splits_immediately() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.input = "/fork".to_string();
    app.cursor_pos = app.input.len();

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
        .expect("/fork should send split request");

    assert!(app.pending_split_prompt.is_none());
    assert!(
        app.display_messages()
            .iter()
            .any(|msg| msg.content.contains("Forking session...")),
        "bare /fork should split immediately like /split"
    );
}

#[path = "credential_failure_tests.rs"]
mod credential_failure_tests;

/// An OAuth -> API-key route switch must update the auth badge immediately,
/// instead of keeping the previous route's server-resolved credential.
#[test]
fn test_remote_model_changed_updates_resolved_credential() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    app.is_remote = true;
    app.remote_provider_name = Some("Claude".to_string());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);

    app.handle_server_event(
        crate::protocol::ServerEvent::ModelChanged {
            context_window: None,
            id: 0,
            model: "claude-opus-5-5".to_string(),
            provider_name: Some("Claude".to_string()),
            error: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: Some(jcode_provider_core::ResolvedCredential::ApiKey),
            reasoning_effort: None,
        },
        &mut remote,
    );

    assert_eq!(
        app.remote_resolved_credential,
        Some(jcode_provider_core::ResolvedCredential::ApiKey)
    );
    let data = crate::tui::TuiState::info_widget_data(&app);
    assert_eq!(
        data.auth_method,
        crate::tui::info_widget::AuthMethod::AnthropicApiKey
    );
}

fn model_changed_event(
    error: Option<&str>,
    reasoning_effort: Option<&str>,
) -> crate::protocol::ServerEvent {
    crate::protocol::ServerEvent::ModelChanged {
        context_window: None,
        id: 0,
        model: "gpt-5.6-terra".to_string(),
        provider_name: Some("OpenAI".to_string()),
        error: error.map(str::to_string),
        provider_oauth_email: None,
        provider_oauth_account_label: None,
        resolved_credential: None,
        reasoning_effort: reasoning_effort.map(str::to_string),
    }
}

/// The panel's window and the compaction budget must not disagree. Every site that
/// assigns `context_limit` directly used to update the panel while skipping the
/// budget sync, so a correct panel could sit on a stale compaction trigger — about
/// five times too early on a 1M route.
#[test]
fn test_setting_context_limit_also_syncs_the_compaction_budget() {
    let mut app = create_test_app();

    app.set_context_limit_and_sync_budget(1_000_000);

    assert_eq!(
        app.context_limit, 1_000_000,
        "panel must show the new window"
    );
    let budget = app
        .registry
        .compaction()
        .try_read()
        .expect("compaction lock")
        .token_budget();
    assert_eq!(
        budget, 1_000_000,
        "compaction budget must follow the panel limit, or the session compacts early"
    );
}

/// The server re-sends ModelChanged on resume so the client learns the resolved
/// context window. Re-reporting the model the client already runs must adopt the
/// window without announcing a phantom "Switched to model" line.
#[test]
fn test_remote_model_changed_for_same_model_adopts_window_silently() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    app.is_remote = true;
    app.remote_provider_model = Some("gpt-5.6-terra".to_string());
    let before = app.display_messages().len();

    let crate::protocol::ServerEvent::ModelChanged {
        id,
        model,
        provider_name,
        error,
        resolved_credential,
        reasoning_effort,
        ..
    } = model_changed_event(None, None)
    else {
        unreachable!()
    };
    app.handle_server_event(
        crate::protocol::ServerEvent::ModelChanged {
            id,
            model,
            provider_name,
            context_window: Some(1_000_000),
            error,
            resolved_credential,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            reasoning_effort,
        },
        &mut remote,
    );

    assert_eq!(app.context_limit, 1_000_000);
    assert!(
        !app.display_messages()[before..]
            .iter()
            .any(|msg| msg.content.contains("Switched to model")),
        "a resume re-report of the same model must not announce a switch"
    );

    app.remote_provider_model = Some("other-model".to_string());
    app.handle_server_event(model_changed_event(None, None), &mut remote);
    assert!(
        app.display_messages()[before..]
            .iter()
            .any(|msg| msg.content.contains("Switched to model: gpt-5.6-terra")),
        "a real switch is still announced"
    );
}

/// Issue #1504: the effort chip must follow the effort the server reports for
/// the switched-to model: adopt a new level, clear on `None`, and leave the
/// running model's effort untouched when the switch fails.
#[test]
fn test_remote_model_changed_updates_reasoning_effort() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    app.is_remote = true;

    app.remote_reasoning_effort = Some("medium".to_string());
    app.handle_server_event(model_changed_event(None, Some("high")), &mut remote);
    assert_eq!(app.remote_reasoning_effort.as_deref(), Some("high"));

    app.handle_server_event(model_changed_event(None, None), &mut remote);
    assert!(
        app.remote_reasoning_effort.is_none(),
        "a switch to a model without effort must clear the chip"
    );

    app.remote_reasoning_effort = Some("low".to_string());
    app.handle_server_event(
        model_changed_event(Some("switch failed"), None),
        &mut remote,
    );
    assert_eq!(
        app.remote_reasoning_effort.as_deref(),
        Some("low"),
        "a failed switch keeps the running model's effort"
    );
}

#[test]
fn test_server_waiting_for_network_connection_phase_sets_status_and_exempts_stall_guard() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    let waiting_phase =
        crate::network_retry::waiting_for_network_connection_phase("listening via ip monitor");
    app.handle_server_event(
        crate::protocol::ServerEvent::ConnectionPhase {
            phase: waiting_phase,
        },
        &mut remote,
    );

    assert!(
        app.is_processing,
        "ConnectionPhase from a server-initiated turn should adopt processing state"
    );
    assert!(
        matches!(
            &app.status,
            ProcessingStatus::WaitingForNetwork { listener } if listener == "listening via ip monitor"
        ),
        "expected ProcessingStatus::WaitingForNetwork, got {:?}",
        app.status
    );

    // Simulate a long offline period exceeding the stream stall timeout.
    app.last_stream_activity = Some(
        Instant::now()
            .checked_sub(Duration::from_secs(3600))
            .unwrap_or_else(Instant::now),
    );
    rt.block_on(crate::tui::app::remote::detect_and_cancel_stall(
        &mut app,
        &mut remote,
    ));

    assert!(
        app.is_processing,
        "stall guard must NOT cancel a turn while WaitingForNetwork"
    );
    assert!(
        matches!(app.status, ProcessingStatus::WaitingForNetwork { .. }),
        "status must remain WaitingForNetwork after stall guard tick, got {:?}",
        app.status
    );
}

#[path = "remote_events_reload_04_additional_tests.rs"]
mod additional_test_remote_fast_status_tracks_history_tier_including_explicit_off;

#[test]
fn restored_failed_prompt_is_withdrawn_when_server_resumes_turn() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.is_remote = true;
    app.last_submitted_input = Some("fix the donut".to_string());
    app.restore_failed_input_to_box();
    assert_eq!(app.input, "fix the donut");

    app.handle_server_event(
        crate::protocol::ServerEvent::ToolStart {
            id: "t1".to_string(),
            name: "bash".to_string(),
        },
        &mut remote,
    );
    assert!(
        app.input.is_empty(),
        "resumed turn should withdraw restored prompt"
    );
    assert_eq!(app.last_submitted_input.as_deref(), Some("fix the donut"));
}

#[test]
fn edited_restored_prompt_is_kept_when_server_resumes_turn() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.is_remote = true;
    app.last_submitted_input = Some("fix the donut".to_string());
    app.restore_failed_input_to_box();
    app.input.push_str(" please");

    app.handle_server_event(
        crate::protocol::ServerEvent::ToolStart {
            id: "t1".to_string(),
            name: "bash".to_string(),
        },
        &mut remote,
    );
    assert_eq!(app.input, "fix the donut please");
}

#[test]
fn reload_notices_collapse_to_single_line() {
    let mut app = create_test_app();
    let before = app.display_messages().len();
    app.push_display_message(DisplayMessage::system(
        "✓ Reconnected successfully.".to_string(),
    ));
    app.push_display_message(DisplayMessage::system(
        "Reload complete - continuing. (3 turns, ~5k tokens)".to_string(),
    ));
    app.push_display_message(DisplayMessage::system(
        "[auto] Your session was interrupted by a server reload. Continue.".to_string(),
    ));
    let msgs = &app.display_messages()[before..];
    assert_eq!(msgs.len(), 1);
    assert!(
        msgs[0]
            .content
            .starts_with("[auto] Your session was interrupted")
    );
}
