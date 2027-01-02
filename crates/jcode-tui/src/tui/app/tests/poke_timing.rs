use super::*;
use crate::protocol::{NotificationType, ServerEvent};
use crate::tui::backend::RemoteConnection;

fn notice(sender: &str, message: &str) -> ServerEvent {
    ServerEvent::Notification {
        from_session: "runtime".into(),
        from_name: Some(sender.into()),
        notification_type: NotificationType::Message {
            scope: Some("runtime".into()),
            channel: None,
            tldr: None,
        },
        message: message.into(),
    }
}

fn last_footer(app: &App) -> &str {
    &app.display_messages()
        .iter()
        .rev()
        .find(|m| m.role == "meta")
        .unwrap()
        .content
}

#[test]
fn daemon_pokes_share_one_clock_and_one_final_footer() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = RemoteConnection::dummy();
    app.is_remote = true;
    app.is_processing = true;
    app.current_message_id = Some(7);
    app.processing_started = Some(Instant::now() - Duration::from_secs(20));
    let progress = crate::todo::followup::incomplete_poke_notice(2);
    app.status = ProcessingStatus::Streaming;
    app.handle_server_event(
        ServerEvent::TokenUsage {
            input: 123,
            output: 45,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
            cache_read_input: None,
            cache_creation_input: None,
            response_only: false,
        },
        &mut remote,
    );
    app.handle_server_event(ServerEvent::MessageEnd { stop_reason: None }, &mut remote);
    app.handle_server_event(
        ServerEvent::StatusDetail {
            detail: crate::protocol::turn_step_detail("saving response"),
        },
        &mut remote,
    );
    app.handle_server_event(
        notice("cloud continuation", "Auto-poke skipped: paused"),
        &mut remote,
    );
    app.handle_server_event(notice("worker", &progress), &mut remote);
    assert!(!app.has_auto_pokes());
    assert!(app.stream_message_ended);

    // This is an adopted turn with no client send timestamp. Each identical
    // notice is an actual continuation, not a duplicate status update.
    for seconds in [20, 45] {
        app.processing_started = Some(Instant::now() - Duration::from_secs(seconds));
        app.handle_server_event(notice("daemon continuation", &progress), &mut remote);
        assert!(!app.stream_message_ended);
        assert!(app.status_detail.is_none());
        assert!(matches!(
            app.status,
            ProcessingStatus::Connecting(crate::message::ConnectionPhase::WaitingForResponse)
        ));
        assert_eq!(TuiState::elapsed(&app).unwrap().as_secs(), seconds);
    }
    app.processing_started = Some(Instant::now() - Duration::from_secs(75));
    app.streaming.streaming_text = "answer".into();
    app.handle_server_event(ServerEvent::Done { id: 7 }, &mut remote);
    let footer = last_footer(&app);
    assert!(
        footer.starts_with("1m 15s total (2 pokes) · ↑123 ↓45"),
        "{footer}"
    );
    assert_eq!(
        app.display_messages()
            .iter()
            .filter(|m| m.role == "meta")
            .count(),
        1
    );
    assert!(TuiState::elapsed(&app).is_none());
    assert!(!app.has_auto_pokes());
}

#[test]
fn queued_pokes_sum_completed_and_live_time_until_the_next_user_prompt() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut connection = RemoteConnection::dummy();
        connection.mark_history_loaded();
        app.is_remote = true;
        app.is_processing = true;
        app.current_message_id = Some(99);
        app.visible_turn_started = Some(Instant::now() - Duration::from_secs(65));
        app.handle_server_event(ServerEvent::Done { id: 99 }, &mut connection);

        // Simulate the normal follow-up dispatcher and the idle tick path.
        for (index, expected) in [85, 105].into_iter().enumerate() {
            app.queued_messages
                .push(crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.into());
            if index == 0 {
                rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
            } else {
                rt.block_on(remote::handle_tick(&mut app, &mut connection));
            }
            let id = app.current_message_id.expect("queued poke dispatched");
            app.visible_turn_started = Some(Instant::now() - Duration::from_secs(20));
            assert_eq!(TuiState::elapsed(&app).unwrap().as_secs(), expected);
            app.handle_server_event(ServerEvent::Done { id }, &mut connection);
        }
        // No trailing text or new usage report: timing must still be visible.
        assert_eq!(last_footer(&app), "1m 45s total (2 pokes)");

        app.queued_messages
            .push(crate::todo::TODO_FINAL_RESPONSE_CONTINUATION_MESSAGE.into());
        app.queued_messages.push("unrelated prompt".into());
        rt.block_on(remote::process_remote_followups(&mut app, &mut connection));
        assert!(TuiState::elapsed(&app).unwrap() < Duration::from_secs(5));
        assert_eq!(app.build_turn_footer(Some(4.5)).as_deref(), Some("4.5s"));
    });
}

#[test]
fn peer_poke_uses_only_finished_work_and_interrupt_discards_the_chain() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut connection = RemoteConnection::dummy();
    app.is_remote = true;
    // Peer prompts only reach the window showing their owning session.
    let owner = app.session.id.clone();
    app.set_remote_prompt_history_session(&owner);
    app.finish_visible_turn(Some(Duration::from_secs(65)), false);
    app.handle_server_event(
        ServerEvent::PeerUserMessage {
            content: crate::todo::build_auto_poke_message(1),
            session_id: Some(owner),
        },
        &mut connection,
    );
    app.handle_server_event(
        ServerEvent::ConnectionPhase {
            phase: "connecting".into(),
        },
        &mut connection,
    );
    assert_eq!(TuiState::elapsed(&app).unwrap().as_secs(), 65);
    assert_eq!(app.turn_duration_label(95.0), "1m 35s total (1 poke)");
    app.handle_server_event(ServerEvent::Interrupted, &mut connection);
    assert!(app.elapsed().is_none());
    assert!(!app.has_auto_pokes());
    app.start_poke_request();
    assert!(!app.has_auto_pokes());
}
