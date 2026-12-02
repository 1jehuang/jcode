use super::App;
use crate::protocol::{Request, ServerEvent, SwarmMemberStatus};
use crate::tui::TuiState as _;
use crate::tui::app::tui_state::{SwarmPanelAction, swarm_panel_action_for_key};
use crate::tui::backend::RemoteConnection;
use crossterm::event::{KeyCode, KeyModifiers};
use tokio::io::AsyncBufReadExt;

fn navigation_app() -> App {
    let mut app = crate::tui::app::tests::create_test_app();
    app.is_remote = true;
    app.onboarding_startup_checked = true;
    app.open_resume_key = crate::tui::keybind::OptionalBinding {
        binding: None,
        label: None,
    };
    app.set_remote_prompt_history_session("parent-session");
    app.swarm_enabled = true;
    app.debug_force_inline_gallery = true;
    app.remote_swarm_members = vec![SwarmMemberStatus {
        session_id: "worker-session".into(),
        friendly_name: Some("worker-fox".into()),
        role: Some("agent".into()),
        task_label: None,
        status: "running".into(),
        detail: None,
        status_age_secs: None,
        is_headless: Some(true),
        live_attachments: None,
        report_back_to_session_id: Some("parent-session".into()),
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: Default::default(),
    }];
    app.cycle_swarm_panel_view();
    app
}

fn enable_default_resume(app: &mut App) {
    app.open_resume_key = crate::tui::keybind::OptionalBinding {
        binding: Some(crate::tui::keybind::KeyBinding {
            code: KeyCode::Char('b'),
            modifiers: KeyModifiers::ALT,
        }),
        label: Some("Alt+B".into()),
    };
}

fn enter(app: &mut App) {
    // The old binding opens a real terminal, so fail before dispatch if restored.
    assert_eq!(
        swarm_panel_action_for_key(KeyCode::Enter, KeyModifiers::ALT),
        Some(SwarmPanelAction::Enter)
    );
    app.handle_key(KeyCode::Enter, KeyModifiers::ALT).unwrap();
}

fn back(app: &mut App) {
    app.handle_key(KeyCode::Char('b'), KeyModifiers::ALT)
        .unwrap();
}

fn queued(app: &App) -> Option<&str> {
    app.workspace_client.pending_resume_session()
}

fn confirm_child(app: &mut App) {
    enter(app);
    assert_eq!(queued(app), Some("worker-session"));
    app.set_remote_prompt_history_session("worker-session");
    assert_eq!(queued(app), None);
}

async fn next_resume(reader: &mut tokio::io::BufReader<crate::transport::Stream>) -> (u64, String) {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if let Request::ResumeSession { id, session_id, .. } =
                serde_json::from_str::<Request>(&line).unwrap()
            {
                break (id, session_id);
            }
        }
    })
    .await
    .unwrap()
}

#[test]
fn swarm_navigation_alt_enter_queues_selected_session_in_the_current_client() {
    let mut app = navigation_app();
    enter(&mut app);
    assert_eq!(queued(&app), Some("worker-session"));
    assert!(!app.swarm_panel_focused);
    assert!(!app.swarm_panel_full_page);
    assert_eq!(app.remote_session_id.as_deref(), Some("parent-session"));
    back(&mut app);
    assert_eq!(queued(&app), Some("worker-session"));
    assert!(app.status_notice().unwrap().contains("Wait"));
}

#[test]
fn swarm_navigation_return_requires_confirmation_and_preserves_retry_target() {
    let mut app = navigation_app();
    confirm_child(&mut app);
    back(&mut app);
    assert_eq!(queued(&app), Some("parent-session"));
    back(&mut app);
    assert_eq!(queued(&app), Some("parent-session"));
    app.cancel_prompt_history_switch();
    assert_eq!(queued(&app), None);
    back(&mut app);
    assert_eq!(queued(&app), Some("parent-session"));
    app.set_remote_prompt_history_session("parent-session");
    assert_eq!(queued(&app), None);
    app.input = "two words".into();
    app.cursor_pos = app.input.len();
    back(&mut app);
    assert_eq!(app.cursor_pos, 4, "ordinary Alt+B resumes after returning");
    assert_eq!(queued(&app), None);
}

#[test]
fn swarm_navigation_reconnect_and_unrelated_sessions_do_not_replay_stale_routes() {
    for in_flight in [false, true] {
        let mut app = navigation_app();
        confirm_child(&mut app);
        app.set_remote_prompt_history_session("worker-session");
        if in_flight {
            back(&mut app);
        }
        app.set_remote_prompt_history_session("unrelated-session");
        assert_eq!(queued(&app), None);
        back(&mut app);
        assert_eq!(queued(&app), None);
    }
    let mut app = navigation_app();
    enter(&mut app);
    app.set_remote_prompt_history_session("parent-session");
    assert_eq!(queued(&app), Some("worker-session"));
    back(&mut app);
    assert_eq!(queued(&app), Some("worker-session"));
    app.set_remote_prompt_history_session("worker-session");
    back(&mut app);
    assert_eq!(queued(&app), Some("parent-session"));
}

#[test]
fn swarm_navigation_drafts_queues_and_unconfirmed_sessions_block_both_directions() {
    for returning in [false, true] {
        for case in 0..10 {
            let mut app = navigation_app();
            if returning {
                confirm_child(&mut app);
            }
            match case {
                0 => app.input = "unfinished draft".into(),
                1 => app.queued_messages.push("queued text".into()),
                2 => app
                    .queued_images
                    .push(("image/png".into(), "queued image".into())),
                3 => app
                    .interleave_images
                    .push(("image/png".into(), "interleave".into())),
                4 => app.is_processing = true,
                5 => app.pending_turn = true,
                6 => app.remote_session_facts_provisional = true,
                7 => app.remote_session_id = None,
                8 => app.is_remote = false,
                9 => app.pending_queued_dispatch = true,
                _ => unreachable!(),
            }
            if returning {
                back(&mut app);
            } else {
                enter(&mut app);
            }
            assert_eq!(queued(&app), None, "returning={returning}, case={case}");
            match case {
                0 => assert_eq!(app.input, "unfinished draft"),
                1 => assert_eq!(app.queued_messages, ["queued text"]),
                2 => assert_eq!(app.queued_images[0].1, "queued image"),
                3 => assert_eq!(app.interleave_images[0].1, "interleave"),
                _ => {}
            }
        }
    }
}

#[test]
fn swarm_navigation_queued_switch_waits_for_history_and_cancels_when_new_work_arrives() {
    for case in 0..3 {
        let mut app = navigation_app();
        confirm_child(&mut app);
        back(&mut app);
        assert!(app.hold_swarm_navigation_until_ready(false));
        assert_eq!(queued(&app), Some("parent-session"));
        match case {
            0 => app.input = "typed after keypress".into(),
            1 => app.is_processing = true,
            2 => app
                .queued_images
                .push(("image/png".into(), "arrived later".into())),
            _ => unreachable!(),
        }
        assert!(app.hold_swarm_navigation_until_ready(true));
        assert_eq!(queued(&app), None);
        app.input.clear();
        app.is_processing = false;
        app.queued_images.clear();
        back(&mut app);
        assert_eq!(
            queued(&app),
            Some("parent-session"),
            "retry remains available"
        );
    }
    let mut app = navigation_app();
    confirm_child(&mut app);
    back(&mut app);
    app.workspace_client.disable();
    assert!(!app.hold_swarm_navigation_until_ready(true));
    back(&mut app);
    assert_eq!(queued(&app), Some("parent-session"));
}

#[test]
fn swarm_navigation_does_not_replace_an_existing_queued_or_wire_switch() {
    let mut app = navigation_app();
    app.queue_prompt_history_resume("existing-workspace".into());
    enter(&mut app);
    assert_eq!(queued(&app), Some("existing-workspace"));
    app.workspace_client.take_pending_resume_session();
    app.suspend_prompt_history_for_request(44);
    enter(&mut app);
    assert_eq!(queued(&app), None);
    assert_eq!(app.prompt_history_scope.switch_request, Some(44));
}

#[test]
fn swarm_navigation_key_modifiers_preserve_plain_enter_and_readline() {
    for modifiers in [
        KeyModifiers::NONE,
        KeyModifiers::CONTROL,
        KeyModifiers::SHIFT,
        KeyModifiers::ALT | KeyModifiers::CONTROL,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ] {
        assert_ne!(
            swarm_panel_action_for_key(KeyCode::Enter, modifiers),
            Some(SwarmPanelAction::Enter)
        );
    }
    let mut app = navigation_app();
    app.input = "one two".into();
    app.cursor_pos = app.input.len();
    back(&mut app);
    assert_eq!(app.cursor_pos, 4);
    assert_eq!(queued(&app), None);
}

#[test]
fn swarm_navigation_uses_managed_display_order_and_clamps_stale_selection() {
    for selected in [0, usize::MAX] {
        let mut app = navigation_app();
        app.debug_force_inline_gallery = false;
        let mut second = app.remote_swarm_members[0].clone();
        second.session_id = "second-worker".into();
        second.friendly_name = Some("second".into());
        let mut unrelated = second.clone();
        unrelated.session_id = "unrelated-worker".into();
        unrelated.report_back_to_session_id = Some("other-parent".into());
        app.remote_swarm_members.extend([second, unrelated]);
        app.swarm_panel_selected = selected;
        let members = app.inline_swarm_members();
        let order = crate::tui::info_widget::swarm_gallery::members_display_order(&members);
        assert_eq!(order.len(), 2);
        let expected = &order[selected.min(order.len() - 1)];
        // The controller uses ownership and ordering independently of spawn-mode UI settings.
        app.enter_selected_swarm_agent();
        assert_eq!(queued(&app), Some(expected.as_str()));
        assert_ne!(queued(&app), Some("unrelated-worker"));
    }
    let mut app = navigation_app();
    app.remote_swarm_members.clear();
    app.enter_selected_swarm_agent();
    assert_eq!(queued(&app), None);
}

#[test]
fn swarm_navigation_option_b_returns_only_in_navigation_context() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut app = navigation_app();
    assert!(!app.handle_swarm_return_shortcut(KeyCode::Char('∫'), KeyModifiers::NONE));
    confirm_child(&mut app);
    for modifiers in [
        KeyModifiers::CONTROL | KeyModifiers::ALT,
        KeyModifiers::SHIFT | KeyModifiers::ALT,
    ] {
        assert!(!app.handle_swarm_return_shortcut(KeyCode::Char('b'), modifiers));
    }
    app.handle_key(KeyCode::Char('∫'), KeyModifiers::NONE)
        .unwrap();
    assert_eq!(queued(&app), Some("parent-session"));
    assert!(app.input.is_empty());
}

#[test]
fn swarm_navigation_clear_waits_before_wire_and_send_failure_keeps_parent() {
    let mut app = navigation_app();
    confirm_child(&mut app);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        back(&mut app);
        app.clear_session(&mut remote).await.unwrap();
        assert_eq!(queued(&app), Some("parent-session"));
        assert_eq!(app.prompt_history_scope.switch_request, None);
        drop(remote.take_dummy_peer());
        app.workspace_client.take_pending_resume_session();
        assert!(
            app.resume_session(&mut remote, "parent-session")
                .await
                .is_err()
        );
        assert_eq!(queued(&app), None);
        back(&mut app);
        assert_eq!(queued(&app), Some("parent-session"));
    });
}

#[test]
fn swarm_navigation_remote_tick_and_correlated_errors_keep_return_retryable() {
    let mut app = navigation_app();
    enable_default_resume(&mut app);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        app.handle_remote_key(KeyCode::Enter, KeyModifiers::ALT, &mut remote)
            .await
            .unwrap();
        assert_eq!(queued(&app), Some("worker-session"));
        super::super::remote::handle_tick(&mut app, &mut remote).await;
        assert_eq!(
            queued(&app),
            Some("worker-session"),
            "bootstrap history is required"
        );
        remote.mark_history_loaded();
        super::super::remote::handle_tick(&mut app, &mut remote).await;
        assert!(app.prompt_history_scope.switch_request.is_some(), "enter request missing: queued={:?}, notice={:?}, inline={:?}, picker={}, provisional={}", queued(&app), app.status_notice(), app.inline_interactive_state.as_ref().map(|p|p.kind), app.session_picker_overlay.is_some(), app.remote_session_facts_provisional);
        let (enter_id, target) = next_resume(&mut reader).await;
        assert_eq!(target, "worker-session");
        assert_eq!(app.prompt_history_scope.switch_request, Some(enter_id));
        app.handle_server_event(
            ServerEvent::SessionId {
                session_id: "parent-session".into(),
            },
            &mut remote,
        );
        assert_eq!(app.prompt_history_scope.switch_request, Some(enter_id));
        app.handle_server_event(ServerEvent::SessionId { session_id: target }, &mut remote);
        assert!(app.swarm_navigation.return_to.is_some(), "confirmed target must keep parent");
        assert!(app.session_picker_overlay.is_none(), "picker appeared during session switch");
        remote.mark_history_loaded();
        app.handle_remote_key(KeyCode::Char('b'), KeyModifiers::ALT, &mut remote)
            .await
            .unwrap();
        super::super::remote::handle_tick(&mut app, &mut remote).await;
        assert!(app.prompt_history_scope.switch_request.is_some(), "return request missing: queued={:?}, notice={:?}, inline={:?}, picker={}, provisional={}", queued(&app), app.status_notice(), app.inline_interactive_state.as_ref().map(|p|p.kind), app.session_picker_overlay.is_some(), app.remote_session_facts_provisional);
        let (return_id, target) = next_resume(&mut reader).await;
        assert_eq!(target, "parent-session");
        let source_history = serde_json::from_value(serde_json::json!({
            "type": "history", "id": 71, "session_id": "worker-session",
            "messages": [], "mcp_servers": [], "skills": [], "all_sessions": []
        }))
        .unwrap();
        app.handle_server_event(source_history, &mut remote);
        assert_eq!(app.prompt_history_scope.switch_request, Some(return_id));
        for id in [return_id + 100, return_id] {
            app.handle_server_event(
                ServerEvent::Error {
                    id,
                    message: "session switch rejected".into(),
                    retry_after_secs: None,
                },
                &mut remote,
            );
            app.handle_remote_key(KeyCode::Char('b'), KeyModifiers::ALT, &mut remote)
                .await
                .unwrap();
            if id != return_id {
                assert_eq!(queued(&app), None);
                assert_eq!(app.prompt_history_scope.switch_request, Some(return_id));
            }
        }
        assert_eq!(queued(&app), Some("parent-session"));
        assert_eq!(app.remote_session_id.as_deref(), Some("worker-session"));
        remote.mark_history_loaded();
        super::super::remote::handle_tick(&mut app, &mut remote).await;
        assert!(app.prompt_history_scope.switch_request.is_some(), "retry request missing: queued={:?}, notice={:?}, inline={:?}, picker={}, provisional={}", queued(&app), app.status_notice(), app.inline_interactive_state.as_ref().map(|p|p.kind), app.session_picker_overlay.is_some(), app.remote_session_facts_provisional);
        let (retry_id, target) = next_resume(&mut reader).await;
        assert_ne!(retry_id, return_id);
        let target_history = serde_json::from_value(serde_json::json!({
            "type": "history", "id": retry_id, "session_id": target,
            "messages": [], "mcp_servers": [], "skills": [], "all_sessions": []
        }))
        .unwrap();
        app.handle_server_event(target_history, &mut remote);
        assert_eq!(queued(&app), None);
        assert!(!app.handle_swarm_return_shortcut(KeyCode::Char('b'), KeyModifiers::ALT));
    });
}

#[test]
fn swarm_navigation_other_resume_discards_only_its_own_unsent_queue() {
    let mut app = navigation_app();
    let mut other = navigation_app();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
        enter(&mut app);
        app.resume_session(&mut remote, "unrelated-target")
            .await
            .unwrap();
        let (_, target) = next_resume(&mut reader).await;
        assert_eq!(target, "unrelated-target");
        assert_eq!(queued(&app), None);
        app.set_remote_prompt_history_session("unrelated-target");
        back(&mut app);
        assert_eq!(queued(&app), None);

        enter(&mut other);
        other.queue_prompt_history_resume("newer-queued-target".into());
        other.cancel_prompt_history_switch();
        assert_eq!(queued(&other), Some("newer-queued-target"));
    });
}

#[test]
fn swarm_navigation_actual_disconnect_waits_for_identity_without_replaying() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for returning in [false, true] {
        for sent in [false, true] {
            for adopted_target in [false, true] {
                let mut app = navigation_app();
                if returning {
                    confirm_child(&mut app);
                    back(&mut app);
                } else {
                    enter(&mut app);
                }
                runtime.block_on(async {
                    let mut remote = RemoteConnection::dummy();
                    let target = if returning {
                        "parent-session"
                    } else {
                        "worker-session"
                    };
                    let source = if returning {
                        "worker-session"
                    } else {
                        "parent-session"
                    };
                    if sent {
                        assert_eq!(
                            app.workspace_client
                                .take_pending_resume_session()
                                .as_deref(),
                            Some(target)
                        );
                        app.resume_session(&mut remote, target).await.unwrap();
                    }
                    if sent {
                        app.record_prompt_history("pending navigation prompt");
                    }
                    let mut run = super::super::remote::RemoteRunState::default();
                    super::super::remote::handle_disconnect(&mut app, &mut run, None);
                    assert_eq!(app.prompt_history_scope.switch_request, None);
                    assert!(
                        app.merged_prompt_history().is_empty(),
                        "ownership waits for new identity"
                    );
                    assert_eq!(queued(&app), None);
                    back(&mut app);
                    assert_eq!(queued(&app), None, "no new switch on the dead connection");
                    assert!(app.hold_swarm_navigation_until_ready(true));
                    assert_eq!(queued(&app), None, "no automatic replay on reconnect");
                    app.set_remote_prompt_history_session(if adopted_target {
                        target
                    } else {
                        source
                    });
                    assert_eq!(queued(&app), None);
                    let expected = if sent {
                        vec!["pending navigation prompt"]
                    } else {
                        Vec::new()
                    };
                    assert_eq!(
                        app.merged_prompt_history(),
                        expected,
                        "returning={returning}, sent={sent}, target={adopted_target}"
                    );
                    if returning && adopted_target {
                        assert!(
                            !app.handle_swarm_return_shortcut(
                                KeyCode::Char('b'),
                                KeyModifiers::ALT
                            )
                        );
                    } else if returning || adopted_target {
                        back(&mut app);
                        assert_eq!(queued(&app), Some("parent-session"));
                    } else {
                        app.set_swarm_panel_focus(true);
                        enter(&mut app);
                        assert_eq!(queued(&app), Some("worker-session"));
                    }
                });
            }
        }
    }
}

#[test]
fn swarm_navigation_remote_default_resume_binding_returns_only_inside_navigation() {
    let mut app = navigation_app();
    enable_default_resume(&mut app);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        app.handle_remote_key(KeyCode::Char('b'), KeyModifiers::ALT, &mut remote)
            .await
            .unwrap();
        assert!(app.session_picker_overlay.is_some());
        app.session_picker_overlay = None;
        confirm_child(&mut app);
        app.handle_remote_key(KeyCode::Char('b'), KeyModifiers::ALT, &mut remote)
            .await
            .unwrap();
        assert_eq!(queued(&app), Some("parent-session"));
        assert!(app.session_picker_overlay.is_none());
    });
}
