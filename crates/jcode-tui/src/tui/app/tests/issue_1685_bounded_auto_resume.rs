// Issue #1685: rate-limit and provider connection auto-resumes must be
// bounded per turn, then pause with the draft restored.

fn issue_1685_user_turn(
    content: &str,
    auto_retry: bool,
    retry_attempts: u8,
) -> PendingRemoteMessage {
    PendingRemoteMessage {
        jarvis_voice: false,
        content: content.to_string(),
        images: vec![],
        is_system: false,
        system_reminder: None,
        auto_retry,
        retry_attempts,
        retry_at: None,
    }
}

fn issue_1685_error(
    id: u64,
    message: &str,
    retry_after_secs: Option<u64>,
) -> crate::protocol::ServerEvent {
    crate::protocol::ServerEvent::Error {
        id,
        message: message.to_string(),
        retry_after_secs,
    }
}

#[test]
fn issue_1685_openference_json_rate_limit_uses_retry_after_seconds_not_max_rpm() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.rate_limit_pending_message = Some(issue_1685_user_turn("continue the adapter", false, 0));
    app.is_processing = true;
    app.current_message_id = Some(41);

    app.handle_server_event(
        issue_1685_error(
            41,
            "OpenAI-compatible chat request failed\n  status: 429 Too Many Requests\n  response: {\"error\":\"Rate limit exceeded. Too many requests per minute.\",\"type\":\"rate_limit_error\",\"code\":\"rate_limit_exceeded\",\"retry_after_seconds\":2,\"max_rpm\":25}",
            None,
        ),
        &mut remote,
    );

    assert!(!app.is_processing);
    let held = app.rate_limit_pending_message.as_ref().expect("turn held");
    assert_eq!(held.retry_attempts, 1);
    let wait = app
        .rate_limit_reset
        .expect("retry scheduled")
        .saturating_duration_since(std::time::Instant::now());
    assert!(wait <= std::time::Duration::from_secs(2), "{wait:?}");
    assert!(wait > std::time::Duration::from_secs(1), "{wait:?}");
    let notice = app
        .display_messages()
        .last()
        .expect("account router 429 notice");
    assert_eq!(notice.title.as_deref(), Some("Account router"));
    assert!(
        notice.content.contains("\"max_rpm\":25"),
        "429 notice should preserve full response body: {}",
        notice.content
    );
}

#[test]
fn compact_provider_failure_preserves_full_429_response() {
    let long_429 = format!(
        "OpenAI-compatible chat request failed\n  endpoint: https://openrouter.ai/api/v1/chat/completions\n  model: anthropic/claude-sonnet-4.6\n  auth: OPENROUTER_API_KEY\n  status: 429 Too Many Requests\n  headers: retry-after: 30, x-ratelimit-remaining: 0\n  response: {{\"error\":{{\"code\":429,\"message\":\"Provider returned error\",\"metadata\":{{\"provider_name\":\"Anthropic\",\"raw\":\"{}\"}}}}}}",
        "detailed-upstream-reason-".repeat(12)
    );
    assert!(long_429.len() > 400);
    let shown = App::compact_provider_failure(&long_429);
    assert_eq!(shown, long_429);
}

#[test]
fn issue_1685_stale_rate_limit_stops_after_bounded_resumes() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.auto_poke_incomplete_todos = true;
    app.rate_limit_pending_message = Some(issue_1685_user_turn("continue the adapter", false, 0));
    let error = "429 Too Many Requests: rate limit exceeded, retry after 30 seconds";

    for attempt in 1..=app.effective_auto_retry_max_attempts() {
        app.last_submitted_input = Some("continue the adapter".to_string());
        app.is_processing = true;
        app.handle_server_event(
            issue_1685_error(u64::from(attempt), error, None),
            &mut remote,
        );
        let pending = app
            .rate_limit_pending_message
            .as_ref()
            .expect("held within budget");
        assert_eq!(pending.retry_attempts, attempt);
        assert!(app.rate_limit_reset.is_some());
    }

    app.is_processing = true;
    app.handle_server_event(issue_1685_error(99, error, None), &mut remote);
    assert!(
        app.rate_limit_pending_message.is_none(),
        "no further automatic resend"
    );
    assert!(app.rate_limit_reset.is_none());
    assert!(
        !app.auto_poke_incomplete_todos,
        "auto-poke must not restart the loop"
    );
    assert_eq!(app.input, "continue the adapter");
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.content.contains("Rate-limit retry limit reached"))
    );
}

#[test]
fn issue_1685_provider_dns_failure_has_bounded_resumes() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.auto_poke_incomplete_todos = true;
    app.auto_poke_default_on = true;
    app.rate_limit_pending_message = Some(issue_1685_user_turn("continue the adapter", false, 0));
    let error = "Failed to send OpenAI-compatible chat request: client error (Connect): dns error: failed to lookup address information: nodename nor servname provided, or not known";

    for attempt in 1..=app.effective_auto_retry_max_attempts() {
        app.last_submitted_input = Some("continue the adapter".to_string());
        app.is_processing = true;
        app.handle_server_event(
            issue_1685_error(u64::from(attempt), error, None),
            &mut remote,
        );
        let pending = app
            .rate_limit_pending_message
            .as_ref()
            .expect("held within budget");
        assert_eq!(pending.retry_attempts, attempt);
        assert!(matches!(
            app.status,
            ProcessingStatus::WaitingForNetwork { .. }
        ));
        let wait = app
            .rate_limit_reset
            .unwrap()
            .saturating_duration_since(std::time::Instant::now());
        assert!(wait <= std::time::Duration::from_secs(5 * u64::from(attempt)));
    }

    app.is_processing = true;
    app.handle_server_event(issue_1685_error(99, error, None), &mut remote);
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.rate_limit_reset.is_none());
    assert!(!app.auto_poke_incomplete_todos);
    assert!(!app.auto_poke_default_on);
    assert_eq!(app.input, "continue the adapter");
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.content.contains("Connection retry limit reached"))
    );
}

/// A Wi-Fi roam breaks the HTTP/2 stream with no timeout or reset wording.
/// The turn must be held for an automatic network retry, not ended with an
/// offer to switch models (every model shares the same broken network).
#[test]
fn wifi_roam_http2_stream_error_waits_for_network_instead_of_offering_model_switch() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.rate_limit_pending_message = Some(issue_1685_user_turn("keep going", false, 0));
    app.last_submitted_input = Some("keep going".to_string());
    app.is_processing = true;

    app.handle_server_event(
        issue_1685_error(
            7,
            "Network unstable: 6 attempts over 31s all failed at the transport level: Failed to send request to Anthropic API: error sending request for url (https://api.anthropic.com/v1/messages?beta=true): client error (SendRequest): http2 error: stream error received: unspecific protocol error detected",
            None,
        ),
        &mut remote,
    );

    assert!(matches!(
        app.status,
        ProcessingStatus::WaitingForNetwork { .. }
    ));
    let pending = app.rate_limit_pending_message.as_ref().expect("turn held");
    assert_eq!(pending.retry_attempts, 1);
    assert!(pending.auto_retry);
    assert!(app.pending_fallback_offer.is_none());
}

#[test]
fn issue_1685_offline_probes_do_not_consume_retry_budget() {
    let mut app = create_test_app();
    app.rate_limit_pending_message = Some(issue_1685_user_turn("continue", true, 2));
    for _ in 0..10 {
        assert!(app.schedule_pending_remote_network_wait("network probe still failing"));
    }
    assert_eq!(
        app.rate_limit_pending_message
            .as_ref()
            .unwrap()
            .retry_attempts,
        2
    );
}

#[test]
fn accepted_stream_timeouts_do_not_restart_provider_retry_budget() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for error in [
        "Stream read timeout: no data received for 180 seconds",
        "Failed after 3 retries: WebSocket stream timed out waiting for next websocket activity (1s; response_id=resp_test elapsed_ms=181701 since_last_activity_ms=180043)",
        "timed out waiting for next websocket activity on persistent WS (180s)",
    ] {
        for auto_retry in [false, true] {
            let mut app = create_test_app();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.auto_poke_incomplete_todos = true;
            app.auto_poke_default_on = true;
            app.last_submitted_input = Some("keep going".to_string());
            app.rate_limit_pending_message =
                Some(issue_1685_user_turn("keep going", auto_retry, 0));
            app.is_processing = true;

            app.handle_server_event(issue_1685_error(42, error, None), &mut remote);

            assert!(!app.is_processing, "{error}");
            assert!(app.rate_limit_pending_message.is_none(), "{error}");
            assert!(app.rate_limit_reset.is_none(), "{error}");
            assert!(!app.auto_poke_incomplete_todos, "{error}");
            assert!(!app.auto_poke_default_on, "{error}");
            assert_eq!(app.input, "keep going", "{error}");
            assert!(
                app.display_messages()
                    .iter()
                    .any(|message| { message.content.contains("provider stream stalled") }),
                "{error}"
            );
        }
    }
}

#[test]
fn issue_1685_huge_server_retry_hint_is_clamped() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.rate_limit_pending_message = Some(issue_1685_user_turn("continue", false, 0));
    app.handle_server_event(
        issue_1685_error(7, "rate limited", Some(u64::MAX)),
        &mut remote,
    );
    let wait = app
        .rate_limit_reset
        .expect("retry scheduled")
        .saturating_duration_since(std::time::Instant::now());
    assert!(wait <= std::time::Duration::from_secs(24 * 60 * 60));
    assert_eq!(
        app.rate_limit_pending_message
            .as_ref()
            .unwrap()
            .retry_attempts,
        1
    );
}
