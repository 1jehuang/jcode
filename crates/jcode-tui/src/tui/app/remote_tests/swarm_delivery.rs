fn swarm_dm_notification(sender: &str, body: &str, tldr: Option<&str>) -> ServerEvent {
    ServerEvent::Notification {
        from_session: format!("session_{sender}_123"),
        from_name: Some(sender.to_string()),
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("dm".to_string()),
            channel: None,
            tldr: tldr.map(str::to_string),
        },
        message: format!("DM from {sender}: {body}"),
    }
}

fn soft_interrupt_injected(content: &str, display_role: Option<&str>) -> ServerEvent {
    ServerEvent::SoftInterruptInjected {
        content: content.to_string(),
        display_role: display_role.map(str::to_string),
        point: "A".to_string(),
        tools_skipped: None,
        client_ids: Vec::new(),
    }
}

#[test]
fn file_activity_delivery_uses_metadata_not_a_text_prefix() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let content = "moss edited src/parser.rs +3-1: fix parser";
    handle_server_event(
        &mut app,
        soft_interrupt_injected(content, Some("file_activity")),
        &mut remote,
    );
    let message = app.display_messages().last().unwrap();
    assert_eq!(message.role, "swarm");
    assert_eq!(message.title.as_deref(), Some("File activity · moss"));

    // Identical prose with ordinary system metadata must not be classified
    // as file activity, either live or when history is restored.
    handle_server_event(
        &mut app,
        soft_interrupt_injected(content, Some("system")),
        &mut remote,
    );
    assert_eq!(app.display_messages().last().unwrap().role, "system");
    let mut messages = vec![crate::tui::DisplayMessage::system(content)];
    super::super::remote_notifications::normalize_swarm_delivery_messages(&mut messages);
    assert_eq!(messages[0].role, "system");
}

#[test]
fn every_system_and_background_delivery_adds_an_entry() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    for role in ["system", "background_task"] {
        for _ in 0..2 {
            let before = app.display_messages().len();
            handle_server_event(
                &mut app,
                soft_interrupt_injected("notification without a structured payload", Some(role)),
                &mut remote,
            );
            assert_eq!(app.display_messages().len(), before + 1);
            assert_eq!(app.display_messages().last().unwrap().role, role);
        }
    }
}

#[test]
fn confirmed_memory_delivery_is_visible_with_local_memory_disabled() {
    let mut app = create_test_app();
    app.memory_enabled = false;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let before = app.display_messages().len();
    handle_server_event(
        &mut app,
        ServerEvent::MemoryInjected {
            count: 1,
            prompt: "A remembered preference".to_string(),
            display_prompt: None,
            prompt_chars: 22,
            computed_age_ms: 0,
        },
        &mut remote,
    );
    assert_eq!(app.display_messages().len(), before + 1);
    assert_eq!(app.display_messages().last().unwrap().role, "memory");
}

#[test]
fn background_delivery_survives_transcript_restore() {
    let mut app = create_test_app();
    let content = "**Background task** `abc123` · `bash` · ✓ completed · 1s · exit 0";
    app.replace_display_messages(vec![
        crate::tui::DisplayMessage::background_task(content),
        crate::tui::DisplayMessage::user(content),
        crate::tui::DisplayMessage::system(content),
    ]);
    assert_eq!(app.display_messages().len(), 3);
    for message in app.display_messages() {
        assert_eq!(message.content, content);
        assert_eq!(message.role, "background_task");
    }
}

#[test]
fn agent_completion_wakes_never_become_user_prompts() {
    use crate::tui::DisplayMessage;
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let content = "Agent jaguar finished their work and is ready for more.\n\nRecent output (automatically captured):\nAll tests passed.\n\nUse assign_task to give them more work.";
    app.push_display_message(DisplayMessage::swarm(
        "Swarm · jaguar",
        jcode_tui_messages::collapse_long_swarm_content(content),
    ));
    let before = app.display_messages().len();
    for (index, role) in [None, Some("user"), Some("system")].into_iter().enumerate() {
        handle_server_event(
            &mut app,
            soft_interrupt_injected(content, role),
            &mut remote,
        );
        assert_eq!(app.display_messages().last().unwrap().role, "swarm");
        assert_eq!(app.display_messages().len(), before + index + 1);
    }
    app.replace_display_messages(vec![
        DisplayMessage::user("actual user prompt"),
        DisplayMessage::user(content),
        DisplayMessage::system("Agent owl stopped.\n\nNo recent assistant output was captured. Use summary/read_context to inspect results or stop to remove them."),
        DisplayMessage::user("Agent jaguar finished their work and is ready for more."),
    ]);
    let roles: Vec<_> = app
        .display_messages()
        .iter()
        .map(|m| m.role.as_str())
        .collect();
    assert_eq!(roles, ["user", "swarm", "swarm", "user"]);
}

#[test]
fn agent_completion_wakes_do_not_acknowledge_identical_client_input() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let content = "Agent jaguar completed their work.\n\nFinal response:\nTests passed.";
    for role in [None, Some("user")] {
        app.pending_soft_interrupts.push(content.into());
        handle_server_event(
            &mut app,
            soft_interrupt_injected(content, role),
            &mut remote,
        );
        assert_eq!(app.display_messages().last().unwrap().role, "swarm");
        assert_eq!(app.pending_soft_interrupts, [content]);

        handle_server_event(
            &mut app,
            ServerEvent::SoftInterruptInjected {
                content: content.into(),
                display_role: role.map(str::to_owned),
                point: "A".into(),
                tools_skipped: None,
                client_ids: vec!["client-paste".into()],
            },
            &mut remote,
        );
        assert_eq!(app.display_messages().last().unwrap().role, "user");
        assert!(app.pending_soft_interrupts.is_empty());
    }
}

#[test]
fn lane_aware_completion_handoff_is_a_swarm_row() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let content = "Agent jaguar finished their work and is ready for more.\n\nLane plan:\nPhase 1 · security: 1/2 completed\n- [pending] Live acceptance\n\nFinal response:\nOffline tests passed. Live acceptance unverified.";
    handle_server_event(
        &mut app,
        soft_interrupt_injected(content, None),
        &mut remote,
    );
    let message = app.display_messages().last().unwrap();
    assert_eq!(message.role, "swarm");
    assert!(
        crate::tui::app::remote_notifications::swarm_display_full_body(&message.content)
            .contains("[pending] Live acceptance")
    );
}

fn assert_no_long_rows(app: &crate::tui::app::App) {
    for message in app.display_messages() {
        if message.role == "swarm" {
            let lines = crate::tui::ui::render_swarm_message(
                message,
                100,
                crate::config::DiffDisplayMode::Off,
            );
            assert_eq!(lines.len(), 1, "swarm row must be one row: {message:?}");
        } else {
            assert!(
                !message.content.contains("DM from"),
                "raw DM text leaked into a {} row: {:?}",
                message.role,
                message.content
            );
        }
    }
}

#[test]
fn injected_swarm_dm_adds_delivery_entry_after_its_notification_card() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    let body = "Finished the parser refactor. ".repeat(15) + "\n\nDetails follow.";
    handle_server_event(
        &mut app,
        swarm_dm_notification("fox", &body, Some("parser refactor done")),
        &mut remote,
    );
    let before = app.display_messages().len();
    handle_server_event(
        &mut app,
        soft_interrupt_injected(&format!("DM from fox: {body}"), Some("system")),
        &mut remote,
    );
    assert_eq!(
        app.display_messages().len(),
        before + 1,
        "model delivery must add a row even after a receipt notification"
    );
    assert_no_long_rows(&app);
}

#[test]
fn claude_peer_message_renders_body_without_channel_metadata_or_reply_instructions() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let body = "Review the parser changes. ".repeat(30) + "\n\nTests passed.";
    let envelope = format!(
        "<channel source=\"claude-peers\" from_cwd=\"/tmp/Jobzy &quot;work&quot;\" from_id=\"peer-123\" from_name=\"fox &amp; owl\">\n{body}\n</channel>"
    );
    for content in [
        envelope.clone(),
        format!(
            "{envelope}\n\n<system-reminder>\nReply with the tool from the server named in source.\n</system-reminder>"
        ),
    ] {
        handle_server_event(
            &mut app,
            soft_interrupt_injected(&content, Some("system")),
            &mut remote,
        );
        let row = app.display_messages().last().unwrap();
        assert_eq!(row.role, "swarm");
        assert_eq!(row.title.as_deref(), Some("DM from fox & owl"));
        let full_body =
            crate::tui::app::remote_notifications::swarm_display_full_body(&row.content);
        assert_eq!(full_body, body);
        assert!(!row.content.contains("from_cwd"));
        assert_no_long_rows(&app);
        // Restored display snapshots pass through the same shared renderer.
        app.replace_display_messages(vec![crate::tui::DisplayMessage::system(content)]);
        assert_eq!(
            app.display_messages()[0].title.as_deref(),
            Some("DM from fox & owl")
        );
        assert_eq!(
            crate::tui::app::remote_notifications::swarm_display_full_body(
                &app.display_messages()[0].content
            ),
            body
        );
    }
    let before = app.display_messages().len();
    handle_server_event(
        &mut app,
        soft_interrupt_injected(
            "<system-reminder>\nAnother agent on this machine sent you this message. Reply with the tool from the server named in source, using the sender's from_id, then continue.\n</system-reminder>",
            Some("system"),
        ),
        &mut remote,
    );
    assert_eq!(
        app.display_messages().len(),
        before,
        "legacy routing reminder is hidden after the peer row"
    );
}

#[test]
fn injected_system_reminder_never_shows_raw_tags() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    // The reply-routing reminder after a swarm delivery adds no row.
    handle_server_event(
        &mut app,
        soft_interrupt_injected("Cross-swarm DM from fox (swarm 'a'): done", Some("system")),
        &mut remote,
    );
    let before = app.display_messages().len();
    assert_eq!(app.display_messages().last().unwrap().role, "swarm");
    handle_server_event(
        &mut app,
        soft_interrupt_injected(
            "<system-reminder>\nYou just received a cross-swarm direct message from fox in swarm 'a'. To reply, use swarm action=dm with to_swarm='a' and to_session='session_fox'.\n</system-reminder>",
            Some("system"),
        ),
        &mut remote,
    );
    assert_eq!(app.display_messages().len(), before);

    // Any other reminder keeps its own row, minus the tags.
    app.push_display_message(crate::tui::DisplayMessage::system("unrelated notice"));
    handle_server_event(
        &mut app,
        soft_interrupt_injected(
            "<system-reminder>\nContinue the mission.\n</system-reminder>",
            Some("system"),
        ),
        &mut remote,
    );
    let last = app.display_messages().last().unwrap();
    assert_eq!(last.role, "system");
    assert_eq!(last.content, "Continue the mission.");
}

#[test]
fn injected_swarm_dm_without_card_renders_one_collapsed_row() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    let body = "word ".repeat(200);
    handle_server_event(
        &mut app,
        soft_interrupt_injected(&format!("DM from owl: {body}"), Some("system")),
        &mut remote,
    );
    let last = app.display_messages().last().expect("row");
    assert_eq!(last.role, "swarm");
    assert_eq!(last.title.as_deref(), Some("DM from owl"));
    assert_no_long_rows(&app);
}

#[test]
fn restored_display_snapshot_normalizes_only_raw_swarm_deliveries() {
    use crate::tui::DisplayMessage;
    let mut app = create_test_app();
    let body = "Detailed implementation report. ".repeat(40);
    let encoded = jcode_tui_messages::encode_collapsible_swarm_content("report", &body);
    let expanded = jcode_tui_messages::toggle_collapsible_swarm_content(&encoded).unwrap();
    app.replace_display_messages(vec![
        DisplayMessage::system(format!("DM from hatchling: {body}")),
        DisplayMessage::user(format!("#parser from owl: {body}")),
        DisplayMessage::assistant(format!("DM from fox: {body}")),
        DisplayMessage::swarm("DM from sheep", expanded.clone()),
    ]);
    let messages = app.display_messages();
    for message in &messages[..2] {
        assert_eq!(message.role, "swarm");
        assert_eq!(
            crate::tui::ui::render_swarm_message(
                message,
                100,
                crate::config::DiffDisplayMode::Off,
            ).len(),
            1,
        );
    }
    assert_eq!(messages[2].role, "assistant");
    assert_eq!(messages[3].content, expanded);
}

#[test]
fn history_restore_renders_swarm_deliveries_as_one_row() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    let mut history = startup_history("history-session");
    if let ServerEvent::History { messages, .. } = &mut history {
        let long = "Investigated the flaky test in depth. ".repeat(20);
        for (role, content) in [
            ("user", format!("DM from fox: {long}")),
            ("system", format!("#parser from owl: {long}")),
            ("user", "please review my change".to_string()),
            ("assistant", format!("DM from fox: {long}")),
        ] {
            messages.push(crate::protocol::HistoryMessage {
                response_stats: None,
                role: role.to_string(),
                content,
                tool_calls: None,
                tool_data: None,
            });
        }
    }
    handle_server_event(&mut app, history, &mut remote);

    let roles: Vec<(String, Option<String>)> = app
        .display_messages()
        .iter()
        .map(|m| (m.role.clone(), m.title.clone()))
        .collect();
    assert!(
        roles.contains(&("swarm".to_string(), Some("DM from fox".to_string()))),
        "{roles:?}"
    );
    assert!(
        roles.contains(&("swarm".to_string(), Some("#parser · owl".to_string()))),
        "{roles:?}"
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "user" && m.content == "please review my change"),
        "ordinary user prompts are untouched: {roles:?}"
    );
    assert!(
        app.display_messages()
            .iter()
            .any(|m| m.role == "assistant" && m.content.starts_with("DM from fox")),
        "assistant text is never rewritten: {roles:?}"
    );
    for message in app.display_messages().iter().filter(|m| m.role == "swarm") {
        let lines =
            crate::tui::ui::render_swarm_message(message, 100, crate::config::DiffDisplayMode::Off);
        assert_eq!(lines.len(), 1, "{message:?}");
    }
}

#[test]
fn todo_adoption_reminder_is_a_compact_system_row_live() {
    assert_compact_reminder_live(crate::todo::TODO_ADOPTION_NUDGE_MESSAGE);
}

#[test]
fn swarm_parallelism_reminder_is_a_compact_system_row_live() {
    assert_compact_reminder_live(crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE);
}

fn assert_compact_reminder_live(reminder: &str) {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    let tagged = format!("<system-reminder>{reminder}</system-reminder>");
    for (body, role) in [
        (reminder, Some("system")),
        (reminder, None),
        (&tagged, Some("user")),
    ] {
        handle_server_event(&mut app, soft_interrupt_injected(body, role), &mut remote);
        let row = app.display_messages().last().unwrap();
        assert_eq!(row.role, "system");
        assert_eq!(
            row.content,
            crate::todo::auto_poke_display_summary(reminder).unwrap()
        );
        handle_server_event(
            &mut app,
            soft_interrupt_injected("Use the todo tool", None),
            &mut remote,
        );
        assert_eq!(app.display_messages().last().unwrap().role, "user");
    }
}
