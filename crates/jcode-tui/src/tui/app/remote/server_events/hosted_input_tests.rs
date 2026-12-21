//! A successful daemon write may outlive the TUI, even when it came from the
//! queue or was an interleave. No new Message is needed to restore the result.
use super::*;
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
    assert!(app.queued_messages.is_empty());
    assert!(app.queued_images.is_empty());
    assert!(app.hidden_queued_system_messages.is_empty());
    assert!(app.pending_soft_interrupts.is_empty());
    assert!(app.pending_soft_interrupt_requests.is_empty());
    assert!(app.pending_soft_interrupt_images.is_empty());
    assert!(app.sent_soft_interrupts.is_empty());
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
            handle_server_event(&mut app, ServerEvent::Error {
                id,
                message: "hosted turn outcome unknown: Could not verify this session's last serverless turn.".into(),
                retry_after_secs: Some(0),
            }, &mut remote);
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
        let mut queued = fixture();
        queued.queued_messages.push("earlier [image 1]".into());
        queued.queued_images = image("earlier");
        queued
            .hidden_queued_system_messages
            .push("hidden delivery token".into());
        remote::process_remote_followups(&mut queued, &mut failed).await;
        no_resend(&queued);
        assert!(queued.has_hosted_draft());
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
