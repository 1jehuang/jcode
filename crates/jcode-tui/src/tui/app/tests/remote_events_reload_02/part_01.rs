#[test]
fn test_remote_poke_defers_to_daemon_when_turn_is_in_progress() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                lane_after: None,
                lane_owner: None,
                stage: None,
                details: None,
                group: None,
                id: "todo-1".to_string(),
                content: "Continue working".to_string(),
                status: "pending".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: None,
                completion_confidence: None,
                confidence_history: Vec::new(),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
            }],
        )
        .expect("save todos");

        app.is_remote = true;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(42);
        app.input = "/poke".to_string();
        app.cursor_pos = app.input.len();

        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("/poke should queue behind the current turn");

        assert!(app.auto_poke_incomplete_todos);
        assert!(app.is_processing);
        assert!(matches!(app.status, ProcessingStatus::Streaming));
        assert_eq!(app.current_message_id, Some(42));
        assert!(app.input().is_empty());
        assert_eq!(
            app.status_notice(),
            Some("Requested remote poke".to_string())
        );
        assert!(app.queued_messages().is_empty());

        crate::todo::save_todos(
            &app.session.id,
            &[
                crate::todo::TodoItem {
                    lane_after: None,
                    lane_owner: None,
                    stage: None,
                    details: None,
                    group: None,
                    id: "todo-1".to_string(),
                    content: "Continue working".to_string(),
                    status: "pending".to_string(),
                    priority: "high".to_string(),
                    blocked_by: Vec::new(),
                    assigned_to: None,
                    confidence: None,
                    completion_confidence: None,
                    confidence_history: Vec::new(),
                    waiting_reason: None,
                    requires_user_auth: None,
                    waiting_on: Vec::new(),
                },
                crate::todo::TodoItem {
                    lane_after: None,
                    lane_owner: None,
                    stage: None,
                    details: None,
                    group: None,
                    id: "todo-2".to_string(),
                    content: "Handle the newly discovered follow-up".to_string(),
                    status: "pending".to_string(),
                    priority: "medium".to_string(),
                    blocked_by: Vec::new(),
                    assigned_to: None,
                    confidence: None,
                    completion_confidence: None,
                    confidence_history: Vec::new(),
                    waiting_reason: None,
                    requires_user_auth: None,
                    waiting_on: Vec::new(),
                },
            ],
        )
        .expect("save updated todos");

        let needs_redraw =
            app.handle_server_event(crate::protocol::ServerEvent::Done { id: 42 }, &mut remote);

        assert!(needs_redraw);
        assert!(!app.pending_queued_dispatch);
        assert!(app.queued_messages().is_empty());
    });
}

#[test]
fn test_remote_ctrl_p_toggles_auto_poke() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        assert!(app.auto_poke_incomplete_todos);

        rt.block_on(app.handle_remote_key(KeyCode::Char('p'), KeyModifiers::CONTROL, &mut remote))
            .expect("Ctrl+P should disable poke remotely");
        assert!(
            app.auto_poke_incomplete_todos,
            "wait for daemon acknowledgement"
        );
        assert_eq!(
            app.status_notice(),
            Some("Requested remote poke toggle".into())
        );
        app.handle_server_event(
            crate::protocol::ServerEvent::RuntimeCommandResult {
                id: 1,
                command: "poke".into(),
                data: serde_json::json!({"poke_enabled": false}),
                message: "Auto-poke disabled".into(),
            },
            &mut remote,
        );
        assert!(!app.auto_poke_incomplete_todos);

        rt.block_on(app.handle_remote_key(KeyCode::Char('p'), KeyModifiers::CONTROL, &mut remote))
            .expect("Ctrl+P should enable poke remotely");
        assert!(
            !app.auto_poke_incomplete_todos,
            "wait for daemon acknowledgement"
        );
        app.handle_server_event(
            crate::protocol::ServerEvent::RuntimeCommandResult {
                id: 2,
                command: "poke".into(),
                data: serde_json::json!({"poke_enabled": true}),
                message: "Auto-poke enabled".into(),
            },
            &mut remote,
        );
        assert!(app.auto_poke_incomplete_todos);
    });
}

#[test]
fn test_remote_transfer_queues_pause_when_processing() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.is_remote = true;
        app.is_processing = true;

        app.input = "/transfer".to_string();
        app.cursor_pos = app.input.len();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("/transfer should queue while processing");

        assert!(app.pending_transfer_request);
        assert_eq!(app.pending_split_label.as_deref(), Some("Transfer"));
        assert_eq!(
            app.status_notice(),
            Some("Transfer queued after current turn".to_string())
        );
    });
}

#[test]
fn test_remote_interrupted_does_not_schedule_client_poke() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        crate::todo::save_todos(
            &app.session.id,
            &[crate::todo::TodoItem {
                lane_after: None,
                lane_owner: None,
                stage: None,
                details: None,
                group: None,
                id: "todo-1".to_string(),
                content: "Resume after interrupt".to_string(),
                status: "pending".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: None,
                completion_confidence: None,
                confidence_history: Vec::new(),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
            }],
        )
        .expect("save todos");

        app.is_remote = true;
        app.auto_poke_incomplete_todos = true;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(42);

        let _needs_redraw =
            app.handle_server_event(crate::protocol::ServerEvent::Interrupted, &mut remote);

        // No client continuation was created, so there need not be a redraw.
        assert!(!app.pending_queued_dispatch);
        assert!(app.queued_messages().is_empty());
    });
}

#[test]
fn test_handle_server_event_tool_start_flushes_streaming_text_before_tool_message() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_processing = true;
    app.status = ProcessingStatus::Streaming;
    app.streaming.streaming_text = "Let me inspect those files first.".to_string();

    app.handle_server_event(
        crate::protocol::ServerEvent::ToolStart {
            id: "tool_batch".to_string(),
            name: "batch".to_string(),
        },
        &mut remote,
    );

    assert!(app.streaming.streaming_text.is_empty());
    assert_eq!(app.display_messages().len(), 1);
    assert_eq!(app.display_messages()[0].role, "assistant");
    assert_eq!(
        app.display_messages()[0].content,
        "Let me inspect those files first."
    );
    assert_eq!(app.streaming_tool_calls.len(), 1);
    assert_eq!(app.streaming_tool_calls[0].name, "batch");
    assert!(matches!(app.status, ProcessingStatus::RunningTool(ref name) if name == "batch"));
}

#[test]
fn test_handle_server_event_remote_observe_tracks_tool_exec_and_done() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.input = "/observe on".to_string();
    app.submit_input();
    assert_eq!(app.side_panel.focused_page_id.as_deref(), Some("observe"));

    app.handle_server_event(
        crate::protocol::ServerEvent::ToolStart {
            id: "tool_read".to_string(),
            name: "read".to_string(),
        },
        &mut remote,
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::ToolInput {
            id: None,
            delta: r#"{"file_path":"src/main.rs","start_line":1,"end_line":10}"#.to_string(),
        },
        &mut remote,
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::ToolExec {
            id: "tool_read".to_string(),
            name: "read".to_string(),
        },
        &mut remote,
    );

    let page = app.side_panel.focused_page().expect("missing observe page");
    assert!(
        page.content
            .contains("Latest tool call emitted by the model")
    );
    assert!(page.content.contains("read"));
    assert!(page.content.contains("src/main.rs"));

    app.handle_server_event(
        crate::protocol::ServerEvent::ToolDone {
            id: "tool_read".to_string(),
            name: "read".to_string(),
            output: "1 fn main() {}".to_string(),
            error: None,
        },
        &mut remote,
    );

    let page = app.side_panel.focused_page().expect("missing observe page");
    let token_label =
        crate::util::format_approx_token_count(crate::util::estimate_tokens("1 fn main() {}"));
    assert!(page.content.contains("Latest tool result added to context"));
    assert!(page.content.contains("Status: completed"));
    assert!(page.content.contains("Returned to context"));
    assert!(page.content.contains(&token_label));
    assert!(page.content.contains("1 fn main() {}"));
}

#[test]
fn test_handle_remote_event_redraws_observe_tool_exec_immediately() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let backend = ratatui::backend::TestBackend::new(90, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let mut state = super::remote::RemoteRunState::default();

    app.input = "/observe on".to_string();
    app.submit_input();

    let (outcome, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolStart {
                id: "tool_read".to_string(),
                name: "read".to_string(),
            }),
        ))
        .expect("tool start should succeed");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }
    assert!(matches!(
        outcome,
        super::remote::RemoteEventOutcome::Continue
    ));

    let (outcome, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolInput {
                id: None,
                delta: r#"{"file_path":"src/main.rs","start_line":1,"end_line":10}"#.to_string(),
            }),
        ))
        .expect("tool input should succeed");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }
    assert!(matches!(
        outcome,
        super::remote::RemoteEventOutcome::Continue
    ));

    let (outcome, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolExec {
                id: "tool_read".to_string(),
                name: "read".to_string(),
            }),
        ))
        .expect("tool exec should succeed");
    assert!(needs_redraw, "observe tool exec should request redraw");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }
    assert!(matches!(
        outcome,
        super::remote::RemoteEventOutcome::Continue
    ));

    let text = buffer_to_text(&terminal);
    assert!(
        text.contains("Latest tool call emitted by the"),
        "observe tool exec should redraw immediately:\n{text}"
    );
    assert!(text.contains("Tool input"));
    assert!(text.contains("src/main.rs"));
}

#[test]
fn test_remote_protocol_error_stops_instead_of_reconnecting() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let backend = ratatui::backend::TestBackend::new(90, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let mut state = super::remote::RemoteRunState::default();

    app.is_processing = true;
    let (outcome, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Disconnected(
                crate::tui::backend::RemoteDisconnectReason::Protocol(
                    "expected value at line 1 column 1".to_string(),
                ),
            ),
        ))
        .expect("protocol error handling should succeed");

    assert!(matches!(outcome, super::remote::RemoteEventOutcome::Quit));
    assert!(needs_redraw);
    assert!(!app.is_processing);
    assert_eq!(state.reconnect_attempts, 0, "must not schedule reconnect");
    assert!(
        app.display_messages().iter().any(|message| {
            message.role == "error"
                && message.content.contains("Stopped reconnecting")
                && message.content.contains("protocol error")
        }),
        "expected visible protocol error guidance"
    );
}

#[test]
fn test_handle_remote_event_redraws_observe_tool_done_immediately() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let backend = ratatui::backend::TestBackend::new(90, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let mut state = super::remote::RemoteRunState::default();

    app.input = "/observe on".to_string();
    app.submit_input();

    let (_, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolStart {
                id: "tool_read".to_string(),
                name: "read".to_string(),
            }),
        ))
        .expect("tool start should succeed");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }
    let (_, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolInput {
                id: None,
                delta: r#"{"file_path":"src/main.rs","start_line":1,"end_line":10}"#.to_string(),
            }),
        ))
        .expect("tool input should succeed");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }
    let (_, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolExec {
                id: "tool_read".to_string(),
                name: "read".to_string(),
            }),
        ))
        .expect("tool exec should succeed");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }

    let (outcome, needs_redraw) = rt
        .block_on(super::remote::handle_remote_event(
            &mut app,
            &mut terminal,
            &mut remote,
            &mut state,
            crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::ToolDone {
                id: "tool_read".to_string(),
                name: "read".to_string(),
                output: "1 fn main() {}".to_string(),
                error: None,
            }),
        ))
        .expect("tool done should succeed");
    assert!(needs_redraw, "observe tool done should request redraw");
    if needs_redraw {
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
    }
    assert!(matches!(
        outcome,
        super::remote::RemoteEventOutcome::Continue
    ));

    let text = buffer_to_text(&terminal);
    assert!(
        text.contains("Latest tool result added to"),
        "observe tool done should redraw immediately:\n{text}"
    );
    assert!(text.contains("Status: completed"));
    assert!(text.contains("Returned to context:"));
}

#[test]
fn test_observe_marks_large_tool_results() {
    let mut app = create_test_app();
    app.input = "/observe on".to_string();
    app.submit_input();

    let tool_call = crate::message::ToolCall {
        id: "tool_big".to_string(),
        name: "read".to_string(),
        input: serde_json::json!({"file_path": "large.txt"}),
        intent: None,
        thought_signature: None,
    };
    let output = "x".repeat(48_000);
    app.observe_tool_result(&tool_call, &output, false, Some("read"));

    let page = app.side_panel.focused_page().expect("missing observe page");
    assert!(page.content.contains("12k tok"));
    assert!(page.content.contains("[very large]"));
    assert!(!page.content.contains('🔴'));
    assert!(!page.content.contains('⚠'));
}

#[test]
fn test_observe_repaint_does_not_leave_severity_badge_artifact() {
    let _lock = scroll_render_test_lock();

    let mut app = create_test_app();
    app.input = "/observe on".to_string();
    app.submit_input();

    let backend = ratatui::backend::TestBackend::new(90, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");

    let tool_call = crate::message::ToolCall {
        id: "tool_big".to_string(),
        name: "read".to_string(),
        input: serde_json::json!({"file_path": "large.txt"}),
        intent: None,
        thought_signature: None,
    };

    let large_output = "x".repeat(48_000);
    app.observe_tool_result(&tool_call, &large_output, false, Some("read"));
    let first = render_and_snap(&app, &mut terminal);
    assert!(first.contains("[very large]"));

    app.observe_tool_result(&tool_call, "ok", false, Some("read"));
    let second = render_and_snap(&app, &mut terminal);

    assert!(!second.contains("[very large]"));
    assert!(!second.contains('🔴'));
    assert!(!second.contains('⚠'));
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_system_renders_system_message() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "[Background Task Completed]\nTask: abc123 (bash)".to_string(),
            display_role: Some("system".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    let last = app
        .display_messages()
        .last()
        .expect("missing injected message");
    assert_eq!(last.role, "system");
    assert!(last.content.contains("Background Task Completed"));
}

#[test]
fn test_handle_server_event_ack_removes_only_matching_unacked_soft_interrupt() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.pending_soft_interrupts = vec!["first".to_string(), "second".to_string()];
    app.pending_soft_interrupt_requests =
        vec![(11, "first".to_string()), (22, "second".to_string())];

    app.handle_server_event(crate::protocol::ServerEvent::Ack { id: 11 }, &mut remote);

    assert_eq!(app.pending_soft_interrupts, vec!["first", "second"]);
    assert_eq!(
        app.pending_soft_interrupt_requests,
        vec![(22, "second".to_string())]
    );
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_keeps_other_pending_previews() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.pending_soft_interrupts = vec!["first".to_string(), "second".to_string()];

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "first".to_string(),
            display_role: Some("user".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    assert_eq!(app.pending_soft_interrupts, vec!["second"]);
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_duplicate_content_keeps_later_pending_copy() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.pending_soft_interrupts = vec!["same".to_string(), "same".to_string()];
    app.pending_soft_interrupt_requests = vec![(11, "same".to_string()), (22, "same".to_string())];

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "same".to_string(),
            display_role: Some("user".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    assert_eq!(app.pending_soft_interrupts, vec!["same"]);
    assert_eq!(
        app.pending_soft_interrupt_requests,
        vec![(22, "same".to_string())]
    );
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_combined_content_clears_component_previews() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.pending_soft_interrupts = vec!["first".to_string(), "second".to_string()];
    app.pending_soft_interrupt_requests =
        vec![(11, "first".to_string()), (22, "second".to_string())];

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "first\n\nsecond".to_string(),
            display_role: Some("user".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    assert!(app.pending_soft_interrupts.is_empty());
    assert!(app.pending_soft_interrupt_requests.is_empty());
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_publishes_user_image_previews() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.track_pending_soft_interrupt_with_images(
        11,
        "check this [image 1]".to_string(),
        vec![("image/png".to_string(), "ZmFrZS1pbWFnZQ==".to_string())],
    );

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "check this [image 1]".to_string(),
            display_role: Some("user".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    assert!(app.pending_soft_interrupts.is_empty());
    assert!(app.pending_soft_interrupt_images.is_empty());
    assert_eq!(app.remote_side_pane_images.len(), 1);
    assert_eq!(app.remote_side_pane_images[0].media_type, "image/png");
    assert_eq!(app.remote_side_pane_images[0].data, "ZmFrZS1pbWFnZQ==");
    assert_eq!(
        app.remote_side_pane_images[0].anchor,
        Some(crate::session::RenderedImageAnchor::UserPrompt { ordinal: 0 })
    );
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_unrelated_content_keeps_pending_previews() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.pending_soft_interrupts = vec!["first".to_string(), "second".to_string()];
    app.pending_soft_interrupt_requests =
        vec![(11, "first".to_string()), (22, "second".to_string())];

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "background task notice".to_string(),
            display_role: Some("system".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    assert_eq!(app.pending_soft_interrupts, vec!["first", "second"]);
    assert_eq!(
        app.pending_soft_interrupt_requests,
        vec![(11, "first".to_string()), (22, "second".to_string())]
    );
}

#[test]
fn test_handle_server_event_soft_interrupt_injected_background_task_adds_transcript_entry() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::SoftInterruptInjected {
            content: "**Background task** `abc123` · `bash` · ✓ completed · 7.1s · exit 0\n\n```text\nhello\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"abc123\"`".to_string(),
            display_role: Some("background_task".to_string()),
            point: "D".to_string(),
            tools_skipped: None,
            client_ids: Vec::new(),
        },
        &mut remote,
    );

    assert_eq!(app.display_messages().len(), 1);
    let delivered = &app.display_messages()[0];
    assert_eq!(delivered.role, "background_task");
    assert!(delivered.content.contains("abc123"));
    assert_eq!(
        app.background_task_rows_ref()[0].status,
        crate::tui::BackgroundTaskRowStatus::Completed
    );
}

#[test]
fn test_handle_server_event_notification_background_task_scope_uses_failed_row() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.set_centered(true);
    app.session.short_name = Some("test".to_string());
    app.push_display_message(DisplayMessage::assistant("ordinary transcript content"));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::Notification {
            from_session: "session_background_task_123".to_string(),
            from_name: Some("background task".to_string()),
            notification_type: crate::protocol::NotificationType::Message {
                scope: Some("background_task".to_string()),
                channel: None,
                tldr: None,
            },
            message: "**Background task** `abc123` · `bash` · ✗ failed · 7.1s · exit 1\n\n```text\n[stderr] line one\n[stderr] line two\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"abc123\"`".to_string(),
        },
        &mut remote,
    );

    let backend = ratatui::backend::TestBackend::new(42, 12);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let text = render_and_snap(&app, &mut terminal);

    assert_eq!(app.display_messages().len(), 1);
    assert!(
        !app.display_messages()
            .iter()
            .any(|message| message.role == "background_task")
    );
    let task_rows = app.background_task_rows_ref();
    assert_eq!(task_rows.len(), 1);
    assert_eq!(task_rows[0].task_id, "abc123");
    assert_eq!(task_rows[0].label, "bash");
    assert_eq!(
        task_rows[0].status,
        crate::tui::BackgroundTaskRowStatus::Failed
    );
    // Session task rows are pinned compactly, not duplicated in the overview.
    assert!(
        crate::tui::TuiState::info_widget_data(&app)
            .background_info
            .is_none()
    );
    assert!(
        !text.contains("Background task failed") && !text.contains("[stderr] line one"),
        "unexpected expanded background task card:\n{text}"
    );
}

#[test]
fn test_swarm_completion_notification_inserts_agent_snapshot_without_report_prose() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    let session_id = "session_cow_snapshot";
    app.remote_swarm_members = vec![crate::protocol::SwarmMemberStatus {
        session_id: session_id.to_string(),
        friendly_name: Some("cow".to_string()),
        status: "completed".to_string(),
        detail: None,
        task_label: Some("card demo".to_string()),
        role: Some("agent".to_string()),
        is_headless: Some(true),
        live_attachments: Some(0),
        status_age_secs: Some(0),
        output_tail: None,
        report_back_to_session_id: Some("coordinator".to_string()),
        todo_progress: Some((3, 3)),
        todo_items: Vec::new(),
        runtime: crate::protocol::SwarmMemberRuntime {
            model: Some("openai:gpt-5.6-sol".to_string()),
            provider: Some("OpenAI".to_string()),
            auth_method: Some("OAuth".to_string()),
            effort: Some("high".to_string()),
            elapsed_secs: Some(35),
            activity_age_secs: None,
            ..Default::default()
        },
    }];
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::Notification {
            from_session: session_id.to_string(),
            from_name: Some("cow".to_string()),
            notification_type: crate::protocol::NotificationType::Message {
                scope: Some("swarm".to_string()),
                channel: None,
                tldr: Some("Demo completed".to_string()),
            },
            message: "Demo completed; README first heading is jcode.".to_string(),
        },
        &mut remote,
    );

    let last = app
        .display_messages()
        .last()
        .expect("missing completed agent snapshot");
    assert_eq!(
        last.title.as_deref(),
        Some(crate::tui::ui::SWARM_AGENT_SNAPSHOT_TITLE)
    );
    assert!(!last.content.contains("Demo completed"));

    let rendered =
        crate::tui::ui::render_swarm_message(last, 100, crate::config::DiffDisplayMode::Off)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
    assert_eq!(
        rendered.trim(),
        "🐄 ✓ card demo · Completed · GPT-5.6 · OpenAI OAuth",
        "completed transcript snapshots should stay stable and one-line"
    );
    assert!(!rendered.contains("README first heading"));
}

#[test]
fn test_swarm_await_notification_inserts_only_compact_summary() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::Notification {
            from_session: "swarm".to_string(),
            from_name: Some("swarm await".to_string()),
            notification_type: crate::protocol::NotificationType::Message {
                scope: Some("swarm_await".to_string()),
                channel: None,
                tldr: None,
            },
            message: "🐝 **Swarm await finished**\n\nAll members done. All 1 members are done: elephant\n\nMember statuses:\n  ✓ elephant (completed)\n\nRecent outputs:\n\n--- elephant (completed) ---\nCompact card demo finished.\n\nValidation:\nParser tests pass."
                .to_string(),
        },
        &mut remote,
    );

    let last = app
        .display_messages()
        .last()
        .expect("missing compact swarm await summary");
    assert_eq!(last.title.as_deref(), Some("🐝 Swarm await"));
    assert_eq!(last.content, "1/1 matched · 1 completed");
    assert!(!last.content.contains("elephant"));
    assert!(!last.content.contains("Validation"));
}

#[test]
fn test_background_task_markdown_restores_delivery_role_if_role_was_lost() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.set_centered(true);

    app.push_display_message(DisplayMessage::user(
        "**Background task** `594967sj63` · `Run jcode library tests afte` (`bash`) · ✗ failed · 1.0s · exit 124\n\n```text\n\n--- Command timed out after 1000ms ---\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"594967sj63\"`",
    ));

    let backend = ratatui::backend::TestBackend::new(80, 16);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let text = render_and_snap(&app, &mut terminal);

    assert!(
        text.contains("Run jcode"),
        "delivery entry missing:\n{text}"
    );
    assert_eq!(app.display_messages().len(), 1);
    assert_eq!(app.display_messages()[0].role, "background_task");
    assert_eq!(app.display_user_message_count(), 0);
}

#[test]
fn test_handle_remote_disconnect_flushes_streaming_text_and_sets_reconnect_state() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.auth_catalog_refresh_pending = true;
    app.status = ProcessingStatus::Streaming;
    app.current_message_id = Some(7);
    app.rate_limit_pending_message = Some(PendingRemoteMessage {
        jarvis_voice: false,
        content: "retry me".to_string(),
        images: vec![],
        is_system: false,
        system_reminder: None,
        auto_retry: false,
        retry_attempts: 0,
        retry_at: None,
        overload_attempts: 0,
    });
    app.streaming.streaming_text = "partial response being streamed".to_string();

    let mut state = remote::RemoteRunState::default();
    remote::handle_disconnect(&mut app, &mut state, None);

    assert!(!app.is_processing);
    assert!(!app.auth_catalog_refresh_pending);
    assert!(matches!(app.status, ProcessingStatus::Idle));
    assert!(app.current_message_id.is_none());
    assert!(app.rate_limit_pending_message.is_none());
    assert!(app.streaming.streaming_text.is_empty());
    assert_eq!(state.disconnect_msg_idx, Some(1));
    assert_eq!(state.reconnect_attempts, 1);
    assert!(state.disconnect_start.is_some());

    let assistant = app
        .display_messages()
        .iter()
        .find(|m| m.role == "assistant")
        .expect("streaming text should have been saved as assistant message");
    assert_eq!(assistant.content, "partial response being streamed");

    let last = app
        .display_messages()
        .last()
        .expect("missing reconnect status message");
    assert_eq!(last.role, "system");
    assert_eq!(last.title.as_deref(), Some("Connection"));
    assert!(last.content.contains("⚡ Connection lost - retrying"));
    assert!(last.content.contains("connection to server dropped"));
    assert!(
        !last.content.contains('\n'),
        "reconnect status should stay on one line: {}",
        last.content
    );
}
