#[test]
fn test_remote_done_shows_footer_after_final_tool_result_without_trailing_text() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_processing = true;
    app.auto_poke_incomplete_todos = false;
    app.status = ProcessingStatus::Streaming;
    app.current_message_id = Some(42);
    app.processing_started = Some(Instant::now());
    app.visible_turn_started = Some(Instant::now());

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
            delta: r#"{"file_path":"src/main.rs","start_line":1,"end_line":2}"#.to_string(),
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
    app.handle_server_event(
        crate::protocol::ServerEvent::TokenUsage {
            response_only: false,
            prompt_tokens: None,
            pricing: None,
            cache_write_ttls: None,
            effective_budget: None,
            input: 123,
            output: 45,
            cache_read_input: None,
            cache_creation_input: None,
        },
        &mut remote,
    );
    app.handle_server_event(
        crate::protocol::ServerEvent::ToolDone {
            id: "tool_read".to_string(),
            name: "read".to_string(),
            output: "1 fn main() {}".to_string(),
            error: None,
        },
        &mut remote,
    );

    let needs_redraw =
        app.handle_server_event(crate::protocol::ServerEvent::Done { id: 42 }, &mut remote);

    assert!(
        needs_redraw,
        "remote Done must redraw after finalizing the response"
    );

    let footers: Vec<&DisplayMessage> = app
        .display_messages()
        .iter()
        .filter(|msg| msg.role == "meta")
        .collect();
    assert!(
        footers.iter().any(|msg| msg.content.contains("↑123 ↓45")),
        "footer not found"
    );
}

#[test]
fn test_remote_done_settles_visible_timer_without_client_poke() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        remote.mark_history_loaded();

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

        let started = Instant::now() - Duration::from_secs(90);
        app.is_remote = true;
        app.auto_poke_incomplete_todos = true;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(42);
        app.visible_turn_started = Some(started);

        let needs_redraw =
            app.handle_server_event(crate::protocol::ServerEvent::Done { id: 42 }, &mut remote);

        assert!(needs_redraw);
        assert!(!app.pending_queued_dispatch);

        rt.block_on(remote::process_remote_followups(&mut app, &mut remote));

        assert!(app.visible_turn_started.is_none());
        assert!(!app.is_processing);
        assert!(app.current_message_id.is_none());
        assert!(
            !app.display_messages()
                .iter()
                .any(|msg| { msg.role == "user" && msg.content.contains("Keep working on them.") })
        );
    });
}

#[test]
fn test_remote_done_leaves_confidence_spike_challenge_to_daemon() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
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
                content: "Finished work".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: Some(crate::todo::ConfidenceState::Speculative),
                completion_confidence: Some(crate::todo::ConfidenceState::Verified),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
                confidence_history: vec![
                    crate::todo::ConfidenceState::Speculative,
                    crate::todo::ConfidenceState::Verified,
                ],
            }],
        )
        .expect("save todos");

        crate::todo::save_goals(
            &app.session.id,
            &[crate::todo::TodoGoal {
                delivery_state: Some(crate::todo::DeliveryState::Delivered),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                ..Default::default()
            }],
        )
        .expect("save passing goal");
        app.is_remote = true;
        app.auto_poke_incomplete_todos = true;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(42);
        app.handle_server_event(crate::protocol::ServerEvent::Done { id: 42 }, &mut remote);
        assert!(app.auto_poke_incomplete_todos);
        assert!(!app.todo_confidence_spike_challenged);
        assert!(!app.pending_queued_dispatch);
        assert!(app.queued_messages.is_empty());
    });
}

#[test]
fn test_remote_done_leaves_completion_confidence_gate_to_daemon() {
    with_temp_jcode_home(|| {
        write_test_config("[features]\ntodo_gate_digest = true\n");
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
                content: "Needs validation".to_string(),
                status: "completed".to_string(),
                priority: "high".to_string(),
                blocked_by: Vec::new(),
                assigned_to: None,
                confidence: Some(crate::todo::ConfidenceState::Plausible),
                completion_confidence: Some(crate::todo::ConfidenceState::Plausible),
                confidence_history: Vec::new(),
                waiting_reason: None,
                requires_user_auth: None,
                waiting_on: Vec::new(),
            }],
        )
        .expect("save todos");

        crate::todo::save_goals(
            &app.session.id,
            &[crate::todo::TodoGoal {
                delivery_state: Some(crate::todo::DeliveryState::Delivered),
                autonomy: Some(crate::todo::Autonomy::NecessaryFollowthrough),
                iteration_maturity: Some(crate::todo::IterationMaturity::OutcomeReached),
                feedback_loop_relevance: Some(crate::todo::FeedbackLoopRelevance::Representative),
                feedback_loop_coverage: Some(crate::todo::FeedbackLoopCoverage::MainPaths),
                feedback_loop_traceability: Some(crate::todo::FeedbackLoopTraceability::Complete),
                ..Default::default()
            }],
        )
        .expect("save passing goal");
        app.is_remote = true;
        app.auto_poke_incomplete_todos = true;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(42);
        app.handle_server_event(crate::protocol::ServerEvent::Done { id: 42 }, &mut remote);
        assert!(app.auto_poke_incomplete_todos);
        assert!(!app.pending_queued_dispatch);
        assert!(app.queued_messages.is_empty());
    });
}

#[test]
fn test_remote_poke_status_and_off_update_state() {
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
        app.auto_poke_incomplete_todos = true;
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.current_message_id = Some(42);
        app.pending_queued_dispatch = true;
        app.queued_messages
            .push(super::commands::build_poke_message(
                &super::commands::incomplete_poke_todos(&app),
            ));

        app.input = "/poke status".to_string();
        app.cursor_pos = app.input.len();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("/poke status should succeed remotely");
        assert_eq!(app.status_notice(), Some("Requested remote poke".into()));
        assert!(app.auto_poke_incomplete_todos);

        app.input = "/poke off".to_string();
        app.cursor_pos = app.input.len();
        rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
            .expect("/poke off should succeed remotely");

        // State changes only when the daemon acknowledges its control.
        assert!(app.auto_poke_incomplete_todos);
        assert_eq!(app.status_notice(), Some("Requested remote poke".into()));
        app.handle_server_event(
            crate::protocol::ServerEvent::RuntimeCommandResult {
                id: 2,
                command: "poke".into(),
                data: serde_json::json!({"poke_enabled": false}),
                message: "Auto-poke disabled by daemon".into(),
            },
            &mut remote,
        );
        assert!(!app.auto_poke_incomplete_todos);
    });
}

#[test]
fn test_remote_rewind_lists_display_history_when_session_transcript_is_empty() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.session.messages.clear();
    app.push_display_message(DisplayMessage::user("hello"));
    app.push_display_message(DisplayMessage::assistant("hi\nthere"));

    app.input = "/rewind".to_string();
    app.cursor_pos = app.input.len();
    rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
        .expect("/rewind should be handled remotely");

    let last = app.display_messages().last().expect("history message");
    assert!(last.content.contains("Conversation history:"));
    assert!(last.content.contains("1 👤 User - hello"));
    assert!(last.content.contains("2 🤖 Assistant - hi there"));
    assert_eq!(last.title.as_deref(), Some("Rewind"));
    let rows: Vec<String> =
        crate::tui::ui::render_system_message(last, 100, crate::config::DiffDisplayMode::default())
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
    let first = rows
        .iter()
        .position(|row| row.contains("1 👤 User - hello"))
        .expect("first entry visible");
    let second = rows
        .iter()
        .position(|row| row.contains("2 🤖 Assistant - hi there"))
        .expect("second entry visible");
    assert!(
        first < second,
        "rewind entries must occupy separate ordered rows: {rows:?}"
    );
    assert!(!last.content.contains("No messages in conversation"));
}

#[test]
fn test_remote_rewind_completion_shows_undo_hint_after_history_refresh() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.is_remote = true;
    app.push_display_message(DisplayMessage::user("hello"));
    app.push_display_message(DisplayMessage::assistant("hi there"));

    app.input = "/rewind 1".to_string();
    app.cursor_pos = app.input.len();
    rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
        .expect("/rewind N should be sent remotely");

    app.handle_server_event(
        crate::protocol::ServerEvent::History {
            messages_base_count: None,
            images_unchanged: false,
            id: 1,
            session_id: "session_rewind_remote".to_string(),
            messages: vec![crate::protocol::HistoryMessage {
                response_stats: None,
                role: "user".to_string(),
                content: "hello".to_string(),
                tool_calls: None,
                tool_data: None,
            }],
            images: vec![],
            provider_name: Some("mock".to_string()),
            provider_model: Some("mock-model".to_string()),
            subagent_model: None,
            agent_model_overrides: Default::default(),
            autoreview_enabled: None,
            autojudge_enabled: None,
            available_models: vec![],
            available_model_routes: vec![],
            mcp_servers: vec![],
            skills: vec![],
            total_tokens: None,
            token_usage_totals: None,
            all_sessions: vec![],
            client_count: None,
            is_canary: None,
            reload_recovery: None,
            server_version: None,
            server_name: None,
            server_icon: None,
            server_has_update: None,
            was_interrupted: None,
            connection_type: None,
            status_detail: None,
            upstream_provider: None,
            provider_oauth_email: None,
            provider_oauth_account_label: None,
            resolved_credential: None,
            reasoning_effort: None,
            service_tier: None,
            available_service_tiers: None,
            compaction_mode: crate::config::CompactionMode::Reactive,
            activity: None,
            side_panel: crate::side_panel::SidePanelSnapshot::default(),
            applets: Default::default(),
        },
        &mut remote,
    );

    let last = app
        .display_messages()
        .last()
        .expect("rewind completion notice");
    assert!(last.content.contains("✓ Rewound to message 1"));
    assert!(last.content.contains("Undo anytime with /rewind undo"));
}

#[test]
fn test_remote_done_does_not_challenge_moderate_or_unrecorded_confidence_jumps() {
    use crate::todo::ConfidenceState;
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        for (planning, completion, history) in [
            (
                ConfidenceState::Plausible,
                ConfidenceState::Verified,
                vec![ConfidenceState::Plausible, ConfidenceState::Verified],
            ),
            (
                ConfidenceState::Speculative,
                ConfidenceState::Validated,
                vec![ConfidenceState::Speculative, ConfidenceState::Validated],
            ),
            // Legacy planning/completion disagreement is not a recorded jump.
            (
                ConfidenceState::Speculative,
                ConfidenceState::Verified,
                vec![],
            ),
            (
                ConfidenceState::Speculative,
                ConfidenceState::Verified,
                vec![ConfidenceState::Verified],
            ),
            // Stale history must end at the current completion confidence.
            (
                ConfidenceState::Speculative,
                ConfidenceState::Validated,
                vec![ConfidenceState::Speculative, ConfidenceState::Verified],
            ),
        ] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.auto_poke_incomplete_todos = true;
            app.auto_poke_default_on = false;
            crate::todo::save_todos(
                &app.session.id,
                &[crate::todo::TodoItem {
                    id: "validated-result".into(),
                    content: "Validate the requested result".into(),
                    status: "completed".into(),
                    confidence: Some(planning),
                    completion_confidence: Some(completion),
                    waiting_reason: None,
                    requires_user_auth: None,
                    waiting_on: Vec::new(),
                    confidence_history: history,
                    ..Default::default()
                }],
            )
            .unwrap();
            // Missing goal metadata is not unfinished ownership work either.
            crate::todo::save_goals(&app.session.id, &[]).unwrap();
            for id in 42..44 {
                app.is_processing = true;
                app.status = ProcessingStatus::Streaming;
                app.current_message_id = Some(id);
                app.handle_server_event(crate::protocol::ServerEvent::Done { id }, &mut remote);
                assert!(!app.todo_confidence_spike_challenged);
                assert!(app.queued_messages.is_empty());
                assert!(!app.pending_queued_dispatch);
                app.queued_messages.clear();
                app.pending_queued_dispatch = false;
            }
            assert!(app.auto_poke_incomplete_todos);
            assert!(app.hidden_queued_system_messages.is_empty());
            assert!(
                !app.display_messages()
                    .iter()
                    .any(|message| message.content.contains("Double-checking confidence jumps"))
            );
        }
    });
}

#[test]
fn test_handle_post_connect_marker_without_reload_context_does_not_queue_selfdev_continuation() {
    let _guard = crate::storage::lock_test_env();
    let temp_home = tempfile::TempDir::new().expect("create temp home");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp_home.path());

    let mut app = create_test_app();
    // Exercise history recovery without taking the binary re-exec path.
    app.client_binary_mtime = None;
    assert!(!app.has_newer_binary());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _enter = rt.enter();
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    let session_id = "session_marker_only";
    let jcode_dir = crate::storage::jcode_dir().expect("jcode dir");
    std::fs::write(
        jcode_dir.join(format!("client-reload-pending-{}", session_id)),
        "Reloaded with build test123\n",
    )
    .expect("write client reload marker");

    let mut state = super::remote::RemoteRunState {
        reconnect_attempts: 1,
        ..Default::default()
    };

    rt.block_on(super::remote::handle_post_connect(
        &mut app,
        &mut terminal,
        &mut remote,
        &mut state,
        Some(session_id),
    ))
    .expect("post connect should succeed");

    assert!(app.hidden_queued_system_messages.is_empty());
    assert!(
        !app.display_messages()
            .iter()
            .any(|m| m.content.starts_with("Reload complete - continuing")),
        "marker-only reconnect should not queue selfdev continuation"
    );
    assert!(app.reload_info.is_empty());
    assert!(
        !app.display_messages()
            .iter()
            .any(|m| m.content.contains("✓ Reconnected successfully.")),
        "routine reconnect success should stay out of the transcript"
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}
