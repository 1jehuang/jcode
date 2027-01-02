// Session-local prompt journal + Ctrl+R reverse search tests
// ====================================================================

#[test]
fn test_prompt_history_records_only_new_prompts_and_moves_repeats_to_front() {
    let mut app = create_test_app();

    app.record_prompt_history("first");
    app.record_prompt_history("second");
    app.record_prompt_history("first"); // repeat: moves to front, no duplicate

    let history = app.persisted_prompt_history.clone().unwrap();
    assert_eq!(history, vec!["second".to_string(), "first".to_string()]);
}

#[test]
fn prompt_history_live_peer_repeat_survives_restored_history_and_reload() {
    use crate::tui::app::prompt_history::load_from_path;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peer-recall.jsonl");
    let mut app = create_test_app();
    app.is_remote = true;
    app.prompt_history_scope.persistence_test_path = Some(path.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(
        delta_history_event(
            "peer-recall",
            vec![crate::protocol::HistoryMessage {
                role: "user".into(),
                content: "restored".into(),
                tool_calls: None,
                tool_data: None,
                response_stats: None,
            }],
            None,
        ),
        &mut remote,
    );
    assert_eq!(app.remote_session_id.as_deref(), Some("peer-recall"));
    assert_eq!(app.merged_prompt_history(), ["restored"]);
    for content in ["A", "B", "A"] {
        app.handle_server_event(
            crate::protocol::ServerEvent::PeerUserMessage {
                content: content.into(),
                session_id: Some("peer-recall".into()),
            },
            &mut remote,
        );
    }
    app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(app.input, "A");
    assert_eq!(app.merged_prompt_history(), ["restored", "B", "A"]);
    drop(app);
    assert_eq!(load_from_path(&path), ["restored", "B", "A"]);
    drop(guard);
    let mut reopened = create_test_app();
    reopened.session.id = "peer-recall".into();
    reopened.prompt_history_scope.persistence_test_path = Some(path);
    reopened.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
    assert_eq!(reopened.input, "A");
    assert_eq!(reopened.merged_prompt_history(), ["restored", "B", "A"]);
}

#[test]
fn test_prompt_history_skips_slash_shell_and_empty_inputs() {
    let mut app = create_test_app();

    app.record_prompt_history("/help");
    app.record_prompt_history("!ls -la");
    app.record_prompt_history("   ");
    app.record_prompt_history("");
    app.record_prompt_history("hf_0123456789abcdefABCDEF");

    assert_eq!(
        app.persisted_prompt_history.as_deref().unwrap_or_default(),
        &[] as &[String]
    );
}

#[test]
fn chat_key_never_becomes_an_echo_undo_or_historical_prompt() {
    let key = "hf_0123456789abcdefABCDEF";
    let mut app = create_test_app();
    let before = app.session.messages.len();
    app.handle_paste(key.to_owned());
    assert!(app.input.is_empty());
    assert!(
        app.display_messages
            .last()
            .unwrap()
            .content
            .contains("Hugging Face")
    );
    app.set_input_for_test(key);
    app.remember_input_undo_state();
    app.submit_input();
    app.undo_input_change();
    assert!(app.input.is_empty());
    assert!(
        app.display_messages
            .iter()
            .all(|m| !m.content.contains(key))
    );
    assert_eq!(before, app.session.messages.len());
    assert!(!app.is_processing);
    assert!(app.merged_prompt_history().is_empty());
    app.persisted_prompt_history = Some(vec![key.into(), "hello".into()]);
    assert_eq!(app.merged_prompt_history(), ["hello"]);
}

#[test]
fn chat_key_is_not_sent_queued_or_forked_by_either_enter_shortcut() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let key = "hf_0123456789abcdefABCDEF";
    for modifiers in [KeyModifiers::NONE, KeyModifiers::CONTROL] {
        for connected in [false, true] {
            for (busy, fork) in [(false, false), (true, false), (true, true)] {
                let mut app = create_test_app();
                app.is_remote = connected;
                app.is_processing = busy;
                app.route_next_prompt_to_new_session = fork;
                app.input = "[pasted 5 lines]".into();
                app.pasted_contents = vec![format!("\n\n{key}\n\n\n")];
                app.cursor_pos = app.input.len();
                if connected {
                    let mut connection = crate::tui::backend::RemoteConnection::dummy();
                    let next = connection.next_request_id_for_test();
                    rt.block_on(remote::handle_remote_key(
                        &mut app,
                        KeyCode::Enter,
                        modifiers,
                        &mut connection,
                    ))
                    .unwrap();
                    assert_eq!(connection.next_request_id_for_test(), next);
                } else {
                    app.handle_key(KeyCode::Enter, modifiers).unwrap();
                }
                assert_eq!(app.route_next_prompt_to_new_session, fork);
                assert!(app.input.is_empty() && app.pasted_contents.is_empty());
                assert!(app.queued_messages.is_empty() && app.interleave_message.is_none());
                assert!(app.merged_prompt_history().is_empty());
                assert!(
                    app.display_messages
                        .last()
                        .unwrap()
                        .content
                        .contains("/login key")
                );
            }
        }
    }
    let mut app = create_test_app();
    app.set_input_for_test(key);
    remote::handle_disconnected_key(&mut app, KeyCode::Enter, KeyModifiers::NONE).unwrap();
    assert!(app.queued_messages.is_empty() && app.input.is_empty());
}

#[test]
fn chat_key_guard_preserves_explicit_login_instead_of_queueing_it() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    // An ambiguous key asks which provider to use without saving or validating it.
    let mut app = create_test_app();
    app.is_remote = true;
    app.is_processing = true;
    app.pending_login = Some(PendingLogin::AutoApiKey);
    let key = "sk-0123456789abcdefABCDEF";
    app.handle_paste(key.into());
    let mut connection = crate::tui::backend::RemoteConnection::dummy();
    let next = connection.next_request_id_for_test();
    rt.block_on(remote::handle_remote_key(
        &mut app,
        KeyCode::Enter,
        KeyModifiers::CONTROL,
        &mut connection,
    ))
    .unwrap();
    assert!(matches!(
        app.pending_login,
        Some(PendingLogin::ApiKeyChooseProvider { .. })
    ));
    assert_eq!(connection.next_request_id_for_test(), next);
    assert!(app.queued_messages.is_empty() && app.merged_prompt_history().is_empty());
    assert!(
        app.display_messages
            .iter()
            .all(|m| !m.content.contains(key))
    );
}

#[test]
fn test_prompt_history_skips_pending_login_input() {
    let mut app = create_test_app();
    app.pending_login = Some(PendingLogin::Gemini {
        verifier: "v".to_string(),
        expected_state: None,
        redirect_uri: "http://localhost".to_string(),
    });

    app.record_prompt_history("sk-secret-value");

    assert_eq!(
        app.persisted_prompt_history.as_deref().unwrap_or_default(),
        &[] as &[String]
    );
}

#[test]
fn test_up_arrow_recalls_session_journal_after_transcript_truncation() {
    let mut app = create_test_app();
    // Journal entries removed from this session's visible conversation.
    app.persisted_prompt_history = Some(vec![
        "old session prompt".to_string(),
        "newer old prompt".to_string(),
    ]);
    // Current session has one prompt.
    app.display_messages = vec![DisplayMessage::user("current prompt")];
    app.bump_display_messages_version();

    app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();
    assert_eq!(app.input, "current prompt");

    app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();
    assert_eq!(app.input, "newer old prompt");

    app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();
    assert_eq!(app.input, "old session prompt");

    app.handle_key(KeyCode::Down, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "newer old prompt");
}

#[test]
fn test_prompt_history_does_not_reorder_journal_from_visible_transcript() {
    let mut app = create_test_app();
    app.persisted_prompt_history =
        Some(vec!["shared prompt".to_string(), "unique old".to_string()]);
    app.display_messages = vec![DisplayMessage::user("shared prompt")];
    app.bump_display_messages_version();

    let merged = app.merged_prompt_history();
    assert_eq!(
        merged,
        vec!["shared prompt".to_string(), "unique old".to_string()]
    );
}

#[test]
fn test_ctrl_r_opens_history_search_and_enter_inserts_selection() {
    let mut app = create_test_app();
    app.persisted_prompt_history = Some(vec![
        "fix the login bug".to_string(),
        "write more tests".to_string(),
    ]);

    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.prompt_history_search.is_some());
    // Readline-style: no results until the user types a query.
    assert!(
        app.prompt_history_search
            .as_ref()
            .unwrap()
            .matches
            .is_empty()
    );

    // Type a query that matches only the older prompt.
    for c in "login".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    let state = app.prompt_history_search.as_ref().unwrap();
    assert_eq!(state.matches, vec!["fix the login bug".to_string()]);
    // The selected match previews live in the input line.
    assert_eq!(app.input, "fix the login bug");

    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();
    assert!(app.prompt_history_search.is_none());
    assert_eq!(app.input, "fix the login bug");
    assert_eq!(app.cursor_pos, app.input.len());
}

#[test]
fn test_history_search_esc_cancels_without_touching_input() {
    let mut app = create_test_app();
    app.persisted_prompt_history = Some(vec!["some prompt".to_string()]);
    app.input = "draft".to_string();
    app.cursor_pos = app.input.len();

    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.prompt_history_search.is_some());

    // Typing a matching query previews the match in the input line...
    for c in "some".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    assert_eq!(app.input, "some prompt");

    // ...but Esc restores the original draft.
    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();
    assert!(app.prompt_history_search.is_none());
    assert_eq!(app.input, "draft");
    assert_eq!(app.cursor_pos, "draft".len());
}

#[test]
fn test_history_search_up_down_moves_selection() {
    let mut app = create_test_app();
    app.persisted_prompt_history = Some(vec![
        "prompt alpha".to_string(),
        "prompt beta".to_string(),
        "prompt gamma".to_string(),
    ]);

    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    // Type a query matching all three prompts; newest-first order is
    // [gamma, beta, alpha].
    for c in "prompt".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    assert_eq!(app.prompt_history_search.as_ref().unwrap().selected, 0);
    assert_eq!(app.input, "prompt gamma");

    app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();
    assert_eq!(app.prompt_history_search.as_ref().unwrap().selected, 1);
    assert_eq!(app.input, "prompt beta");

    // Ctrl+R again also steps older (readline muscle memory).
    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.prompt_history_search.as_ref().unwrap().selected, 2);
    assert_eq!(app.input, "prompt alpha");

    app.handle_key(KeyCode::Down, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.prompt_history_search.as_ref().unwrap().selected, 1);

    // Enter keeps the selected (middle) match in the input line.
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "prompt beta");
}

#[test]
fn test_prompt_history_file_roundtrip_dedupes_and_caps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prompt-history.jsonl");

    crate::tui::app::prompt_history::append_to_path(&path, "one");
    crate::tui::app::prompt_history::append_to_path(&path, "two");
    crate::tui::app::prompt_history::append_to_path(&path, "one"); // repeat

    let loaded = crate::tui::app::prompt_history::load_from_path(&path);
    // Dedupe keeps the most recent occurrence.
    assert_eq!(loaded, vec!["two".to_string(), "one".to_string()]);

    // Multiline prompts survive the JSONL roundtrip.
    crate::tui::app::prompt_history::append_to_path(&path, "multi\nline\nprompt");
    let loaded = crate::tui::app::prompt_history::load_from_path(&path);
    assert_eq!(loaded.last().unwrap(), "multi\nline\nprompt");
}

#[test]
fn test_submit_input_records_prompt_history() {
    let mut app = create_test_app();
    app.input = "hello world".to_string();
    app.cursor_pos = app.input.len();

    app.submit_input();

    assert_eq!(
        app.persisted_prompt_history.as_deref().unwrap_or_default(),
        &["hello world".to_string()]
    );
}

#[test]
fn test_history_search_overlay_renders_matches_in_frame() {
    // Create the app before taking the render lock: create_test_app acquires
    // the same non-reentrant lock internally to clear render state.
    let mut app = create_test_app();
    let _lock = crate::tui::ui::render_state_test_lock();
    app.persisted_prompt_history = Some(vec![
        "refactor the parser".to_string(),
        "add prompt history".to_string(),
    ]);

    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.prompt_history_search.is_some());

    let backend = ratatui::backend::TestBackend::new(80, 16);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    terminal
        .draw(|f| crate::tui::ui::draw(f, &app))
        .expect("draw failed");
    let rendered = buffer_to_text(&terminal);

    assert!(
        rendered.contains("history search"),
        "overlay header missing from frame:\n{rendered}"
    );
    // No results are shown until the user types a query.
    assert!(
        rendered.contains("type to search history"),
        "empty-query hint missing from frame:\n{rendered}"
    );
    assert!(
        !rendered.contains("add prompt history"),
        "matches should be hidden before a query is typed:\n{rendered}"
    );

    // Filter down to one match and re-render.
    for c in "parser".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    terminal
        .draw(|f| crate::tui::ui::draw(f, &app))
        .expect("draw failed");
    let rendered = buffer_to_text(&terminal);
    assert!(
        rendered.contains("refactor the parser"),
        "filtered match missing from frame:\n{rendered}"
    );
    assert!(
        !rendered.contains("add prompt history"),
        "non-matching prompt should be filtered out:\n{rendered}"
    );
}

include!("prompt_history_lifecycle.rs");

#[test]
fn prompt_history_fresh_suffix_stays_newest_after_hidden_journal_entries() {
    for transcript in [
        vec!["known anchor", "current prompt"],
        vec!["current prompt", "known anchor", "current prompt"],
    ] {
        let mut app = create_test_app();
        app.persisted_prompt_history = Some(vec!["known anchor".into(), "hidden newer".into()]);
        app.display_messages = transcript.into_iter().map(DisplayMessage::user).collect();
        app.bump_display_messages_version();
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        assert_eq!(app.input, "current prompt");
        app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
        assert_eq!(app.input, "hidden newer");
    }
}

fn exercise_peer_prompt_history_switch(clear: bool) {
    use crate::protocol::{Request, ServerEvent};
    use crate::tui::app::prompt_history::load_from_path;
    use tokio::io::AsyncBufReadExt;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for rejected in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let target = dir.path().join("target.jsonl");
        let expected_target = if clear {
            vec!["local target submission"]
        } else {
            vec!["target restored", "local target submission"]
        };
        let mut app = create_test_app();
        app.is_remote = true;
        app.prompt_history_scope.persistence_test_path = Some(source.clone());
        rt.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let mut reader = tokio::io::BufReader::new(remote.take_dummy_peer().unwrap());
            let history = |session, texts: &[&str]| {
                delta_history_event(
                    session,
                    texts
                        .iter()
                        .map(|text| crate::protocol::HistoryMessage {
                            role: "user".into(),
                            content: (*text).into(),
                            tool_calls: None,
                            tool_data: None,
                            response_stats: None,
                        })
                        .collect(),
                    None,
                )
            };
            app.handle_server_event(history("peer-source", &["peer-A", "peer-B"]), &mut remote);
            assert_eq!(app.merged_prompt_history(), ["peer-A", "peer-B"]);
            if clear {
                app.clear_session(&mut remote).await.unwrap();
            } else {
                app.resume_session(&mut remote, "peer-target")
                    .await
                    .unwrap();
            }
            let mut request = String::new();
            reader.read_line(&mut request).await.unwrap();
            let id = match serde_json::from_str::<Request>(&request).unwrap() {
                Request::Clear { id } if clear => id,
                Request::ResumeSession { id, session_id, .. } if !clear => {
                    assert_eq!(session_id, "peer-target");
                    id
                }
                other => panic!("unexpected switch request: {other:?}"),
            };
            app.handle_server_event(
                serde_json::from_value(serde_json::json!({
                    "type": "peer_user_message", "content": "peer-A", "session_id": "peer-source"
                }))
                .unwrap(),
                &mut remote,
            );
            app.record_prompt_history("local target submission");
            assert!(app.merged_prompt_history().is_empty());
            if rejected {
                app.handle_server_event(
                    ServerEvent::Error {
                        id,
                        message: "switch rejected".into(),
                        retry_after_secs: None,
                    },
                    &mut remote,
                );
                assert_eq!(app.remote_session_id.as_deref(), Some("peer-source"));
                assert_eq!(
                    app.merged_prompt_history(),
                    ["peer-B", "peer-A", "local target submission"]
                );
            } else {
                app.prompt_history_scope.persistence_test_path = Some(target.clone());
                app.handle_server_event(
                    ServerEvent::SessionId {
                        session_id: "peer-target".into(),
                    },
                    &mut remote,
                );
                assert_eq!(app.merged_prompt_history(), ["local target submission"]);
                app.handle_server_event(
                    history(
                        "peer-target",
                        if clear { &[] } else { &["target restored"] },
                    ),
                    &mut remote,
                );
                assert_eq!(app.merged_prompt_history(), expected_target);
                app.handle_key(KeyCode::Up, KeyModifiers::NONE).unwrap();
                assert_eq!(app.input, "local target submission");
            }
        });
        drop(app);
        let expected_source = if rejected {
            vec!["peer-B", "peer-A", "local target submission"]
        } else {
            vec!["peer-B", "peer-A"]
        };
        assert_eq!(load_from_path(&source), expected_source);
        if rejected {
            assert!(!target.exists());
        } else {
            assert_eq!(load_from_path(&target), expected_target);
            let mut reopened = create_test_app();
            reopened.session.id = "peer-target".into();
            reopened.prompt_history_scope.persistence_test_path = Some(target);
            assert_eq!(reopened.merged_prompt_history(), expected_target);
            reopened
                .handle_key(KeyCode::Up, KeyModifiers::NONE)
                .unwrap();
            assert_eq!(reopened.input, "local target submission");
        }
        let mut reopened = create_test_app();
        reopened.session.id = "peer-source".into();
        reopened.prompt_history_scope.persistence_test_path = Some(source);
        assert_eq!(reopened.merged_prompt_history(), expected_source);
        reopened
            .handle_key(KeyCode::Up, KeyModifiers::NONE)
            .unwrap();
        assert_eq!(reopened.input, *expected_source.last().unwrap());
    }
}

#[test]
fn prompt_history_peer_stays_with_source_during_resume() {
    exercise_peer_prompt_history_switch(false);
}

#[test]
fn prompt_history_peer_stays_with_source_during_clear() {
    exercise_peer_prompt_history_switch(true);
}

#[path = "swarm_navigation_review.rs"]
mod swarm_navigation_review;
