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
