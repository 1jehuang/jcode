//! A successful daemon write may outlive the TUI, even when it came from the
//! queue or was an interleave. No new Message is needed to restore the result.
use super::*;
use crate::serverless_client::{HOSTED_BUSY, UNKNOWN_TOOL_OUTCOME, UNVERIFIED};
use crate::tui::app::{PendingRemoteMessage, remote};
use crate::tui::backend::soft_interrupt_client_id;

fn isolated(test: impl Future<Output = ()>) {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = crate::env::EnvVarGuard::set("JCODE_HOME", home.path());
    let _runtime = crate::env::EnvVarGuard::set("JCODE_RUNTIME_DIR", home.path().join("runtime"));
    tokio::runtime::Runtime::new().unwrap().block_on(test);
}

// The shared synchronous App fixture builds its own tool registry runtime.
fn fixture() -> App {
    tokio::task::block_in_place(super::fixture)
}

fn image(label: &str) -> Vec<(String, String)> {
    vec![("image/png".into(), label.into())]
}

fn pending(system: bool, auto_retry: bool) -> PendingRemoteMessage {
    PendingRemoteMessage {
        jarvis_voice: false,
        content: "earlier [image 1]".into(),
        images: image("earlier"),
        is_system: system,
        system_reminder: Some("hidden delivery token".into()),
        auto_retry,
        retry_attempts: 1,
        retry_at: None,
    }
}

fn no_resend(app: &App) {
    assert!(app.rate_limit_reset.is_none());
    assert!(app.rate_limit_pending_message.is_none());
    assert!(!app.submit_input_on_startup);
    assert!(app.pending_prompt_after_model_switch.is_none());
    assert!(app.pending_prompt_before_history.is_none());
    assert!(app.pending_fallback_resend.is_none());
    assert!(app.queued_commands.is_empty());
    assert!(app.queued_command_attachments.is_empty());
    assert!(app.interleave_message.is_none());
    assert!(app.interleave_images.is_empty());
    assert!(app.queued_messages.is_empty());
    assert!(app.queued_images.is_empty());
    assert!(app.hidden_queued_system_messages.is_empty());
    assert!(app.pending_soft_interrupts.is_empty());
    assert!(app.pending_soft_interrupt_requests.is_empty());
    assert!(app.pending_soft_interrupt_images.is_empty());
    assert!(app.sent_soft_interrupts.is_empty());
}

fn unknown_error(id: u64, message: &str) -> ServerEvent {
    ServerEvent::Error {
        id,
        message: message.into(),
        retry_after_secs: Some(0),
    }
}

#[test]
fn only_exact_hosted_admission_collisions_say_not_sent_and_keep_the_draft() {
    const OLD_BUSY: &str =
        "hosted turn outcome unknown: session already has an active turn in another window";
    isolated(async {
        for (message, busy, overlapping) in [
            (OLD_BUSY.to_owned(), true, false),
            (format!("Stream error: {HOSTED_BUSY}"), true, false),
            (HOSTED_BUSY.to_owned(), true, true),
            (format!("{OLD_BUSY}: transport failed"), false, false),
            (format!("lost response: {HOSTED_BUSY}"), false, false),
        ] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            handle_server_event(&mut app, history(), &mut remote);
            app.replace_display_messages(vec![
                DisplayMessage::error(message.clone()),
                DisplayMessage::user(message.clone()),
            ]);
            assert_eq!(
                app.display_messages()[0].content.starts_with("Not sent."),
                busy
            );
            assert_eq!(app.display_messages()[1].content, message);
            assert!(!app.has_hosted_draft());
            app.current_message_id = Some(7);
            app.is_processing = true;
            app.rate_limit_pending_message = Some(pending(true, false));
            app.pending_images = image("newer");
            if overlapping {
                handle_server_event(
                    &mut app,
                    ServerEvent::TurnStarted {
                        identity: crate::protocol::TurnIdentity {
                            runtime_generation: "another".into(),
                            turn_id: 9,
                        },
                    },
                    &mut remote,
                );
            }
            let before = app.display_messages().len();
            handle_server_event(&mut app, unknown_error(7, &message), &mut remote);
            let notices = &app.display_messages()[before..];
            let has = |text: &str| notices.iter().any(|row| row.content.contains(text));
            assert_eq!(has("Not sent."), busy, "{message}");
            assert_eq!(has("The action may still"), !busy, "{message}");
            if busy {
                assert!(has("still running or being checked"));
                assert!(!has("outcome unknown") && !has("another window"));
                assert_eq!(notices.len(), 2);
            }
            assert!(has("Ctrl+S") && !has("hidden delivery token"));
            assert_eq!(app.is_processing, overlapping);
            assert!(app.local_resume.is_none());
            no_resend(&app);
            assert_eq!(app.input, "unsubmitted draft");
            assert_eq!(app.pending_images, image("newer"));
            app.input.clear();
            app.pending_images.clear();
            assert!(app.recall_hosted_draft());
            assert_eq!(app.input, "earlier [image 1]");
            assert_eq!(app.pending_images, image("earlier"));
            assert!(!app.has_hosted_draft());
        }
    });
}

fn write_pending() {
    let path = crate::storage::jcode_dir()
        .unwrap()
        .join("cloud/native-turns")
        .join(format!("{:x}.json", Sha256::digest(SID.as_bytes())));
    let cursor = json!({
        "scope": vec![0_u8; 32], "head": null,
        "pending": {"turn_id": TURN, "message_id": "old-input"}
    });
    crate::storage::write_json_secret(&path, &cursor).unwrap();
}

#[test]
fn only_a_fresh_desktop_enter_can_request_an_exact_pending_check() {
    isolated(async {
        write_pending();
        for case in [
            "typed",
            "synthetic",
            "repeat",
            "startup",
            "pre-history",
            "model-setup",
            "different",
            "unknown",
        ] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            remote.set_session_id(SID.into());
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            if case != "pre-history" {
                handle_server_event(&mut app, history(), &mut remote);
            }
            app.hold_hosted_input("never resend this".into(), image("held"));
            app.set_input_for_test("keep going");
            let mut enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            match case {
                "repeat" => enter.kind = KeyEventKind::Repeat,
                "startup" => app.submit_input_on_startup = true,
                "pre-history" => app.queued_messages.push("queued before receipt".into()),
                "model-setup" => app.remote_model_switch_in_flight = true,
                "different" => remote.set_session_id(OTHER.into()),
                "unknown" => write_witness(None, true),
                _ => (),
            }
            if case == "synthetic" {
                handle_remote_key(&mut app, KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .unwrap();
            } else {
                handle_remote_key_event(&mut app, enter, &mut remote)
                    .await
                    .unwrap();
            }
            if matches!(case, "repeat" | "startup" | "pre-history" | "model-setup") {
                no_resend(&app);
                if case == "repeat" {
                    assert_eq!(app.input, "keep going");
                } else {
                    assert!(app.input.is_empty());
                    assert!(app.recall_hosted_draft());
                    assert_eq!(app.input, "never resend this [image 1]");
                    app.input.clear();
                    app.pending_images.clear();
                    if case == "pre-history" {
                        assert!(app.recall_hosted_draft());
                        assert_eq!(app.input, "queued before receipt");
                        app.input.clear();
                    }
                    assert!(app.recall_hosted_draft());
                    assert_eq!(app.input, "keep going");
                    assert!(!app.has_hosted_draft());
                }
                assert!(
                    tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                        .await
                        .is_err()
                );
                continue;
            }
            let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let Request::Message {
                reconcile_turn,
                content,
                images,
                ..
            } = serde_json::from_str(&line).unwrap()
            else {
                panic!("{case}: expected a new message, not an acknowledgement");
            };
            assert_eq!(
                reconcile_turn.as_deref(),
                (case == "typed").then_some(TURN),
                "{case}"
            );
            assert_eq!(content, "keep going");
            assert!(images.is_empty());
            assert!(app.has_hosted_draft());
            assert!(
                tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn reconnect_enter_is_held_if_the_receipt_is_pending_at_either_boundary() {
    isolated(async {
        for known_offline in [true, false] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            if known_offline {
                write_pending();
            } else {
                write_witness(None, false);
            }
            app.set_input_for_test("keep going [image 1]");
            app.pending_images = image("original");
            remote::handle_disconnected_key_event(&mut app, enter).unwrap();
            assert_eq!(app.has_hosted_draft(), known_offline);
            if known_offline {
                write_witness(Some(WITNESS), false); // recovered before History
            } else {
                write_pending(); // first visible when the queue is about to drain
            }
            app.set_input_for_test("newer [image 1]");
            app.pending_images = image("newer");
            handle_server_event(&mut app, history(), &mut remote);
            remote::process_remote_followups(&mut app, &mut remote).await;
            no_resend(&app);
            assert_eq!(app.input, "newer [image 1]");
            assert_eq!(app.pending_images, image("newer"));
            assert!(
                app.display_messages()
                    .iter()
                    .any(|m| m.content.starts_with("Ctrl+S"))
            );
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|m| m.content.contains("keep going"))
            );
            app.input.clear();
            app.pending_images.clear();
            app.toggle_input_stash();
            let repeat = KeyEvent {
                kind: KeyEventKind::Repeat,
                ..enter
            };
            remote::handle_disconnected_key_event(&mut app, repeat).unwrap();
            handle_remote_key_event(&mut app, repeat, &mut remote)
                .await
                .unwrap();
            assert_eq!(app.input, "keep going [image 1]");
            assert_eq!(app.pending_images, image("original"));
            assert!(
                tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                    .await
                    .is_err()
            );
            handle_remote_key_event(&mut app, enter, &mut remote)
                .await
                .unwrap();
            let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let Request::Message {
                reconcile_turn,
                content,
                images,
                ..
            } = serde_json::from_str(&line).unwrap()
            else {
                panic!("expected the reviewed prompt");
            };
            assert_eq!(reconcile_turn.as_deref(), (!known_offline).then_some(TURN));
            assert_eq!(content, "keep going [image 1]");
            assert_eq!(images.len(), 1);
        }
    });
}

#[test]
fn blocked_startup_keeps_markerless_images_and_text_matching_history_editable() {
    isolated(async {
        for (text, images, expected, blocked_at_restore) in [
            ("", image("startup"), "[image 1]", true),
            ("", image("startup"), "[image 1]", false),
            ("first", vec![], "first", false),
        ] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            if blocked_at_restore {
                write_pending();
            } else {
                write_witness(None, false);
            }
            App::save_startup_submission_for_session(SID, text.into(), images.clone());
            app.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
            assert_eq!(app.submit_input_on_startup, !blocked_at_restore);
            if blocked_at_restore {
                write_witness(Some(WITNESS), false);
            } else {
                write_witness(None, true);
            }
            handle_server_event(&mut app, history(), &mut remote);
            no_resend(&app);
            write_witness(Some(WITNESS), false);
            remote::process_remote_followups(&mut app, &mut remote).await;
            app.sync_input_image_attachments();
            assert_eq!(app.input, expected);
            assert_eq!(app.cursor_pos, expected.len());
            assert_eq!(app.pending_images, images);
            assert!(!app.has_hosted_draft());
            assert!(
                tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn blocked_reload_disarms_saved_retry_and_command_before_the_watcher_finishes() {
    isolated(async {
        for cold in [false, true] {
            let mut original = fixture();
            original.rate_limit_pending_message = Some(pending(false, true));
            original.rate_limit_reset = Some(Instant::now() + Duration::from_secs(60));
            original.queued_commands.push("/review [image 1]".into());
            original.queued_command_attachments.push(image("command"));
            original.save_input_for_reload(SID);
            write_pending();
            let mut app = fixture();
            if cold {
                app.remote_session_id = None;
                app.resume_session_id = Some(SID.into());
                app.remote_provider_name = None;
            }
            app.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
            if !cold {
                no_resend(&app);
                write_witness(Some(WITNESS), false);
            }
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            handle_server_event(&mut app, history(), &mut remote);
            no_resend(&app);
            write_witness(Some(WITNESS), false);
            remote::process_remote_followups(&mut app, &mut remote).await;
            assert_eq!(app.input, "unsubmitted draft");
            for (text, label) in [
                ("earlier [image 1]", "earlier"),
                ("/review [image 1]", "command"),
            ] {
                app.input.clear();
                app.pending_images.clear();
                assert!(app.recall_hosted_draft());
                assert_eq!(app.input, text);
                assert_eq!(app.pending_images, image(label));
            }
            assert!(!app.has_hosted_draft());
            assert!(
                tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn idle_receipt_guard_disarms_startup_retry_and_both_queue_drains() {
    isolated(async {
        for (tick, due) in [(true, true), (true, false), (false, false)] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            handle_server_event(&mut app, history(), &mut remote);
            write_pending();
            app.submit_input_on_startup = true;
            app.pending_images = image("startup");
            app.queued_messages = vec![
                "one [image 1]".into(),
                "[SYSTEM: private reminder]".into(),
                "two [image 2]".into(),
            ];
            app.queued_images = [image("one"), image("two")].concat();
            app.hidden_queued_system_messages.push("hidden".into());
            app.is_processing = true;
            app.status = ProcessingStatus::Streaming;
            remote::process_remote_followups(&mut app, &mut remote).await;
            assert_eq!(
                app.queued_messages.len(),
                3,
                "a live stream still owns the queue"
            );
            app.is_processing = false;
            app.status = ProcessingStatus::Idle;
            app.rate_limit_pending_message = Some(pending(false, true));
            // A due retry short-circuits the timer's independent queue drain.
            app.rate_limit_reset =
                Some(Instant::now() + Duration::from_secs(if due { 0 } else { 60 }));
            if tick {
                remote::handle_tick(&mut app, &mut remote).await;
            } else {
                remote::process_remote_followups(&mut app, &mut remote).await;
            }
            no_resend(&app);
            assert_eq!(app.input, "unsubmitted draft [image 1]");
            assert_eq!(app.cursor_pos, 3);
            assert_eq!(app.pending_images, image("startup"));
            assert!(
                app.display_messages()
                    .iter()
                    .any(|m| m.content.starts_with("Not sent."))
            );
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|m| m.content.contains("reminder"))
            );
            write_witness(Some(WITNESS), false);
            remote::process_remote_followups(&mut app, &mut remote).await;
            app.input.clear();
            app.pending_images.clear();
            assert!(app.recall_hosted_draft());
            assert_eq!(app.input, "earlier [image 1]");
            assert_eq!(app.pending_images, image("earlier"));
            app.input.clear();
            app.pending_images.clear();
            assert!(app.recall_hosted_draft());
            assert_eq!(app.input, "one [image 1]\n\ntwo [image 2]");
            assert_eq!(app.pending_images, [image("one"), image("two")].concat());
            assert!(!app.has_hosted_draft());
            // The normal tick can poll account usage but must not send a turn.
            while let Ok(Ok(Some(line))) =
                tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await
            {
                assert!(matches!(
                    serde_json::from_str::<Request>(&line).unwrap(),
                    Request::AccountUsage { .. }
                ));
            }
        }
    });
}

#[test]
fn unknown_fence_holds_a_dequeued_send_even_if_another_turn_started() {
    isolated(async {
        for overlapping in [false, true] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            remote.set_session_id(SID.into());
            remote.mark_history_loaded();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            app.pending_images = image("newer");
            app.queued_messages.push("earlier [image 1]".into());
            app.queued_images = image("earlier");
            app.hidden_queued_system_messages
                .push("hidden delivery token".into());
            remote::process_remote_followups(&mut app, &mut remote).await;
            let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let Request::Message { id, content, .. } = serde_json::from_str(&line).unwrap() else {
                panic!("expected a queued message");
            };
            assert_eq!(content, "earlier [image 1]");
            let identity = crate::protocol::TurnIdentity {
                runtime_generation: "other-window".into(),
                turn_id: 22,
            };
            if overlapping {
                handle_server_event(
                    &mut app,
                    ServerEvent::TurnStarted {
                        identity: identity.clone(),
                    },
                    &mut remote,
                );
            }
            // An admission failure is unscoped, even on a connection which
            // has started receiving the other window's scoped stream.
            let before = app.display_messages().len();
            handle_server_event(&mut app, unknown_error(id, UNVERIFIED), &mut remote);
            let notices = &app.display_messages()[before..];
            assert_eq!(notices.len(), 2);
            let error = notices.iter().find(|m| m.role == "error").unwrap();
            assert!(error.content.contains("Reopen the original chat"));
            assert!(notices.iter().any(|m| m.content.starts_with("Ctrl+S")));
            assert!(notices.iter().all(|m| m.content.len() <= 72));
            no_resend(&app);
            assert_eq!(app.is_processing, overlapping);
            assert!(app.local_resume.is_none());
            if overlapping {
                handle_server_event(
                    &mut app,
                    ServerEvent::TurnEvent {
                        identity,
                        event: Box::new(ServerEvent::Done { id: 0 }),
                    },
                    &mut remote,
                );
            }
            handle_server_event(&mut app, history(), &mut remote);
            remote::process_remote_followups(&mut app, &mut remote).await;
            assert!(!remote::dispatch_due_remote_retry(&mut app, &mut remote).await);
            assert_eq!(app.input, "unsubmitted draft");
            assert_eq!(app.pending_images, image("newer"));
            app.input.clear();
            app.pending_images.clear();
            assert!(app.recall_hosted_draft());
            assert_eq!(app.input, "earlier [image 1]");
            assert_eq!(app.pending_images, image("earlier"));
            assert!(!app.has_hosted_draft());
            assert!(
                tokio::time::timeout(Duration::from_millis(25), lines.next_line())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn unverified_image_only_followup_is_reviewable_but_never_resent() {
    isolated(async {
        let mut app = fixture();
        app.input.clear();
        app.current_message_id = Some(10);
        app.rate_limit_pending_message = Some(PendingRemoteMessage {
            content: String::new(),
            ..pending(false, true)
        });
        let mut remote = RemoteConnection::dummy();
        remote.set_session_id(SID.into());
        remote.mark_history_loaded();
        let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
        let event = unknown_error(10, &format!("Stream error: {UNVERIFIED}"));
        let before = app.display_messages().len();
        handle_server_event(&mut app, event, &mut remote);
        let error = &app.display_messages()[before];
        assert!(error.content.starts_with("Last turn unverified."));
        assert!(error.content.contains("Nothing resent."));
        assert!(app.input.is_empty() && app.pending_images.is_empty());
        assert!(app.has_hosted_draft());
        let recall = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        handle_remote_key_event(&mut app, recall, &mut remote)
            .await
            .unwrap();
        assert_eq!(app.input, "[image 1]");
        assert_eq!(app.pending_images, image("earlier"));
        assert!(!app.has_hosted_draft());
        no_resend(&app);
        assert!(
            tokio::time::timeout(Duration::from_millis(25), lines.next_line())
                .await
                .is_err()
        );
    });
}

#[test]
fn scoped_unknown_terminal_shows_only_the_current_local_challenge_in_full() {
    isolated(async {
        let mut app = fixture();
        let mut remote = RemoteConnection::dummy();
        remote.set_session_id(SID.into());
        handle_server_event(&mut app, history(), &mut remote);
        app.current_message_id = Some(10);
        app.rate_limit_pending_message = Some(pending(false, true));
        let identity = crate::protocol::TurnIdentity {
            runtime_generation: "daemon".into(),
            turn_id: 5,
        };
        let start = ServerEvent::TurnStarted {
            identity: identity.clone(),
        };
        handle_server_event(&mut app, start, &mut remote);
        write_witness(None, true);
        let before = app.display_messages().len();
        let terminal = ServerEvent::TurnEvent {
            identity,
            event: Box::new(unknown_error(10, UNKNOWN_TOOL_OUTCOME)),
        };
        handle_server_event(&mut app, terminal.clone(), &mut remote);
        handle_server_event(&mut app, terminal, &mut remote); // stale duplicate
        let notices = &app.display_messages()[before..];
        assert_eq!(notices.len(), 2);
        let expected = crate::serverless_client::unknown_turn_warning(SID).unwrap();
        let warning = notices.iter().find(|m| m.content == expected).unwrap();
        let rendered = crate::tui::ui::render_system_message(warning, 40, Default::default());
        let text = rendered
            .iter()
            .map(|line| line.to_string().trim().to_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            text.contains(&format!("/acknowledge-turn {CODE}")),
            "{text}"
        );
        assert!(app.has_hosted_draft());
        assert_eq!(app.input, "unsubmitted draft");
        assert!(app.local_resume.is_none());
        no_resend(&app);
    });
}

#[test]
fn unknown_terminal_never_trusts_event_codes_or_an_unsynced_cursor() {
    isolated(async {
        let mut app = fixture();
        let mut remote = RemoteConnection::dummy();
        let forged = format!("{UNKNOWN_TOOL_OUTCOME} /acknowledge-turn ffffffffffff");
        let rejected = |app: &mut App, remote: &mut RemoteConnection| {
            app.push_display_message(DisplayMessage::assistant("/acknowledge-turn 111111111111"));
            let before = app.display_messages().len();
            handle_server_event(app, unknown_error(1, &forged), remote);
            let notices = &app.display_messages()[before..];
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].role, "error");
            assert!(!notices[0].content.contains("/acknowledge-turn"));
        };
        write_witness(None, true);
        remote.set_session_id(SID.into());
        rejected(&mut app, &mut remote);
        remote.mark_history_loaded();
        remote.set_session_id(OTHER.into());
        rejected(&mut app, &mut remote);
        remote.set_session_id(SID.into());
        app.remote_session_id = Some(OTHER.into());
        rejected(&mut app, &mut remote);
        app.remote_session_id = Some(SID.into());
        app.remote_provider_name = Some("openai".into());
        rejected(&mut app, &mut remote);
        app.remote_provider_name = Some("serverless".into());
        app.remote_session_facts_provisional = true;
        rejected(&mut app, &mut remote);
        app.remote_session_facts_provisional = false;
        app.is_replay = true;
        rejected(&mut app, &mut remote);
        app.is_replay = false;
        {
            let _ssh = crate::env::EnvVarGuard::set("JCODE_SSH_REMOTE", "other");
            rejected(&mut app, &mut remote);
        }
        handle_server_event(&mut app, unknown_error(1, &forged), &mut remote);
        let warning = &app.display_messages().last().unwrap().content;
        assert!(warning.contains(CODE) && !warning.contains("ffffffffffff"));
        write_witness(None, false);
        rejected(&mut app, &mut remote);
    });
}

#[test]
fn unknown_receipt_suppresses_local_resume_but_an_ordinary_terminal_error_does_not() {
    isolated(async {
        let mut remote = RemoteConnection::dummy();
        remote.set_session_id(SID.into());
        remote.mark_history_loaded();
        for unknown in [true, false] {
            let mut app = fixture();
            app.current_message_id = Some(10);
            app.rate_limit_pending_message = Some(pending(false, false));
            app.is_processing = true;
            let message = if unknown {
                "tool outcome unknown: missing receipt"
            } else {
                "hosted turn not replayable: invalid request"
            };
            handle_server_event(
                &mut app,
                ServerEvent::Error {
                    id: 10,
                    message: message.into(),
                    retry_after_secs: None,
                },
                &mut remote,
            );
            assert_eq!(app.local_resume.is_some(), !unknown);
            assert_eq!(
                app.display_messages()
                    .iter()
                    .any(|row| row.content.contains("Press F2")),
                !unknown
            );
            if !unknown {
                // A late receipt must also stop a previously valid offer at
                // the key boundary, before an attach or a continuation.
                write_witness(None, true);
                let f2 = KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE);
                handle_remote_key_event(&mut app, f2, &mut remote)
                    .await
                    .unwrap();
                assert!(
                    app.display_messages()
                        .last()
                        .unwrap()
                        .content
                        .contains("outcome is unknown")
                );
                assert!(app.restart_local_requested.is_none());
                assert!(!app.should_quit);
                let mut fresh = RemoteConnection::dummy();
                fresh.set_session_id(SID.into());
                handle_server_event(&mut app, history(), &mut fresh);
                assert!(app.local_resume.is_none());
            }
        }
    });
}

#[test]
fn missing_startup_stub_keeps_legacy_input_on_the_requested_hosted_chat() {
    isolated(async {
        let _runtime = crate::env::EnvVarGuard::set("JCODE_SERVERLESS_RUNTIME", "isolated");
        let file = crate::storage::jcode_dir()
            .unwrap()
            .join(format!("client-input-{SID}"));
        std::fs::write(
            file,
            json!({
                "input":"newer draft", "queued_messages":["old send [image 1]"],
                "queued_images": image("old")
            })
            .to_string(),
        )
        .unwrap();
        let mut app = tokio::task::block_in_place(|| App::new_for_remote(Some(SID.into())));
        let mut remote = RemoteConnection::dummy();
        remote.set_session_id(SID.into());
        let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
        handle_server_event(&mut app, history(), &mut remote);
        remote::process_remote_followups(&mut app, &mut remote).await;
        no_resend(&app);
        assert_eq!(app.input, "newer draft");
        app.toggle_input_stash();
        app.pending_images = image("attachment only");
        app.toggle_input_stash();
        assert!(app.input.is_empty());
        assert_eq!(app.pending_images, image("attachment only"));
        app.pending_images.clear();
        app.toggle_input_stash();
        assert_eq!(app.input, "old send [image 1]");
        assert_eq!(app.pending_images, image("old"));
        app.toggle_input_stash();
        assert_eq!(app.input, "newer draft");
        assert!(
            tokio::time::timeout(Duration::from_millis(25), lines.next_line())
                .await
                .is_err()
        );
    });
}

#[test]
fn a_reload_marker_cannot_start_a_turn_before_hosted_history() {
    isolated(async {
        for provisional in [false, true] {
            let mut app = fixture();
            app.remote_session_id = None;
            app.resume_session_id = Some(SID.into());
            app.session.provider_key = Some("serverless".into());
            app.remote_provider_name = provisional.then(|| "openai".into());
            app.remote_session_facts_provisional = provisional;
            // The daemon has already mirrored the reply. The old reload hint
            // can arrive before History and there is no pending file to veto it.
            write_witness(Some(WITNESS), false);
            let directive = ReloadContext::recovery_directive(None, true, "", None).unwrap();
            assert!(!queue_reload_continuation_once(
                &mut app,
                SID,
                directive,
                "not a new submission",
            ));
            assert!(!app.reload_recovery_dispatch_pending);
            no_resend(&app);
        }
    });
}

#[test]
fn first_hosted_history_disarms_an_already_queued_reload_directive() {
    isolated(async {
        let mut app = fixture();
        app.remote_provider_name = None;
        app.remote_session_id = None;
        app.resume_session_id = Some(SID.into());
        // A cold client without a stub or runtime hint could not classify
        // the recovery before the first authenticated History arrived.
        let directive = ReloadContext::recovery_directive(None, true, "", None).unwrap();
        assert!(queue_reload_continuation_once(
            &mut app,
            SID,
            directive,
            "reload pending",
        ));
        app.queued_messages.push("review [image 1]".into());
        app.queued_images = image("queued");
        write_witness(Some(WITNESS), false);
        let mut remote = RemoteConnection::dummy();
        let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
        handle_server_event(&mut app, history(), &mut remote);
        remote::process_remote_followups(&mut app, &mut remote).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(30), lines.next_line())
                .await
                .is_err(),
            "a reload marker is not permission to start a hosted turn"
        );
        no_resend(&app);
        assert_eq!(app.input, "unsubmitted draft");
        app.input.clear();
        assert!(app.recall_hosted_draft());
        assert_eq!(app.input, "review [image 1]");
        assert_eq!(app.pending_images, image("queued"));
    });
}

#[test]
fn hot_reload_holds_modern_queues_even_after_a_terminal_receipt() {
    isolated(async {
        for known in [true, false] {
            let _runtime = known
                .then(|| crate::env::EnvVarGuard::set("JCODE_SERVERLESS_RUNTIME", "serverless"));
            let _fast = crate::env::EnvVarGuard::set("JCODE_RELOAD_FAST_START", "1");
            let mut original = fixture();
            original.hold_hosted_input("held".into(), vec![]);
            original.queued_commands.push("/review".into());
            original.queued_messages.push("queued [image 1]".into());
            original.queued_images = image("queued");
            original.save_input_for_reload(SID);
            write_witness(Some(WITNESS), false);
            let mut app = tokio::task::block_in_place(|| App::new_for_remote(Some(SID.into())));
            if known {
                assert!(!app.auto_server_reload);
                no_resend(&app);
            } else {
                // The second bootstrap must preserve both the review decision
                // and the pre-existing, separately numbered manual draft.
                assert!(app.reload_input_unclassified);
                app.save_input_for_reload(SID);
                app = tokio::task::block_in_place(|| App::new_for_remote(Some(SID.into())));
            }
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            handle_server_event(&mut app, history(), &mut remote);
            remote::process_remote_followups(&mut app, &mut remote).await;
            no_resend(&app);
            assert_eq!(app.input, "unsubmitted draft");
            for text in ["held", "/review", "queued [image 1]"] {
                app.input.clear();
                assert!(app.recall_hosted_draft());
                assert_eq!(app.input, text);
            }
            assert_eq!(app.pending_images, image("queued"));
            assert!(!app.has_hosted_draft());
            assert!(
                tokio::time::timeout(Duration::from_millis(20), lines.next_line())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn both_drains_reject_a_late_reload_reminder_after_recovery() {
    isolated(async {
        for tick in [true, false] {
            let mut app = fixture();
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            handle_server_event(&mut app, history(), &mut remote);
            app.hidden_queued_system_messages
                .push("reload reminder".into());
            app.reload_recovery_dispatch_pending = true;
            write_witness(Some(WITNESS), false);
            if tick {
                remote::handle_tick(&mut app, &mut remote).await;
            } else {
                remote::process_remote_followups(&mut app, &mut remote).await;
            }
            no_resend(&app);
            assert!(!app.reload_recovery_dispatch_pending);
            while let Ok(Ok(Some(line))) =
                tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await
            {
                assert!(matches!(
                    serde_json::from_str::<Request>(&line).unwrap(),
                    Request::AccountUsage { .. }
                ));
            }
        }
    });
}

#[test]
fn first_history_classifies_an_unlabelled_legacy_reload_before_dispatch() {
    isolated(async {
        for provider in ["openai", "serverless"] {
            let mut app = fixture();
            app.remote_provider_name = None;
            assert!(!app.hosted_input_guard());
            let file = crate::storage::jcode_dir()
                .unwrap()
                .join(format!("client-input-{SID}"));
            std::fs::write(file, json!({
                "input":"old prompt", "submit_on_restore":true, "rate_limit_reset_in_ms":0,
                "queued_messages":["old continuation"], "hidden_queued_system_messages":["hidden"]
            }).to_string()).unwrap();
            app.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
            // Another reload before attach must not silently upgrade the
            // ambiguous snapshot into a safe queue or lose a local retry.
            app.save_input_for_reload(SID);
            let mut app = fixture();
            app.remote_provider_name = None;
            app.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
            let mut remote = RemoteConnection::dummy();
            let mut lines = BufReader::new(remote.take_dummy_peer().unwrap()).lines();
            let mut bootstrap = history();
            let ServerEvent::History { provider_name, .. } = &mut bootstrap else {
                unreachable!()
            };
            *provider_name = Some(provider.into());
            handle_server_event(&mut app, bootstrap, &mut remote);
            remote::process_remote_followups(&mut app, &mut remote).await;
            let line = tokio::time::timeout(Duration::from_millis(50), lines.next_line()).await;
            if provider == "serverless" {
                assert!(line.is_err(), "the legacy send may already have run");
                no_resend(&app);
                assert_eq!(app.input, "old prompt");
                assert!(app.has_hosted_draft());
            } else {
                let sent = line.unwrap().unwrap().unwrap();
                assert!(
                    matches!(serde_json::from_str::<Request>(&sent).unwrap(), Request::Message { content, .. } if content == "old prompt")
                );
                assert_eq!(app.queued_messages, ["old continuation"]);
            }
        }
    });
}

#[test]
fn clearing_a_draft_with_esc_leaves_undo_slots_but_allows_manual_review() {
    isolated(async {
        let mut app = fixture();
        app.input = "newer [image 1]".into();
        app.pending_images = image("newer");
        app.hold_hosted_input("old [image 1]".into(), image("old"));
        crate::tui::app::input::clear_input_for_escape(&mut app);
        app.toggle_input_stash();
        assert_eq!(app.input, "old [image 2]");
        assert_eq!(app.pending_images[1].1, "old");
        assert_eq!(app.detached_images[&0].1, "newer");
        no_resend(&app);
    });
}

#[test]
fn disconnect_and_idle_history_do_not_replay_any_dispatched_shape() {
    isolated(async {
        for (system, retry, hidden_only) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let mut app = fixture();
            app.toggle_input_stash();
            let mut first = RemoteConnection::dummy();
            first.mark_history_loaded();
            first.set_session_id(SID.into());
            let mut sent = BufReader::new(first.take_dummy_peer().unwrap()).lines();
            let text = if hidden_only { "" } else { "earlier [image 1]" };
            let images = if hidden_only {
                vec![]
            } else {
                image("earlier")
            };
            let id = remote::begin_remote_send(
                &mut app,
                &mut first,
                text.into(),
                images,
                system,
                Some("hidden delivery token".into()),
                retry,
                0,
            )
            .await
            .unwrap();
            let line = tokio::time::timeout(Duration::from_secs(2), sent.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(
                matches!(serde_json::from_str::<Request>(&line).unwrap(), Request::Message { id: sent, content, .. } if sent == id && content == text)
            );
            app.input = "newer [image 1]".into();
            app.pending_images = image("newer");
            app.cursor_pos = 2;
            // A stale deadline must not override ownership of a live request.
            if retry {
                app.rate_limit_reset = Some(Instant::now());
            }
            remote::handle_disconnect(&mut app, &mut RemoteRunState::default(), None);
            no_resend(&app);
            let mut fresh = RemoteConnection::dummy();
            fresh.set_session_id(SID.into());
            let mut lines = BufReader::new(fresh.take_dummy_peer().unwrap()).lines();
            handle_server_event(&mut app, history(), &mut fresh);
            assert!(fresh.has_loaded_history());
            remote::process_remote_followups(&mut app, &mut fresh).await;
            assert!(!remote::dispatch_due_remote_retry(&mut app, &mut fresh).await);
            assert_eq!(app.input, "newer [image 1]");
            assert_eq!(app.cursor_pos, 2);
            assert_eq!(app.pending_images, image("newer"));
            assert_eq!(app.has_hosted_draft(), !hidden_only);
            assert!(!app.recall_hosted_draft());
            app.input.clear();
            app.pending_images.clear();
            app.remote_session_id = Some(OTHER.into());
            assert!(!app.recall_hosted_draft());
            app.remote_session_id = Some(SID.into());
            if !hidden_only {
                let recall = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
                handle_remote_key_event(&mut app, recall, &mut fresh)
                    .await
                    .unwrap();
                assert_eq!(app.input, text);
                assert_eq!(app.pending_images, image("earlier"));
                assert!(!app.has_hosted_draft());
                app.input.clear();
                app.pending_images.clear();
            }
            app.toggle_input_stash();
            assert_eq!(
                app.input, "unsubmitted draft",
                "the original Ctrl+S stash is separate"
            );
            no_resend(&app);
            assert!(
                tokio::time::timeout(Duration::from_millis(25), lines.next_line())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn simultaneous_hosted_reload_only_consumes_one_copy_of_a_draft() {
    isolated(async {
        let mut app = fixture();
        app.hold_hosted_input("held".into(), image(&"x".repeat(256 * 1024)));
        app.save_input_for_reload(SID);
        let gate = std::sync::Barrier::new(2);
        let take = || {
            gate.wait();
            App::restore_input_for_reload(SID)
                .and_then(|input| input.hosted_drafts)
                .map_or(0, |drafts| drafts.len())
        };
        let taken = std::thread::scope(|scope| {
            let other = scope.spawn(take);
            take() + other.join().unwrap()
        });
        assert_eq!(taken, 1);
        assert!(App::restore_input_for_reload(SID).is_none());
    });
}

#[test]
fn saved_held_inputs_are_not_startup_prompts_or_part_of_the_unsent_queue() {
    isolated(async {
        for (system, retry) in [(false, false), (true, false), (true, true)] {
            let mut app = fixture();
            app.rate_limit_pending_message = Some(pending(system, retry));
            app.current_message_id = Some(7);
            app.pending_images = image("newer");
            for (id, label) in [(21, "acknowledged"), (22, "unacknowledged")] {
                app.track_pending_soft_interrupt_with_images(
                    id,
                    "same [image 1]".into(),
                    image(label),
                );
            }
            assert!(app.acknowledge_pending_soft_interrupt(21));
            app.interleave_message = Some("local [image 1]".into());
            app.interleave_images = image("local");
            app.queued_messages = vec!["waiting [image 1]".into()];
            app.queued_images = image("waiting");
            app.save_input_for_reload(SID);
            let file = crate::storage::jcode_dir()
                .unwrap()
                .join(format!("client-input-{SID}"));
            let saved = std::fs::read_to_string(&file).unwrap();
            assert!(!saved.contains("hidden delivery token"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&file).unwrap().permissions().mode() & 0o077,
                    0
                );
            }
            let mut restored = fixture();
            restored.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
            assert!(!file.exists());
            assert_eq!(restored.input, "unsubmitted draft");
            assert_eq!(restored.cursor_pos, 3);
            assert_eq!(restored.pending_images, image("newer"));
            assert_eq!(
                restored.queued_messages,
                ["local [image 1]", "waiting [image 2]"]
            );
            assert_eq!(
                restored.queued_images,
                [image("local"), image("waiting")].concat()
            );
            restored.queued_messages.clear();
            restored.queued_images.clear();
            no_resend(&restored);
            restored.input.clear();
            restored.pending_images.clear();
            // A second reload after the original request slot was cleared
            // must preserve the manual copies exactly once, not resurrect it.
            restored.save_input_for_reload(SID);
            let mut again = fixture();
            again.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
            for (text, label) in [
                ("earlier [image 1]", "earlier"),
                ("same [image 1]", "acknowledged"),
                ("same [image 1]", "unacknowledged"),
            ] {
                assert!(again.recall_hosted_draft());
                assert_eq!(again.input, text);
                assert_eq!(again.pending_images, image(label));
                again.input.clear();
                again.pending_images.clear();
            }
            assert!(!again.recall_hosted_draft());
            no_resend(&again);
        }
    });
}

#[test]
fn legacy_hosted_reload_is_not_a_fresh_headed_submit() {
    isolated(async {
        let mut app = fixture();
        app.remote_provider_name = None;
        app.session.provider_key = Some("serverless".into());
        let file = crate::storage::jcode_dir()
            .unwrap()
            .join(format!("client-input-{SID}"));
        std::fs::write(file, json!({
            "input":"old prompt", "submit_on_restore":true, "rate_limit_reset_in_ms":0,
            "queued_messages":["possibly already sent"], "hidden_queued_system_messages":["old reminder"],
            "pending_soft_interrupt_resend":["interleave"]
        }).to_string()).unwrap();
        app.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
        assert_eq!(app.input, "old prompt");
        no_resend(&app);
        app.remote_provider_name = Some("serverless".into());
        app.input.clear();
        assert!(app.recall_hosted_draft());
        assert_eq!(app.input, "interleave\n\npossibly already sent");
        App::save_startup_submission_for_session(SID, "fresh".into(), vec![]);
        app.apply_restored_reload_input(App::restore_input_for_reload(SID).unwrap());
        assert!(app.submit_input_on_startup);
        assert_eq!(app.input, "fresh");
    });
}

#[test]
fn failed_writes_and_stall_cancel_never_requeue_a_hosted_attempt() {
    isolated(async {
        let mut failed = RemoteConnection::dummy();
        failed.mark_history_loaded();
        drop(failed.take_dummy_peer());
        for (tick, hidden_only) in [(false, false), (true, false), (true, true)] {
            let mut queued = fixture();
            if !hidden_only {
                queued.queued_messages.push("earlier [image 1]".into());
                queued.queued_images = image("earlier");
            }
            queued
                .hidden_queued_system_messages
                .push("hidden delivery token".into());
            if tick {
                remote::handle_tick(&mut queued, &mut failed).await;
            } else {
                remote::process_remote_followups(&mut queued, &mut failed).await;
            }
            no_resend(&queued);
            assert_eq!(queued.has_hosted_draft(), !hidden_only);
        }
        let mut timer = fixture();
        timer.rate_limit_pending_message = Some(pending(false, true));
        timer.rate_limit_reset = Some(Instant::now());
        assert!(remote::dispatch_due_remote_retry(&mut timer, &mut failed).await);
        no_resend(&timer);
        assert!(timer.has_hosted_draft());
        let mut stalled = fixture();
        stalled.is_processing = true;
        stalled.current_message_id = Some(15);
        stalled.last_stream_activity =
            Some(Instant::now() - remote::stall_timeout() - Duration::from_secs(2));
        stalled.rate_limit_pending_message = Some(pending(true, false));
        remote::detect_and_cancel_stall(&mut stalled, &mut RemoteConnection::dummy()).await;
        no_resend(&stalled);
        assert!(stalled.has_hosted_draft());
        assert!(!stalled.is_processing);
    });
}

#[test]
fn hosted_interleave_daemon_ack_does_not_prove_gateway_injection() {
    isolated(async {
        let mut app = fixture();
        app.track_pending_soft_interrupt_with_images(3, "review [image 1]".into(), image("3"));
        assert!(app.acknowledge_pending_soft_interrupt(3));
        app.soft_interrupt_recovery = Some((7, Instant::now()));
        assert!(app.finish_soft_interrupt_recovery(7, &[], &[soft_interrupt_client_id(3)]));
        no_resend(&app);
        app.input.clear();
        assert!(app.recall_hosted_draft());
        assert_eq!(app.input, "review [image 1]");
        assert_eq!(app.pending_images, image("3"));
        assert!(!app.has_hosted_draft());
    });
}

#[test]
fn hosted_interleave_requires_positive_cancellation_before_requeue() {
    isolated(async {
        let mut app = fixture();
        for id in [3, 4] {
            app.track_pending_soft_interrupt_with_images(
                id,
                "same [image 1]".into(),
                image(&id.to_string()),
            );
        }
        app.soft_interrupt_recovery = Some((7, Instant::now()));
        assert!(app.finish_soft_interrupt_recovery(
            7,
            &[soft_interrupt_client_id(4)],
            &[soft_interrupt_client_id(3)]
        ));
        assert_eq!(app.queued_messages, ["same [image 1]"]);
        assert_eq!(app.queued_images, image("4"));
        app.input.clear();
        assert!(app.recall_hosted_draft());
        assert_eq!(app.pending_images, image("3"));
        let mut lost = fixture();
        lost.track_pending_soft_interrupt(9, "may be running".into());
        remote::handle_disconnect(&mut lost, &mut RemoteRunState::default(), None);
        no_resend(&lost);
        assert!(lost.has_hosted_draft());
    });
}
