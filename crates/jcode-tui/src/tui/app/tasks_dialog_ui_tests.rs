use super::*;

#[test]
fn live_tasks_down_opens_dialog_through_actual_input_and_rendering() {
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let mut app = create_test_app();
    app.is_remote = true;
    app.set_remote_prompt_history_session("tasks-dialog-owner");
    app.upsert_running_background_task("bg-task-dialog".into(), "sleep 40".into(), None);
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    app.queued_messages.push("queued-beside-tasks".into());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 28)).unwrap();
    let screen = render_and_snap(&app, &mut terminal);
    assert!(screen.contains("Background tasks"), "{screen}");
    assert!(screen.contains("sleep 40"), "{screen}");
    assert!(screen.contains("queued-beside-tasks"), "{screen}");
    assert_eq!(app.queued_messages, ["queued-beside-tasks"]);
}

fn task_app() -> App {
    let mut app = create_test_app();
    app.is_remote = true;
    app.onboarding_startup_checked = true;
    app.set_remote_prompt_history_session("tasks-owner");
    app.upsert_running_background_task("tasks-shell".into(), "test command".into(), None);
    app
}

fn task_screen(app: &App) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
    render_and_snap(app, &mut terminal)
}

#[test]
fn tasks_dialog_pill_preserves_other_input_owners_and_repaints_selection() {
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let mut app = task_app();
    app.force_full_repaint = false;
    assert!(app.handle_task_pill_key(KeyCode::Down, KeyModifiers::NONE));
    assert!(app.force_full_repaint);
    assert!(task_screen(&app).contains("› 1 shell"));
    app.handle_key(KeyCode::Char('z'), KeyModifiers::NONE)
        .unwrap();
    assert_eq!(app.input, "z");
    assert!(!app.tasks_pill_selected());
    for owner in 0..5 {
        let mut app = task_app();
        match owner {
            0 => app.input = "draft".into(),
            1 => app.auto_scroll_paused = true,
            2 => app.copy_selection_mode = true,
            3 => app.diff_pane_focus = true,
            _ => {
                app.pending_history_anchor = Some(HistoryScrollAnchor {
                    lines_from_bottom: 1,
                    base_total: 1,
                })
            }
        }
        assert!(
            !app.handle_task_pill_key(KeyCode::Down, KeyModifiers::NONE),
            "owner={owner}"
        );
        assert!(app.dialog.is_none());
    }
    let mut app = task_app();
    for modifier in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SHIFT,
    ] {
        assert!(!app.handle_task_pill_key(KeyCode::Down, modifier));
    }
    app.handle_key(KeyCode::Down, KeyModifiers::NONE).unwrap();
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(!app.tasks_pill_selected());
    assert!(app.dialog.is_none());
}

#[test]
fn tasks_dialog_mouse_capture_survives_escape_and_paste_restores_composer() {
    let mut app = task_app();
    app.input = "saved ".into();
    app.cursor_pos = app.input.len();
    app.open_tasks_dialog();
    let mouse = |kind| MouseEvent {
        kind,
        column: 8,
        row: 3,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!app.handle_mouse_event(mouse(MouseEventKind::Down(MouseButton::Left))));
    assert!(app.copy_selection_anchor.is_none());
    app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
    assert!(app.dialog.is_none());
    assert!(!app.handle_mouse_event(mouse(MouseEventKind::Drag(MouseButton::Left))));
    assert!(app.copy_selection_anchor.is_none());
    assert!(!app.handle_mouse_event(mouse(MouseEventKind::Up(MouseButton::Left))));
    assert!(!app.handle_dialog_mouse(mouse(MouseEventKind::Down(MouseButton::Left))));
    app.open_tasks_dialog();
    app.handle_paste("new text".into());
    assert!(app.dialog.is_none());
    assert_eq!(app.input, "saved new text");
}

#[test]
fn tasks_dialog_refresh_and_session_identity_keep_the_right_owner() {
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let mut app = task_app();
    app.open_tasks_dialog();
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(task_screen(&app).contains("test command"));
    app.finish_background_task(
        "tasks-shell".into(),
        "test command".into(),
        crate::tui::BackgroundTaskRowStatus::Completed,
    );
    std::thread::sleep(Duration::from_millis(1050));
    assert!(app.refresh_tasks_dialog());
    assert!(task_screen(&app).contains("✔ done"));
    app.set_remote_prompt_history_session("tasks-owner");
    assert!(app.dialog.is_some());
    app.set_remote_prompt_history_session("another-owner");
    assert!(app.dialog.is_none());
}

async fn task_request(
    reader: &mut tokio::io::BufReader<crate::transport::Stream>,
) -> serde_json::Value {
    use tokio::io::AsyncBufReadExt;
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        serde_json::from_str(&line).unwrap()
    })
    .await
    .unwrap()
}

fn task_observer_turn(
    app: &mut App,
    remote: &mut crate::tui::backend::RemoteConnection,
) -> crate::protocol::TurnIdentity {
    let identity = crate::protocol::TurnIdentity {
        runtime_generation: "tasks-runtime".into(),
        turn_id: 77,
    };
    app.handle_server_event(
        crate::protocol::ServerEvent::TurnState {
            session_id: "tasks-owner".into(),
            runtime_generation: identity.runtime_generation.clone(),
            turn_id: Some(identity.turn_id),
            latest_turn_id: identity.turn_id,
        },
        remote,
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::TurnStarted {
            identity: identity.clone(),
        },
        remote,
    );
    identity
}

#[test]
fn tasks_dialog_stop_shell_wire_ack_and_late_results_do_not_settle_a_turn() {
    let _render_lock = crate::tui::ui::render_state_test_lock();
    for context in ["legacy_owned", "scoped_owned", "scoped_observer"] {
        for outcome in ["done", "error", "runtime_command_result"] {
            let mut app = task_app();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                remote.set_session_id("tasks-owner".into());
                let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
                app.open_tasks_dialog();
                app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::CONTROL, &mut remote).await.unwrap();
                app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote).await.unwrap();
                let request = task_request(&mut reader).await;
                assert_eq!(request["type"], "runtime_command");
                assert_eq!(remote.session_id(), Some("tasks-owner"));
                assert_eq!(request["command"], "background_cancel");
                assert_eq!(request["args"], serde_json::json!(["tasks-shell"]));
                let id = request["id"].as_u64().unwrap();
                let turn = if context.starts_with("scoped") { Some(task_observer_turn(&mut app, &mut remote)) } else { None };
                let message = if context == "scoped_observer" { None } else { Some(9000) };
                app.is_processing = true;
                app.current_message_id = message;
                app.handle_server_event(crate::protocol::ServerEvent::Ack { id }, &mut remote);
                assert_eq!(app.current_message_id, message);
                app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote).await.unwrap();
                assert!(task_screen(&app).contains("Wait for the current stop request"));
                app.handle_remote_key(KeyCode::Esc, KeyModifiers::NONE, &mut remote).await.unwrap();
                app.input = "keep draft".into();
                let reply = match outcome {
                    "error" => serde_json::json!({"type":outcome,"id":id,"message":"owner rejected stop"}),
                    "runtime_command_result" => serde_json::json!({"type":outcome,"id":id,"command":"background_cancel","data":{},"message":"stopped"}),
                    _ => serde_json::json!({"type":outcome,"id":id}),
                };
                app.handle_server_event(serde_json::from_value(reply).unwrap(), &mut remote);
                assert!(app.is_processing, "{context}/{outcome}");
                assert_eq!(app.current_message_id, message);
                assert_eq!(app.remote_turn_fence.diagnostic_identity(), turn.as_ref());
                assert_eq!(app.input, "keep draft");
                assert!(app.status_notice().is_some_and(|notice| notice.contains(if outcome == "error" { "owner rejected stop" } else { "Stop requested" })), "{context}/{outcome}");
                app.input.clear();
                app.open_tasks_dialog();
                app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote).await.unwrap();
                assert!(task_request(&mut reader).await["id"].as_u64().unwrap() > id);
            });
        }
    }
}

#[test]
fn tasks_dialog_disconnect_clears_old_control_before_request_ids_restart() {
    let mut app = task_app();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.set_session_id("tasks-owner".into());
        let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        app.open_tasks_dialog();
        app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        let id = task_request(&mut reader).await["id"].as_u64().unwrap();
        let mut run = super::super::remote::RemoteRunState::default();
        super::super::remote::handle_disconnect(&mut app, &mut run, None);
        app.dialog = None;
        app.is_processing = true;
        app.current_message_id = Some(id);
        let mut fresh = crate::tui::backend::RemoteConnection::dummy();
        app.handle_server_event(crate::protocol::ServerEvent::Done { id }, &mut fresh);
        assert!(
            !app.is_processing,
            "a reused id belongs to the new turn after disconnect"
        );
    });
}

#[test]
fn tasks_dialog_agent_stop_uses_host_owner_and_open_respects_draft_guard() {
    let mut app = task_app();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        app.background_task_rows.clear();
        app.swarm_enabled = true;
        app.debug_force_inline_gallery = true;
        app.remote_swarm_members = vec![crate::protocol::SwarmMemberStatus {
            session_id: "child-agent".into(),
            friendly_name: Some("worker".into()),
            role: Some("agent".into()),
            task_label: None,
            status: "running".into(),
            detail: None,
            status_age_secs: None,
            is_headless: Some(true),
            live_attachments: None,
            report_back_to_session_id: Some("tasks-owner".into()),
            output_tail: None,
            todo_progress: None,
            todo_items: Vec::new(),
            runtime: Default::default(),
        }];
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.set_session_id("tasks-owner".into());
        let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        app.open_tasks_dialog();
        app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        let request = task_request(&mut reader).await;
        assert_eq!(request["type"], "comm_stop");
        assert_eq!(request["session_id"], "tasks-owner");
        assert_eq!(request["target_session"], "child-agent");
        assert!(request["force"].is_null());
        app.input = "unsent draft".into();
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        assert!(app.dialog.is_some(), "first Enter opens detail");
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        assert!(app.dialog.is_none());
        assert_eq!(app.input, "unsent draft");
        assert!(app.workspace_client.pending_resume_session().is_none());
        app.input.clear();
        app.open_tasks_dialog();
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
            .await
            .unwrap();
        assert_eq!(
            app.workspace_client.pending_resume_session(),
            Some("child-agent")
        );
    });
}

#[test]
fn tasks_dialog_command_keeps_images_in_local_connected_and_disconnected_paths() {
    for mode in 0..3 {
        let mut app = task_app();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            app.input = "/tasks".into();
            app.cursor_pos = app.input.len();
            app.pending_images = vec![("image/png".into(), "private-image".into())];
            let images = app.pending_images.clone();
            match mode {
                0 => {
                    app.is_remote = false;
                    app.submit_input();
                }
                1 => {
                    let mut remote = crate::tui::backend::RemoteConnection::dummy();
                    app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                        .await
                        .unwrap();
                }
                _ => {
                    super::super::remote::handle_disconnected_key(
                        &mut app,
                        KeyCode::Enter,
                        KeyModifiers::NONE,
                    )
                    .unwrap();
                }
            }
            assert_eq!(app.pending_images, images, "mode={mode}");
            assert!(app.input.contains("/tasks"), "mode={mode}: {}", app.input);
            assert!(app.dialog.is_none());
            assert!(!app.submit_input_on_startup);
        });
    }
    let mut app = task_app();
    assert!(!app.handle_tasks_command("/tasks-custom"));
    assert!(app.handle_tasks_command("/tasks extra"));
    assert!(app.dialog.is_none());
    assert!(app.handle_tasks_command("/tasks"));
    assert!(app.dialog.is_some());
    super::super::remote::handle_disconnected_key(
        &mut app,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )
    .unwrap();
    assert!(app.dialog.is_none());
    assert!(!app.should_quit);
}

#[test]
fn tasks_dialog_scoped_terminals_with_the_same_number_do_not_acknowledge_stop() {
    let _render_lock = crate::tui::ui::render_state_test_lock();
    for error in [true, false] {
        let mut app = task_app();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.set_session_id("tasks-owner".into());
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            app.open_tasks_dialog();
            app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            let id = task_request(&mut reader).await["id"].as_u64().unwrap();
            app.handle_remote_key(KeyCode::Esc, KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            let identity = task_observer_turn(&mut app, &mut remote);
            let event = if error {
                crate::protocol::ServerEvent::Error {
                    id,
                    message: "ordinary turn failure".into(),
                    retry_after_secs: None,
                }
            } else {
                crate::protocol::ServerEvent::Done { id }
            };
            app.handle_server_event(
                crate::protocol::ServerEvent::TurnEvent {
                    identity,
                    event: Box::new(event),
                },
                &mut remote,
            );
            assert!(
                !app.is_processing,
                "the real scoped observer terminal must settle its turn"
            );
            assert!(app.remote_turn_fence.diagnostic_identity().is_none());
            app.open_tasks_dialog();
            let before = remote.next_request_id_for_test();
            app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            assert_eq!(remote.next_request_id_for_test(), before);
            assert!(task_screen(&app).contains("Wait for the current stop request"));
            app.handle_server_event(crate::protocol::ServerEvent::Done { id }, &mut remote);
            app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            assert!(task_request(&mut reader).await["id"].as_u64().unwrap() > id);
        });
    }
}

#[test]
fn tasks_dialog_onboarding_reset_retains_its_global_key_priority() {
    for remote_keys in [false, true] {
        let mut app = task_app();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            app.open_tasks_dialog();
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            if remote_keys {
                app.handle_remote_key(KeyCode::Char('5'), KeyModifiers::ALT, &mut remote)
                    .await
                    .unwrap();
            } else {
                app.handle_key(KeyCode::Char('5'), KeyModifiers::ALT)
                    .unwrap();
            }
            assert!(app.onboarding_sim_active());
            assert!(app.dialog.is_none());
        });
    }
}
