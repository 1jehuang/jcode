use super::rewind_checkpoint::{checkpoint_remote, rewind_result};
use super::rewind_recovery::empty_history;
use super::*;
use crate::protocol::{RewindMode, ServerEvent};
use tokio::io::AsyncBufReadExt;

fn client() -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("rewind-boundary".into());
    app
}

#[test]
fn rewind_preserves_model_setup_prompts_without_replaying_them() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for mode in [
        RewindMode::ConversationOnly,
        RewindMode::ConversationAndFiles,
        RewindMode::FilesOnly,
    ] {
        for login in [false, true] {
            let mut app = client();
            app.auto_poke_incomplete_todos = false;
            app.remote_model_switch_in_flight = !login;
            app.auth_catalog_refresh_pending = login;
            crate::tui::app::input::handle_text_paste(
                &mut app,
                "first 日本語\nsecond\nthird\nfourth\nfifth\nsixth".into(),
            );
            crate::tui::app::input::insert_input_text(&mut app, " literal [image 1] ");
            crate::tui::app::input_images::attach_image(
                &mut app,
                "image/png".into(),
                "held-image".into(),
            );
            let held = app.input_draft_snapshot();
            let prepared = crate::tui::app::input::take_prepared_input(&mut app);
            crate::tui::app::input::insert_input_text(&mut app, "new current draft");
            let current = app.input_draft_snapshot();
            rt.block_on(async {
                let mut remote = checkpoint_remote();
                let _peer = remote.take_dummy_peer().unwrap();
                remote.mark_history_loaded();
                crate::tui::app::remote::submit_prepared_remote_input(
                    &mut app,
                    &mut remote,
                    prepared,
                )
                .await
                .unwrap();
                assert!(app.pending_prompt_after_model_switch.is_some());
                crate::tui::app::rewind::restore_remote(
                    &mut app,
                    &mut remote,
                    "stable".into(),
                    mode,
                )
                .await;
                let id = app.rewind_ui.restore_request.as_ref().unwrap().0;
                if mode.restores_conversation() {
                    app.handle_server_event(empty_history(id, "rewind-boundary"), &mut remote);
                }
                app.handle_server_event(
                    ServerEvent::RewindComplete {
                        id,
                        session_id: "rewind-boundary".into(),
                        result: rewind_result(mode),
                    },
                    &mut remote,
                );
                assert!(app.rewind_ui.restore_request.is_none());
                if mode.restores_conversation() {
                    app.remote_model_switch_in_flight = false;
                    app.auth_catalog_refresh_pending = false;
                    remote.mark_history_loaded();
                    crate::tui::app::remote::process_remote_followups(&mut app, &mut remote).await;
                    assert!(
                        !app.is_processing,
                        "old held prompt ran after conversation restore"
                    );
                    assert!(app.rate_limit_pending_message.is_none());
                    assert!(app.pending_prompt_after_model_switch.is_none());
                    assert!(app.input_undo_stack.contains(&held));
                    assert!(app.input_undo_stack.contains(&current));
                } else {
                    assert!(app.pending_prompt_after_model_switch.is_some());
                    assert_eq!(app.input_draft_snapshot(), current);
                }
            });
        }
    }
}

#[test]
fn rewind_native_ssh_uses_host_checkpoints_and_immutable_ids() {
    if crate::tui::app::commands_dispatch::ssh_test_runs_in_child(
        "rewind_native_ssh_uses_host_checkpoints_and_immutable_ids",
    ) {
        return;
    }
    crate::env::set_var("JCODE_GLOBAL_HOME", std::env::var("JCODE_HOME").unwrap());
    assert!(crate::tui::is_ssh_remote());
    let mut app = client();
    app.session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "LAPTOP_PRIVATE_CHECKPOINT".into(),
            cache_control: None,
        }],
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut remote = checkpoint_remote();
        remote.mark_history_loaded();
        let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        app.input = "/rewind".into();
        app.cursor_pos = app.input.len();
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["type"], "list_rewind_checkpoints");
        app.handle_server_event(
            ServerEvent::RewindCheckpoints {
                id: request["id"].as_u64().unwrap(),
                session_id: "rewind-boundary".into(),
                checkpoints: vec![crate::protocol::RewindCheckpoint {
                    id: "host-immutable-target".into(),
                    target_kind: crate::protocol::RewindTargetKind::UserPrompt,
                    message_index: 982,
                    prompt: "host checkpoint".into(),
                    timestamp: None,
                    can_restore_files: true,
                    changed_file_count: 2,
                }],
            },
            &mut remote,
        );
        let text = crate::tui::dialog::tests::screen(app.dialog.as_ref().unwrap(), 90, 14);
        assert!(text.contains("host checkpoint"));
        assert!(!text.contains("LAPTOP_PRIVATE_CHECKPOINT"));
        for key in [KeyCode::Up, KeyCode::Enter, KeyCode::Char('2')] {
            app.handle_remote_key(key, KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
        }
        line.clear();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let restore: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(restore["type"], "rewind_checkpoint");
        assert_eq!(restore["checkpoint_id"], "host-immutable-target");
        assert_eq!(restore["mode"], "conversation_only");
    });
}

#[test]
fn rewind_dialog_command_with_images_preserves_the_complete_local_and_remote_draft() {
    for connected in [true, false] {
        let mut app = if connected {
            client()
        } else {
            create_test_app()
        };
        app.input = "/rewind ".into();
        app.cursor_pos = app.input.len();
        crate::tui::app::input_images::attach_image(
            &mut app,
            "image/png".into(),
            "draft-image".into(),
        );
        assert_eq!(app.input.split_whitespace().next(), Some("/rewind"));
        let before = app.input_draft_snapshot();
        if connected {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let mut remote = checkpoint_remote();
                remote.mark_history_loaded();
                app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                    .await
                    .unwrap();
            });
        } else {
            app.submit_input();
        }
        assert_eq!(app.input_draft_snapshot(), before);
        assert!(app.dialog.is_none());
    }
}

#[test]
fn rewind_foreign_history_and_early_completion_cannot_replace_draft_or_dispatch_queue() {
    let mut app = client();
    app.push_display_message(DisplayMessage::user("visible future"));
    app.input = "new draft".into();
    app.queued_messages.push("queued human intent".into());
    let before = app.input_draft_snapshot();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut remote = checkpoint_remote();
        remote.mark_history_loaded();
        let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        crate::tui::app::rewind::restore_remote(
            &mut app,
            &mut remote,
            "stable".into(),
            RewindMode::ConversationOnly,
        )
        .await;
        let id = app.rewind_ui.restore_request.as_ref().unwrap().0;
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        app.handle_server_event(empty_history(id + 1, "rewind-boundary"), &mut remote);
        app.handle_server_event(
            ServerEvent::RewindComplete {
                id,
                session_id: "rewind-boundary".into(),
                result: rewind_result(RewindMode::ConversationOnly),
            },
            &mut remote,
        );
        assert_eq!(app.input_draft_snapshot(), before);
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content == "visible future")
        );
        assert_eq!(app.queued_messages, ["queued human intent"]);
        assert!(!remote.has_loaded_history());
        app.handle_server_event(empty_history(id, "rewind-boundary"), &mut remote);
        assert!(
            !app.display_messages()
                .iter()
                .any(|m| m.content == "visible future")
        );
        assert!(app.rewind_ui.restore_request.is_some());
        assert!(app.queued_messages.is_empty());
        crate::tui::app::remote::process_remote_followups(&mut app, &mut remote).await;
        line.clear();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), reader.read_line(&mut line))
                .await
                .is_err()
        );
        app.handle_server_event(
            ServerEvent::RewindComplete {
                id,
                session_id: "rewind-boundary".into(),
                result: rewind_result(RewindMode::ConversationOnly),
            },
            &mut remote,
        );
        assert!(app.rewind_ui.restore_request.is_none());
        assert_eq!(app.input, "original 日本語\nsecond line");
    });
}

#[test]
fn rewind_scoped_control_aliases_do_not_acknowledge_the_request() {
    for error in [false, true] {
        let mut app = client();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut remote = checkpoint_remote();
            remote.mark_history_loaded();
            crate::tui::app::rewind::restore_remote(
                &mut app,
                &mut remote,
                "stable".into(),
                RewindMode::ConversationOnly,
            )
            .await;
            let id = app.rewind_ui.restore_request.as_ref().unwrap().0;
            app.handle_server_event(empty_history(id, "rewind-boundary"), &mut remote);
            let identity = crate::protocol::TurnIdentity {
                runtime_generation: "observer-runtime".into(),
                turn_id: 77,
            };
            app.handle_server_event(
                ServerEvent::TurnState {
                    session_id: "rewind-boundary".into(),
                    runtime_generation: identity.runtime_generation.clone(),
                    turn_id: Some(77),
                    latest_turn_id: 77,
                },
                &mut remote,
            );
            app.handle_server_event(
                ServerEvent::TurnStarted {
                    identity: identity.clone(),
                },
                &mut remote,
            );
            let event = if error {
                ServerEvent::Error {
                    id,
                    message: "observer failure".into(),
                    retry_after_secs: None,
                }
            } else {
                ServerEvent::RewindComplete {
                    id,
                    session_id: "rewind-boundary".into(),
                    result: rewind_result(RewindMode::ConversationOnly),
                }
            };
            app.handle_server_event(
                ServerEvent::TurnEvent {
                    identity,
                    event: Box::new(event),
                },
                &mut remote,
            );
            assert!(app.rewind_ui.restore_request.is_some());
            assert_ne!(app.input, "original 日本語\nsecond line");
            app.handle_server_event(
                ServerEvent::RewindComplete {
                    id,
                    session_id: "rewind-boundary".into(),
                    result: rewind_result(RewindMode::ConversationOnly),
                },
                &mut remote,
            );
            assert!(app.rewind_ui.restore_request.is_none());
        });
    }
}

#[test]
fn rewind_disconnect_preserves_pending_payloads_as_drafts_without_automatic_replay() {
    let mut app = client();
    app.handle_paste("one\ntwo\nthree\nfour\nfive".into());
    crate::tui::app::input_images::attach_image(&mut app, "image/png".into(), "held-image".into());
    let prepared = crate::tui::app::input::take_prepared_input(&mut app);
    let expected = (prepared.expanded.clone(), prepared.images.clone());
    app.last_submitted_draft = Some((Some(99), prepared));
    app.input = "current literal [image 1]".into();
    app.cursor_pos = 7;
    let before = app.input_draft_snapshot();
    app.queued_messages.push("queued human intent".into());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut remote = checkpoint_remote();
        remote.mark_history_loaded();
        crate::tui::app::rewind::restore_remote(
            &mut app,
            &mut remote,
            "stable".into(),
            RewindMode::ConversationOnly,
        )
        .await;
        let mut state = crate::tui::app::remote::RemoteRunState::default();
        crate::tui::app::remote::handle_disconnect(&mut app, &mut state, None);
        assert!(app.rewind_ui.restore_request.is_none());
        assert!(app.queued_messages.is_empty());
        assert!(!app.pending_queued_dispatch && !app.pending_turn && !app.submit_input_on_startup);
        assert_eq!(app.input_draft_snapshot(), before);
        app.undo_input_change();
        assert_eq!(app.input, "queued human intent");
        app.undo_input_change();
        let recovered = crate::tui::app::input::take_prepared_input(&mut app);
        assert_eq!((recovered.expanded, recovered.images), expected);
    });
}

#[test]
fn rewind_restored_image_prompts_keep_routing_when_the_text_starts_like_a_command() {
    for text in ["!echo must stay a prompt", "/clear", "/rewind"] {
        let mut app = client();
        let mut result = rewind_result(RewindMode::ConversationOnly);
        result.prompt = text.into();
        result.images = vec![("image/png".into(), "original-image".into())];
        app.finish_checkpoint_rewind(result);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut remote = checkpoint_remote();
            remote.mark_history_loaded();
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["type"], "message");
            assert_eq!(request["content"], text);
            assert_eq!(
                request["images"],
                serde_json::json!([["image/png", "original-image"]])
            );
        });
    }
}

#[test]
fn peer_rewind_preserves_held_prompts_and_refreshes_loaded_history() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for hold in ["history", "model", "login"] {
        let mut app = client();
        app.auto_poke_incomplete_todos = false;
        app.remote_model_switch_in_flight = hold == "model";
        app.auth_catalog_refresh_pending = hold == "login";
        crate::tui::app::input::insert_input_text(&mut app, "held private draft");
        crate::tui::app::input_images::attach_image(
            &mut app,
            "image/png".into(),
            "held-image".into(),
        );
        let held = app.input_draft_snapshot();
        let prepared = crate::tui::app::input::take_prepared_input(&mut app);
        crate::tui::app::input::insert_input_text(&mut app, "current draft");
        let current = app.input_draft_snapshot();
        rt.block_on(async {
            let mut remote = checkpoint_remote();
            let _peer = remote.take_dummy_peer().unwrap();
            if hold != "history" {
                remote.mark_history_loaded();
            }
            crate::tui::app::remote::submit_prepared_remote_input(&mut app, &mut remote, prepared)
                .await
                .unwrap();
            assert!(
                app.pending_prompt_after_model_switch.is_some()
                    || app.pending_prompt_before_history.is_some()
            );
            for session in ["different-session", "rewind-boundary"] {
                let event: ServerEvent = serde_json::from_value(
                    serde_json::json!({"type":"conversation_replaced","session_id":session}),
                )
                .unwrap();
                app.handle_server_event(event, &mut remote);
                if session == "different-session" {
                    assert!(
                        app.pending_prompt_after_model_switch.is_some()
                            || app.pending_prompt_before_history.is_some()
                    );
                    assert!(!app.idle_hibernation.history_reload_needed);
                }
            }
            assert!(app.pending_prompt_after_model_switch.is_none());
            assert!(app.pending_prompt_before_history.is_none());
            assert!(app.idle_hibernation.history_reload_needed);
            assert!(app.input_undo_stack.contains(&held));
            assert!(app.input_undo_stack.contains(&current));
            assert_eq!(app.input_draft_snapshot(), current);
            app.remote_model_switch_in_flight = false;
            app.auth_catalog_refresh_pending = false;
            crate::tui::app::remote::process_remote_followups(&mut app, &mut remote).await;
            assert!(!app.is_processing);
            let next = crate::tui::app::input::take_prepared_input(&mut app);
            crate::tui::app::remote::submit_prepared_remote_input(&mut app, &mut remote, next)
                .await
                .unwrap();
            assert!(
                !app.is_processing,
                "new input must wait for replacement history"
            );
            assert_eq!(app.input_draft_snapshot(), current);
            app.push_display_message(DisplayMessage::user("discarded conversation"));
            app.handle_server_event(empty_history(101, "rewind-boundary"), &mut remote);
            assert!(
                !app.display_messages
                    .iter()
                    .any(|message| message.content.contains("discarded conversation"))
            );
            assert!(!app.idle_hibernation.history_reload_needed);
            crate::tui::app::remote::process_remote_followups(&mut app, &mut remote).await;
            assert!(!app.is_processing);
            assert!(app.pending_prompt_after_model_switch.is_none());
            assert!(app.pending_prompt_before_history.is_none());
            assert_eq!(app.input_draft_snapshot(), current);
        });
    }
}

#[test]
fn checkpoint_dialog_survives_master_queue_frame_layout() {
    for queued in [false, true] {
        let mut app = client();
        if queued {
            app.queued_messages.push("next task".into());
        }
        app.dialog = Some(crate::tui::dialog::Dialog::rewind_loading());
        app.apply_rewind_checkpoints(vec![crate::protocol::RewindCheckpoint {
            id: "render-checkpoint".into(),
            target_kind: Default::default(),
            message_index: 1,
            prompt: "rendered rewind checkpoint".into(),
            timestamp: None,
            can_restore_files: false,
            changed_file_count: 0,
        }]);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(
            rendered.contains("rendered rewind checkpoint"),
            "checkpoint picker missing from actual frame, queued={queued}: {rendered}"
        );
    }
}
