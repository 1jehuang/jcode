use super::*;
use crate::tui::app::tests::create_test_app;
use crate::tui::backend::RemoteConnection;

#[test]
fn local_tool_registration_error_is_visible_without_settling_active_turn() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    let mut app = create_test_app();
    let mut remote = RemoteConnection::dummy();
    app.is_processing = true;
    app.current_message_id = Some(99);
    app.input = "unsent draft".into();
    remote.local_tools_request = Some(42);
    assert!(handle_server_event(
        &mut app,
        ServerEvent::Error {
            id: 42,
            message: "Session is busy".into(),
            retry_after_secs: None,
        },
        &mut remote,
    ));
    assert!(remote.local_tools_request.is_none());
    assert!(!remote.jarvis_tools_configured);
    assert!(app.is_processing);
    assert_eq!(app.current_message_id, Some(99));
    assert_eq!(app.input, "unsent draft");
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("registration failed")
    );
    remote.local_tools_request = Some(43);
    assert!(!handle_server_event(
        &mut app,
        ServerEvent::Ack { id: 43 },
        &mut remote
    ));
    assert!(remote.local_tools_request.is_none());
    assert!(app.is_processing);
}

#[test]
fn stale_terminals_cannot_settle_or_touch_newer_work() {
    let mut app = create_test_app();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    let mut remote = RemoteConnection::dummy();
    app.is_processing = true;
    app.current_message_id = Some(99);
    app.status = ProcessingStatus::Sending;
    app.input = "unsent draft".into();
    app.replace_streaming_text("partial response".into());
    let activity = app.last_stream_activity;
    for event in [
        ServerEvent::Done { id: 98 },
        ServerEvent::Error {
            id: 98,
            message: "late failure".into(),
            retry_after_secs: None,
        },
        ServerEvent::Done { id: 100 },
    ] {
        assert!(!handle_server_event(&mut app, event, &mut remote));
        assert!(app.is_processing);
        assert_eq!(app.current_message_id, Some(99));
        assert!(matches!(app.status, ProcessingStatus::Sending));
        assert_eq!(app.input, "unsent draft");
        assert_eq!(app.streaming_text(), "partial response");
        assert_eq!(app.last_stream_activity, activity);
    }
    // Positive control: current terminal still settles the active turn.
    handle_server_event(&mut app, ServerEvent::Done { id: 99 }, &mut remote);
    assert!(!app.is_processing);
    assert_eq!(app.current_message_id, None);
}

#[test]
fn runtime_command_error_preserves_active_turn_and_clears_request_ownership() {
    let mut app = create_test_app();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut remote = RemoteConnection::dummy();
        let id = remote
            .runtime_command("config", vec!["invalid".into()])
            .await
            .unwrap();
        app.is_processing = true;
        app.pending_turn = true;
        app.current_message_id = Some(99);
        app.status = ProcessingStatus::Sending;
        app.input = "unsent draft".into();
        app.replace_streaming_text("partial response".into());
        let activity = app.last_stream_activity;
        assert!(handle_server_event(
            &mut app,
            ServerEvent::Error {
                id,
                message: "Session is busy. Retry this command after the current turn.".into(),
                retry_after_secs: None,
            },
            &mut remote
        ));
        assert!(app.is_processing);
        assert!(app.pending_turn);
        assert_eq!(app.current_message_id, Some(99));
        assert!(matches!(app.status, ProcessingStatus::Sending));
        assert_eq!(app.input, "unsent draft");
        assert_eq!(app.streaming_text(), "partial response");
        assert_eq!(app.last_stream_activity, activity);
        assert_eq!(app.display_messages.last().unwrap().role, "error");
        assert!(!remote.finish_runtime_command(id));

        let id = remote
            .runtime_command("poke", vec!["status".into()])
            .await
            .unwrap();
        assert!(handle_server_event(
            &mut app,
            ServerEvent::RuntimeCommandResult {
                id,
                command: "poke".into(),
                data: serde_json::json!({}),
                message: "Stopped".into(),
            },
            &mut remote
        ));
        assert!(!remote.finish_runtime_command(id));
        assert!(app.is_processing);
    });
}

#[test]
fn remote_poke_response_synchronizes_toggle_without_disrupting_turn() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime_guard = runtime.enter();
    let mut app = create_test_app();
    let mut remote = RemoteConnection::dummy();
    app.is_processing = true;
    app.current_message_id = Some(99);
    app.input = "unsent draft".into();
    for enabled in [false, true, false] {
        assert!(handle_server_event(
            &mut app,
            ServerEvent::RuntimeCommandResult {
                id: 42,
                command: "poke".into(),
                data: serde_json::json!({"poke_enabled": enabled, "server_owned": true}),
                message: "Remote poke updated".into(),
            },
            &mut remote,
        ));
        assert_eq!(app.auto_poke_incomplete_todos, enabled);
        assert_eq!(app.auto_poke_default_on, enabled);
        assert!(app.is_processing);
        assert_eq!(app.current_message_id, Some(99));
        assert_eq!(app.input, "unsent draft");
        assert!(app.queued_messages.is_empty());
    }
}

#[test]
fn runtime_command_result_renders_without_starting_or_disrupting_turn() {
    let runtime = tokio::runtime::Runtime::new().unwrap();

    for active in [false, true] {
        let mut app = create_test_app();
        let _runtime_guard = runtime.enter();
        let mut remote = RemoteConnection::dummy();
        app.input = "draft prompt".into();
        app.is_processing = active;
        app.status = if active {
            ProcessingStatus::Sending
        } else {
            ProcessingStatus::Idle
        };
        app.current_message_id = active.then_some(99);
        let activity = app.last_stream_activity;
        let count = app.display_messages.len();
        let event: ServerEvent = serde_json::from_value(serde_json::json!({
            "type": "runtime_command_result", "id": 42, "command": "agents",
            "data": {"enabled": true}, "message": "Agents enabled\nDaemon configuration updated."
        }))
        .unwrap();

        assert!(handle_server_event(&mut app, event, &mut remote));
        assert_eq!(app.display_messages.len(), count + 1);
        let notice = app.display_messages.last().unwrap();
        assert_eq!(notice.role, "system");
        assert_eq!(
            notice.content,
            "Agents enabled\nDaemon configuration updated."
        );
        assert_eq!(app.is_processing, active);
        assert_eq!(matches!(app.status, ProcessingStatus::Sending), active);
        assert_eq!(app.current_message_id, active.then_some(99));
        assert_eq!(app.last_stream_activity, activity);
        assert_eq!(app.input, "draft prompt");
    }
}

/// `/skills` in a non-SSH daemon session asks the daemon to reload its shared
/// registry (`RuntimeCommand::Skills`). The daemon answers with a
/// `RuntimeCommandResult` whose `data.skills` is the reloaded snapshot, so the
/// client must adopt it into `remote_skills` (sorted), drop the memoized
/// slash-command candidates, and still render the daemon's report. This is the
/// shape `agent.runtime_skills_snapshot()` produces.
#[test]
fn remote_runtime_command_result_updates_remote_skills() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime_guard = runtime.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_skills = vec!["stale-skill".into()];
    let mut remote = RemoteConnection::dummy();
    // Warm the slash-command candidate cache so the test can observe the
    // invalidation rather than a cache that was never populated.
    app.input = "/".into();
    app.advance_command_suggestions_epoch();
    assert!(
        app.command_suggestions()
            .iter()
            .any(|(command, _)| command == "/stale-skill"),
        "fixture: the stale remote skill must be a candidate before the reload"
    );
    assert!(app.command_candidates_cache.borrow().is_some());
    let count = app.display_messages.len();

    assert!(handle_server_event(
        &mut app,
        ServerEvent::RuntimeCommandResult {
            id: 42,
            command: "skills".into(),
            data: serde_json::json!({
                "skills": [
                    {"name": "beta", "description": "b", "path": "/b", "allowed_tools": []},
                    {"name": "alpha", "description": "a", "path": "/a", "allowed_tools": []}
                ],
                "load_errors": []
            }),
            message: "Reloaded 2 skills".into(),
        },
        &mut remote,
    ));
    assert_eq!(app.remote_skills, vec!["alpha", "beta"]);
    assert!(
        app.command_candidates_cache.borrow().is_none(),
        "the reload changed the skill set, so the candidate cache must be dropped"
    );
    app.input = "/".into();
    app.advance_command_suggestions_epoch();
    let commands: Vec<String> = app
        .command_suggestions()
        .into_iter()
        .map(|(command, _)| command)
        .collect();
    assert!(commands.contains(&"/alpha".to_string()), "{commands:?}");
    assert!(commands.contains(&"/beta".to_string()), "{commands:?}");
    assert!(
        !commands.contains(&"/stale-skill".to_string()),
        "{commands:?}"
    );
    assert_eq!(app.display_messages.len(), count + 1);
    let notice = app.display_messages.last().unwrap();
    assert_eq!(notice.role, "system");
    assert_eq!(notice.content, "Reloaded 2 skills");
    assert!(!app.is_processing);
    assert!(app.queued_messages.is_empty());
}

/// A malformed or absent `skills` payload must never panic or wipe the last
/// known skill list; the daemon's report is still shown.
#[test]
fn remote_runtime_command_result_skills_payload_is_parsed_defensively() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime_guard = runtime.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    let mut remote = RemoteConnection::dummy();

    for (step, data) in [
        serde_json::json!({}),
        serde_json::json!({"skills": null}),
        serde_json::json!({"skills": "alpha"}),
        serde_json::json!({"skills": {"name": "alpha"}}),
    ]
    .into_iter()
    .enumerate()
    {
        app.remote_skills = vec!["kept-skill".into()];
        let count = app.display_messages.len();
        // Distinct text per step: the transcript coalesces consecutive
        // identical system notices, which would hide the "still shown" check.
        let report = format!("Reloaded (step {step})");
        assert!(handle_server_event(
            &mut app,
            ServerEvent::RuntimeCommandResult {
                id: 7,
                command: "skills".into(),
                data: data.clone(),
                message: report.clone(),
            },
            &mut remote,
        ));
        assert_eq!(app.remote_skills, vec!["kept-skill"], "{data}");
        assert_eq!(app.display_messages.len(), count + 1, "{data}");
        let notice = app.display_messages.last().unwrap();
        assert_eq!(notice.role, "system", "{data}");
        assert_eq!(notice.content, report, "{data}");
    }

    // Non-object entries and nameless/non-string names are skipped; valid
    // entries are still adopted and the result is sorted.
    assert!(handle_server_event(
        &mut app,
        ServerEvent::RuntimeCommandResult {
            id: 8,
            command: "skills".into(),
            data: serde_json::json!({
                "skills": [
                    "not-an-object",
                    null,
                    {"description": "no name"},
                    {"name": 42},
                    {"name": "zeta"},
                    {"name": "gamma"}
                ]
            }),
            message: "Reloaded (mixed)".into(),
        },
        &mut remote,
    ));
    assert_eq!(app.remote_skills, vec!["gamma", "zeta"]);

    // An empty array is a legitimate (authoritative) answer: no skills.
    assert!(handle_server_event(
        &mut app,
        ServerEvent::RuntimeCommandResult {
            id: 9,
            command: "skills".into(),
            data: serde_json::json!({"skills": []}),
            message: "Reloaded (empty)".into(),
        },
        &mut remote,
    ));
    assert!(app.remote_skills.is_empty());

    // The existing `poke` branch is untouched by the skills handling.
    assert!(handle_server_event(
        &mut app,
        ServerEvent::RuntimeCommandResult {
            id: 10,
            command: "poke".into(),
            data: serde_json::json!({"poke_enabled": true, "server_owned": true}),
            message: "Remote poke updated".into(),
        },
        &mut remote,
    ));
    assert!(app.auto_poke_incomplete_todos);
    assert!(app.auto_poke_default_on);
}

/// Direct coverage of the snapshot parser, including `data` that is not an
/// object at all (the daemon's report field is still rendered for those).
#[test]
fn skills_from_runtime_snapshot_matches_daemon_shape_and_never_panics() {
    use super::skills_from_runtime_snapshot;
    assert_eq!(
        skills_from_runtime_snapshot(&serde_json::json!({
            "skills": [
                {"name": "b", "description": "d", "path": "/p", "allowed_tools": ["bash"]},
                {"name": "a", "description": "d", "path": "/q", "allowed_tools": []},
                {"name": "b"}
            ],
            "endorsed": [], "active_skill": null
        })),
        Some(vec!["a".to_string(), "b".to_string()])
    );
    assert_eq!(
        skills_from_runtime_snapshot(&serde_json::json!({"skills": []})),
        Some(Vec::new())
    );
    for data in [
        serde_json::json!({}),
        serde_json::json!(null),
        serde_json::json!("skills"),
        serde_json::json!({"skills": null}),
        serde_json::json!({"skills": "a"}),
        serde_json::json!({"skills": {"name": "a"}}),
    ] {
        assert_eq!(skills_from_runtime_snapshot(&data), None, "{data}");
    }
    assert_eq!(
        skills_from_runtime_snapshot(&serde_json::json!({
            "skills": ["x", null, 7, {}, {"name": ""}, {"name": 1}, {"name": "z"}]
        })),
        Some(vec!["z".to_string()])
    );
}
