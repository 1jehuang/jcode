// Held retries must remain dispatchable across reconnect and local send failures.
#[test]
fn recovery_log_snapshot_correlates_state_without_payloads() {
    let mut app = create_test_app();
    app.remote_session_id = Some("remote-diagnostic-session".into());
    app.current_message_id = Some(42);
    app.input = "private draft never log".into();
    app.queued_messages.push("private queued text".into());
    app.hidden_queued_system_messages
        .push("private hidden context".into());
    app.pending_images
        .push(("image/png".into(), "private draft image".into()));
    let mut pending = held_retry_message(2, true);
    pending.content = "private sent text".into();
    pending.system_reminder = Some("private reminder".into());
    pending.images[0].1 = "private sent image".into();
    app.rate_limit_pending_message = Some(pending);
    app.rate_limit_reset = Some(Instant::now());
    let fields = app.recovery_log_fields("test_reason");
    let get = |key| {
        fields
            .iter()
            .find(|(name, _)| *name == key)
            .unwrap()
            .1
            .as_str()
    };
    assert_eq!(get("session_id"), "remote-diagnostic-session");
    assert_eq!(get("request_id"), "42");
    assert_eq!(get("attempt"), "2");
    assert_eq!(get("image_count"), "1");
    assert_eq!(get("draft_image_count"), "1");
    assert_eq!(get("queued_count"), "1");
    assert_eq!(get("hidden_queue_count"), "1");
    assert_eq!(get("retry_armed"), "true");
    assert!(!format!("{fields:?}").contains("private"));

    app.remote_session_id = None;
    app.rate_limit_pending_message = None;
    app.current_message_id = None;
    let fallback = app.recovery_log_fields("no_pending");
    assert!(fallback.contains(&("session_id", app.session.id.clone())));
    assert!(fallback.contains(&("request_id", "none".into())));
    assert!(fallback.contains(&("pending", "false".into())));
}

fn held_retry_message(attempts: u8, auto_retry: bool) -> PendingRemoteMessage {
    PendingRemoteMessage {
        jarvis_voice: false,
        content: "finish the interrupted task [image 1]".into(),
        images: vec![("image/png".into(), "aW1hZ2U=".into())],
        is_system: false,
        system_reminder: None,
        auto_retry,
        retry_attempts: attempts,
        retry_at: None,
    }
}

#[test]
fn held_retry_network_hint_requires_online_probe_and_dispatch_guards() {
    use futures::FutureExt;
    use std::cell::Cell;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    let request = connection.next_request_id_for_test();
    app.rate_limit_pending_message = Some(held_retry_message(1, false));
    assert!(app.schedule_pending_remote_network_wait_with_force("DNS error", true));
    let deadline = app.held_network_deadline().unwrap();

    let hint = tokio::sync::Notify::new();
    let probes = Cell::new(0);
    let wait = remote::wait_for_held_network_with(
        deadline,
        async |delay| {
            assert!(!delay.is_zero());
            hint.notified().await;
            true
        },
        async || {
            probes.set(probes.get() + 1);
            probes.get() == 2
        },
    );
    tokio::pin!(wait);
    assert!(wait.as_mut().now_or_never().is_none());
    assert_eq!(probes.get(), 0, "no probe just because a turn was held");
    hint.notify_one();
    assert!(wait.as_mut().now_or_never().is_none());
    assert_eq!(probes.get(), 1);
    assert_eq!(app.held_network_deadline(), Some(deadline));
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));

    hint.notify_one();
    let online = wait.as_mut().now_or_never().expect("verified hint");
    assert!(app.finish_held_network_wait(deadline, online));
    assert!(app.rate_limit_reset.unwrap() < deadline);
    app.remote_model_switch_in_flight = true;
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
    assert_eq!(connection.next_request_id_for_test(), request);
    app.remote_model_switch_in_flight = false;
    assert!(rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
    assert_eq!(connection.next_request_id_for_test(), request + 1);
    assert_eq!(app.rate_limit_pending_message.unwrap().retry_attempts, 2);
}

#[test]
fn held_retry_network_timeout_waits_for_probe_and_rearms_without_spending_attempts() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    app.rate_limit_pending_message = Some(held_retry_message(2, true));
    assert!(app.schedule_pending_remote_network_wait("offline"));
    let deadline = Instant::now() - Duration::from_secs(1);
    app.rate_limit_reset = Some(deadline);
    app.rate_limit_pending_message.as_mut().unwrap().retry_at = Some(deadline);
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
    let online = rt.block_on(remote::wait_for_held_network_with(
        deadline,
        async |_| panic!("already due"),
        async || false,
    ));
    assert!(!app.finish_held_network_wait(deadline, online));
    let next = app.held_network_deadline().unwrap();
    assert!(next > Instant::now());
    assert!(
        !app.finish_held_network_wait(deadline, true),
        "stale signal"
    );
    assert_eq!(app.held_network_deadline(), Some(next));
    assert_eq!(app.rate_limit_pending_message.unwrap().retry_attempts, 2);
}

#[test]
fn held_retry_network_cancel_drops_inflight_probe_and_ignores_late_result() {
    use futures::FutureExt;

    let mut app = create_test_app();
    app.rate_limit_pending_message = Some(held_retry_message(1, true));
    assert!(app.schedule_pending_remote_network_wait("offline"));
    let deadline = app.held_network_deadline().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    let mut probe = Some(async { rx.await.unwrap() });
    let mut start = |_| probe.take().expect("must not restart on each tick");
    let mut active = None;
    for _ in 0..2 {
        remote::sync_held_network_wait(&mut active, app.held_network_deadline(), &mut start);
        assert!(active.as_mut().unwrap().1.as_mut().now_or_never().is_none());
    }
    assert!(commands::handle_cancel_command(&mut app, "/cancel"));
    remote::sync_held_network_wait(&mut active, app.held_network_deadline(), &mut start);
    assert!(active.is_none());
    assert!(tx.is_closed());
    assert!(!app.finish_held_network_wait(deadline, true));
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.rate_limit_reset.is_none());
}

#[test]
fn held_retry_network_signal_cannot_shorten_rate_limit_or_transient_backoff() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    app.rate_limit_pending_message = Some(held_retry_message(0, true));
    assert!(app.schedule_pending_remote_network_wait("offline"));
    let old = app.held_network_deadline().unwrap();
    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: 41,
            message: "429 Too Many Requests".into(),
            retry_after_secs: Some(60),
        },
        &mut connection,
    );
    let reset = app.rate_limit_reset.unwrap();
    assert!(reset > old);
    assert!(app.held_network_deadline().is_none());
    assert!(!app.finish_held_network_wait(old, true));
    assert_eq!(app.rate_limit_reset, Some(reset));
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));

    assert!(app.schedule_pending_remote_network_wait("offline"));
    let replaced = app.held_network_deadline().unwrap();
    assert!(app.schedule_pending_remote_retry("transient failure"));
    let backoff = app.rate_limit_reset.unwrap();
    assert!(app.held_network_deadline().is_none());
    assert!(!app.finish_held_network_wait(replaced, true));
    assert!(!app.finish_held_network_wait(backoff, true));
    assert_eq!(app.rate_limit_reset, Some(backoff));
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
}

#[test]
fn held_retry_waits_for_bootstrap_active_turn_and_route_confirmation() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for blocker in ["history", "active turn", "route switch"] {
        let mut app = create_test_app();
        app.is_remote = true;
        let mut connection = crate::tui::backend::RemoteConnection::dummy();
        if blocker != "history" {
            connection.mark_history_loaded();
        }
        app.is_processing = blocker == "active turn";
        app.remote_model_switch_in_flight = blocker == "route switch";
        let deadline = Instant::now() - Duration::from_secs(1);
        app.rate_limit_reset = Some(deadline);
        app.rate_limit_pending_message = Some(held_retry_message(1, true));
        let request_id = connection.next_request_id_for_test();
        assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
        assert_eq!(
            connection.next_request_id_for_test(),
            request_id,
            "{blocker}"
        );
        assert_eq!(app.rate_limit_reset, Some(deadline), "{blocker}");
        assert!(app.rate_limit_pending_message.is_some());

        connection.mark_history_loaded();
        app.is_processing = false;
        app.remote_model_switch_in_flight = false;
        assert!(rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
        assert!(app.is_processing, "retry dispatches once {blocker} clears");
        assert!(app.rate_limit_reset.is_none());
        assert_eq!(connection.next_request_id_for_test(), request_id + 1);
    }
}

#[test]
fn held_retry_waits_for_video_support_without_spending_attempts() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    let mut pending = held_retry_message(2, false);
    pending.content = "[video 1]".into();
    pending.images = vec![("video/mp4".into(), "Y2xpcA==".into())];
    let deadline = Instant::now();
    app.rate_limit_reset = Some(deadline);
    app.rate_limit_pending_message = Some(pending.clone());
    let before = app.display_messages().len();
    let request_id = connection.next_request_id_for_test();
    for capabilities in [vec![], vec!["session_tools".into()]] {
        connection.note_server_capabilities(&capabilities);
        assert!(!rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
        assert_eq!(connection.next_request_id_for_test(), request_id);
        assert_eq!(app.rate_limit_reset, Some(deadline));
        assert_eq!(app.display_messages().len(), before);
        let held = app.rate_limit_pending_message.as_ref().unwrap();
        assert_eq!(held.retry_attempts, 2);
        assert!(!held.auto_retry);
        assert_eq!(held.images, pending.images);
    }
    connection.note_server_capabilities(&[crate::protocol::VIDEO_INPUT_CAPABILITY.into()]);
    assert!(rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
    assert_eq!(connection.next_request_id_for_test(), request_id + 1);
    assert!(app.rate_limit_reset.is_none());
}

#[test]
fn held_retry_failed_write_rearms_bounded_retry_and_retains_payload() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for auto_retry in [false, true] {
        let mut app = create_test_app();
        app.is_remote = true;
        let mut connection = crate::tui::backend::RemoteConnection::dummy();
        connection.mark_history_loaded();
        drop(connection.take_dummy_peer());
        let original = held_retry_message(1, auto_retry);
        app.rate_limit_pending_message = Some(original.clone());
        app.rate_limit_reset = Some(Instant::now() - Duration::from_secs(1));
        assert!(rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
        assert!(!app.is_processing);
        assert!(
            app.rate_limit_reset
                .is_some_and(|deadline| deadline > Instant::now())
        );
        let retry = app.rate_limit_pending_message.as_ref().unwrap();
        assert_eq!(retry.content, original.content);
        assert_eq!(retry.images, original.images);
        assert_eq!(retry.retry_attempts, 2);
        assert!(retry.auto_retry);
    }
}

#[test]
fn held_retry_failed_write_at_limit_restores_draft_and_images() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.auto_poke_incomplete_todos = true;
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    drop(connection.take_dummy_peer());
    let original = held_retry_message(App::AUTO_RETRY_MAX_ATTEMPTS, true);
    app.last_submitted_input = Some(original.content.clone());
    app.rate_limit_pending_message = Some(original.clone());
    app.rate_limit_reset = Some(Instant::now() - Duration::from_secs(1));
    assert!(rt.block_on(remote::dispatch_due_remote_retry(&mut app, &mut connection)));
    assert!(!app.is_processing);
    assert!(app.rate_limit_reset.is_none());
    assert!(app.rate_limit_pending_message.is_none());
    assert_eq!(app.input, original.content);
    assert_eq!(app.pending_images, original.images);
    assert!(!app.auto_poke_incomplete_todos);
    assert!(
        app.display_messages()
            .iter()
            .any(|message| message.content.contains("Automatic retry limit reached"))
    );
}

/// A disconnect kills the daemon-side reply channel for a pending
/// ask_user question: if the turn finishes while the TUI is disconnected, the
/// restored History does not clear the chooser and the stale chooser keeps
/// the input locked forever. handle_disconnect must drop the visible chooser
/// and every queued question.
#[test]
fn remote_disconnect_drops_pending_decision_and_queue() {
    let mut app = create_test_app();
    let visible = crate::tui::app::PendingDecision {
        request_id: "decision-visible".to_string(),
        question: "Deploy now?".to_string(),
        options: vec![("Deploy".to_string(), None)],
        selected: 0,
        answer_draft: String::new(),
    };
    let mut queued = visible.clone();
    queued.request_id = "decision-queued".to_string();
    app.pending_decision = Some(visible);
    app.pending_decision_queue.push_back(queued);
    let mut state = remote::RemoteRunState::default();
    remote::handle_disconnect(&mut app, &mut state, None);
    assert!(
        app.pending_decision.is_none(),
        "the stale chooser must not survive onto the replacement connection"
    );
    assert!(
        app.pending_decision_queue.is_empty(),
        "queued questions die with the connection that carried them"
    );
}

#[test]
fn serverless_reconnect_exhausted_restores_unsent_draft_without_fallback() {
    use crate::network_retry::SERVERLESS_RECONNECT_EXHAUSTED;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_model_options = vec![openai_oauth_route("gpt-5.4")];
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();
    let draft = "Check this [image 1]";
    let images = vec![("image/png".to_string(), "aW1hZ2U=".to_string())];
    rt.block_on(remote::submit_prepared_remote_input(
        &mut app,
        &mut connection,
        input::PreparedInput {
            raw_input: draft.into(),
            expanded: "Expanded instructions [image 1]".into(),
            images: images.clone(),
            file_chips: Vec::new(),
        },
    ))
    .unwrap();
    let before = app.display_messages().len();
    app.handle_server_event(
        crate::protocol::ServerEvent::Error {
            id: app.current_message_id.unwrap(),
            message: SERVERLESS_RECONNECT_EXHAUSTED.into(),
            retry_after_secs: Some(1),
        },
        &mut connection,
    );

    assert!(!app.is_processing);
    assert!(app.current_message_id.is_none());
    assert_eq!(app.input, draft);
    assert_eq!(app.pending_images, images);
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.rate_limit_reset.is_none());
    assert!(app.pending_provider_failover.is_none());
    assert!(app.pending_automatic_failover_route.is_none());
    assert!(app.pending_fallback_offer.is_none());
    assert!(app.pending_fallback_resend.is_none());
    let notices = &app.display_messages()[before..];
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].role, "error");
    assert_eq!(notices[0].content, SERVERLESS_RECONNECT_EXHAUSTED);
}

#[test]
fn remote_disconnect_releases_unconfirmed_switch_and_restores_waiting_prompt() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for automatic in [false, true] {
        for new_draft in ["", "keep my newer draft"] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.auto_poke_incomplete_todos = false;
            app.remote_model_switch_in_flight = true;
            app.pending_automatic_failover_request_id = automatic.then_some(42);
            app.input = new_draft.to_string();
            let image = ("image/png".to_string(), "aW1hZ2U=".to_string());
            app.pending_prompt_after_model_switch = Some(input::PreparedInput {
                raw_input: "use the selected model [image 1]".to_string(),
                expanded: "expanded prompt for selected model".to_string(),
                file_chips: Vec::new(),
                images: vec![image.clone()],
            });
            let mut state = remote::RemoteRunState::default();
            remote::handle_disconnect(&mut app, &mut state, None);
            assert!(!app.remote_model_switch_in_flight);
            assert!(app.pending_prompt_after_model_switch.is_none());
            assert!(app.pending_automatic_failover_request_id.is_none());
            assert_eq!(app.pending_images, vec![image]);
            assert!(app.input.starts_with(if new_draft.is_empty() {
                "use the selected model"
            } else {
                new_draft
            }));
            assert!(app.input.contains("[image 1]"));
            app.sync_model_picker_preview_from_input();
            assert_eq!(app.pending_images.len(), 1);
            assert!(!app.pending_images[0].1.is_empty());
            let mut connection = crate::tui::backend::RemoteConnection::dummy();
            connection.mark_history_loaded();
            let before = connection.next_request_id_for_test();
            rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            assert_eq!(
                connection.next_request_id_for_test(),
                before,
                "never send the waiting prompt on an unconfirmed route"
            );
            assert!(!app.is_processing);
        }
    }
}

/// Auto-retry can be switched off while a rate-limit hold is armed but its
/// deadline has not expired yet (config.toml edit, env change, provider
/// profile switch). The dispatch tick must re-evaluate the flag before the
/// deadline gate: the held turn is restored on the next tick instead of
/// staying locked until the deadline expires.
#[test]
fn auto_retry_disabled_mid_hold_restores_prompt_before_deadline() {
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_AUTO_RETRY_ENABLED");
    crate::env::set_var("JCODE_AUTO_RETRY_ENABLED", "false");
    crate::config::invalidate_config_cache();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _rt_guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();

    // The hold is armed with a deadline minutes in the future: the rate-limit
    // reset window is still open.
    app.rate_limit_reset = Some(Instant::now() + Duration::from_secs(300));
    app.rate_limit_pending_message = Some(held_retry_message(1, true));
    app.last_submitted_input = Some("private draft text".into());

    let request_id = connection.next_request_id_for_test();
    assert!(rt.block_on(remote::dispatch_due_remote_retry(
        &mut app,
        &mut connection
    )));
    // No retry was sent: the restore path only touches local state.
    assert_eq!(
        connection.next_request_id_for_test(),
        request_id,
        "a disabled auto-retry must not resend the held turn"
    );
    assert!(
        app.rate_limit_reset.is_none(),
        "the disabled check must disarm the hold, not wait for the deadline"
    );
    assert!(
        app.rate_limit_pending_message.is_none(),
        "the held turn must be restored, not kept pending"
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "system" && m.content.contains("Auto-retry disabled")),
        "the restore notice should be shown"
    );

    // A second tick stays quiet: no repeated drops or notices.
    let before = app.display_messages().len();
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(
        &mut app,
        &mut connection
    )));
    assert_eq!(app.display_messages().len(), before);

    crate::config::invalidate_config_cache();
    if let Some(prev) = prev {
        crate::env::set_var("JCODE_AUTO_RETRY_ENABLED", prev);
    } else {
        crate::env::remove_var("JCODE_AUTO_RETRY_ENABLED");
    }
    crate::config::invalidate_config_cache();
}

/// With auto-retry still enabled, a mid-hold tick must NOT restore early:
/// the deadline gate alone decides when the retry fires.
#[test]
fn auto_retry_enabled_mid_hold_keeps_prompt_held_until_deadline() {
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_AUTO_RETRY_ENABLED");
    crate::env::set_var("JCODE_AUTO_RETRY_ENABLED", "true");
    crate::config::invalidate_config_cache();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let _rt_guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    connection.mark_history_loaded();

    app.rate_limit_reset = Some(Instant::now() + Duration::from_secs(300));
    app.rate_limit_pending_message = Some(held_retry_message(1, true));

    let request_id = connection.next_request_id_for_test();
    assert!(!rt.block_on(remote::dispatch_due_remote_retry(
        &mut app,
        &mut connection
    )));
    assert_eq!(connection.next_request_id_for_test(), request_id);
    assert!(app.rate_limit_reset.is_some(), "the hold stays armed");
    assert!(app.rate_limit_pending_message.is_some());

    crate::config::invalidate_config_cache();
    if let Some(prev) = prev {
        crate::env::set_var("JCODE_AUTO_RETRY_ENABLED", prev);
    } else {
        crate::env::remove_var("JCODE_AUTO_RETRY_ENABLED");
    }
    crate::config::invalidate_config_cache();
}
