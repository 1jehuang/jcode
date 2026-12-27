#[test]
fn test_handle_server_event_updates_status_detail() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_server_event(
        crate::protocol::ServerEvent::StatusDetail {
            detail: "reusing websocket".to_string(),
        },
        &mut remote,
    );

    assert_eq!(app.status_detail.as_deref(), Some("reusing websocket"));
}

#[test]
fn test_overload_status_detail_is_durable_and_deduplicated() {
    assert_durable_status_detail("OpenAI reported server overload. Retrying request.");
}

#[test]
fn test_persistent_fallback_status_detail_is_durable_and_deduplicated() {
    assert_durable_status_detail("Persistent unavailable: OpenAI rejected clock. Retrying at Max.");
}

#[test]
fn test_silent_video_preview_is_durable_and_deduplicated() {
    assert_durable_status_detail(crate::message::video::PREVIEW);
    assert_durable_status_detail(crate::message::video::PREVIEW_OMITTED);
}

fn assert_durable_status_detail(detail: &str) {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let initial_len = app.display_messages.len();

    app.handle_server_event(
        crate::protocol::ServerEvent::StatusDetail {
            detail: detail.into(),
        },
        &mut remote,
    );
    assert_eq!(app.display_messages.len(), initial_len + 1);
    let notice = app.display_messages.last().unwrap();
    assert_eq!(notice.role, "system");
    assert_eq!(notice.content, detail);

    // The local stream path uses the same helper. Ordinary status replacement
    // must neither remove the notice nor defeat replay deduplication.
    app.apply_status_detail("reusing websocket".into());
    app.apply_status_detail(detail.into());
    app.handle_server_event(
        crate::protocol::ServerEvent::StatusDetail {
            detail: detail.into(),
        },
        &mut remote,
    );
    assert_eq!(app.display_messages.len(), initial_len + 1);
    app.apply_status_detail("connected".into());
    assert_eq!(app.status_detail.as_deref(), Some("connected"));
    assert_eq!(app.display_messages.last().unwrap().content, detail);

    // A later failed retry with no committed assistant output must not roll
    // back the notice. Both stream paths use this rollback helper.
    app.rollback_streaming_attempt();
    app.handle_server_event(
        crate::protocol::ServerEvent::RetryRollback { attempt: 2, max: 3 },
        &mut remote,
    );
    assert_eq!(app.display_messages.len(), initial_len + 1);
    assert_eq!(app.display_messages.last().unwrap().content, detail);

    // A later user turn can report a fresh notice without losing old history.
    app.push_display_message(DisplayMessage::user("next turn"));
    app.apply_status_detail(detail.into());
    assert_eq!(app.display_messages.len(), initial_len + 3);
    assert_eq!(app.display_messages.last().unwrap().content, detail);
}

#[test]
fn test_overload_status_detail_requires_exact_prefix() {
    let mut app = create_test_app();
    let initial_len = app.display_messages.len();
    for detail in [
        "reusing websocket",
        "connecting",
        " OpenAI reported server overload",
        "openai reported server overload",
        "Retry: OpenAI reported server overload",
    ] {
        app.apply_status_detail(detail.into());
        assert_eq!(app.status_detail.as_deref(), Some(detail));
        assert_eq!(app.display_messages.len(), initial_len);
    }
}

#[test]
fn test_handle_server_event_transcript_replace_updates_input() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.input = "old draft".to_string();
    app.cursor_pos = app.input.len();

    app.handle_server_event(
        crate::protocol::ServerEvent::Transcript {
            text: "new dictated text".to_string(),
            mode: crate::protocol::TranscriptMode::Replace,
        },
        &mut remote,
    );

    assert_eq!(app.input, "new dictated text");
    assert_eq!(app.cursor_pos, app.input.len());
    assert_eq!(
        app.status_notice(),
        Some("Transcript replaced input".to_string())
    );
}

#[test]
fn test_transcript_replacement_starts_new_typing_undo_step() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    for c in ['d', 'o', 'g'] {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty()).unwrap();
    }
    app.handle_server_event(
        crate::protocol::ServerEvent::Transcript {
            text: "cat".to_string(),
            mode: crate::protocol::TranscriptMode::Replace,
        },
        &mut remote,
    );
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty()).unwrap();
    assert_eq!(app.input(), "cats");
    app.undo_input_change();
    assert_eq!(app.input(), "cat");
}

#[test]
fn test_local_bus_dictation_completion_applies_transcript() {
    let mut app = create_test_app();
    let session_id = app.session.id.clone();
    app.input = "draft".to_string();
    app.cursor_pos = app.input.len();
    app.dictation_in_flight = true;
    app.dictation_request_id = Some("dictation_123".to_string());
    app.dictation_target_session_id = Some(session_id.clone());

    crate::tui::app::local::handle_bus_event(
        &mut app,
        Ok(crate::bus::BusEvent::DictationCompleted {
            dictation_id: "dictation_123".to_string(),
            session_id: Some(session_id),
            text: " dictated text".to_string(),
            mode: crate::protocol::TranscriptMode::Append,
        }),
    );

    assert_eq!(app.input, "draft dictated text");
    assert_eq!(app.status_notice(), Some("Transcript appended".to_string()));
}

/// SwarmStatus snapshots must surface member lifecycle transitions (an agent
/// finishing) as a status notice, scoped to this session's spawn subtree so a
/// shared swarm's unrelated agents stay silent. Live member details render from
/// their own snapshot and must not churn the global transcript cache version.
#[test]
fn test_handle_server_event_swarm_status_announces_member_completion() {
    let member = |id: &str, status: &str, parent: Option<&str>| crate::protocol::SwarmMemberStatus {
        session_id: id.to_string(),
        friendly_name: Some(id.to_string()),
        status: status.to_string(),
        detail: None,
        task_label: None,
        role: None,
        is_headless: Some(true),
        live_attachments: None,
        status_age_secs: Some(1),
        output_tail: None,
        report_back_to_session_id: parent.map(str::to_string),
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: crate::protocol::SwarmMemberRuntime::default(),
    };

    let mut app = create_test_app();
    app.swarm_enabled = true;
    let self_id = app.session.id.clone();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let version_before = app.display_messages_version;

    // First snapshot: two of our workers running plus an unrelated agent.
    let redraw = app.handle_server_event(
        crate::protocol::ServerEvent::SwarmStatus {
            members: vec![
                member("ant", "running", Some(&self_id)),
                member("bat", "running", Some(&self_id)),
                member("stranger", "running", None),
            ],
        },
        &mut remote,
    );
    assert!(redraw, "swarm cards should redraw as soon as members arrive");
    assert_eq!(
        app.display_messages_version, version_before,
        "live swarm snapshots must not invalidate global transcript caches"
    );
    assert_eq!(app.remote_swarm_members.len(), 3);
    assert_eq!(
        app.status_notice(),
        None,
        "first snapshot has no transitions to announce"
    );

    // One of our workers finishes; the unrelated agent also finishes but must
    // not be announced (outside our spawn subtree).
    app.handle_server_event(
        crate::protocol::ServerEvent::SwarmStatus {
            members: vec![
                member("ant", "completed", Some(&self_id)),
                member("bat", "running", Some(&self_id)),
                member("stranger", "completed", None),
            ],
        },
        &mut remote,
    );
    assert_eq!(
        app.status_notice(),
        Some("🐝 ant done · 1/2 active".to_string())
    );
}
