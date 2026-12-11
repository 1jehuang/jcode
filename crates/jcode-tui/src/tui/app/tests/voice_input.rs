// Built-in voice input (Ctrl+Space / /voice), matching Jcode Desktop.

const HISTORY_TRANSCRIPT_PASTE: &str = "一\n🦀\nkolme\n四\nfem\nستة";

fn history_transcript_draft(query: Option<&str>) -> App {
    let mut app = create_test_app();
    app.persisted_prompt_history = Some(vec!["saved history prompt".into()]);
    super::input::insert_input_text(&mut app, "draft 🦀 ");
    attachment_routing_attach_image(&mut app);
    super::input::insert_input_text(&mut app, " ");
    super::input::handle_text_paste(&mut app, HISTORY_TRANSCRIPT_PASTE.into());
    assert_eq!(app.pasted_contents, vec![HISTORY_TRANSCRIPT_PASTE]);
    assert!(!app.input.contains(HISTORY_TRANSCRIPT_PASTE));
    app.cursor_pos = "draft 🦀 ".len();
    if let Some(query) = query {
        app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
            .unwrap();
        for ch in query.chars() {
            app.handle_key(KeyCode::Char(ch), KeyModifiers::NONE)
                .unwrap();
        }
        assert!(app.pending_images.is_empty());
        assert!(app.pasted_contents.is_empty());
    }
    app.ensure_input_image_markers();
    app
}

#[test]
fn history_search_dictation_completion_sends_complete_local_draft() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for query in ["", "saved", "zzzz-no-match"] {
        for busy in [false, true] {
            let mut app = history_transcript_draft(Some(query));
            app.is_processing = busy;
            app.queue_mode = true;
            app.dictation_in_flight = true;
            app.dictation_request_id = Some("history-dictation".into());
            app.dictation_target_session_id = Some(app.session.id.clone());
            let event = crate::bus::BusEvent::DictationCompleted {
                dictation_id: "history-dictation".into(),
                session_id: Some(app.session.id.clone()),
                text: "dictated".into(),
                mode: crate::protocol::TranscriptMode::Send,
            };
            assert!(super::local::handle_bus_event(&mut app, Ok(event)));
            let expected = format!("draft 🦀 [transcription] dictated {HISTORY_TRANSCRIPT_PASTE}");
            if busy {
                assert_eq!(app.queued_messages, vec![expected]);
                assert_eq!(
                    app.queued_images,
                    vec![("image/png".into(), "fixture-image".into())]
                );
            } else {
                let blocks = &app.session.messages.last().unwrap().content;
                let text: String = blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(text, expected);
                assert!(blocks.iter().any(|block| matches!(block,
                    ContentBlock::Image { media_type, data }
                    if media_type == "image/png" && data == "fixture-image"
                )));
                assert!(app.pending_turn);
            }
            assert!(app.prompt_history_search.is_none());
            assert!(!app.dictation_in_flight);
        }
    }
}

#[test]
fn history_search_transcript_modes_restore_original_before_remote_event() {
    use crate::protocol::TranscriptMode;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for query in ["", "saved", "zzzz-no-match"] {
        for mode in [
            TranscriptMode::Send,
            TranscriptMode::Insert,
            TranscriptMode::Append,
            TranscriptMode::Replace,
        ] {
            let mut app = history_transcript_draft(Some(query));
            app.is_remote = true;
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            remote.mark_history_loaded();
            let peer = remote.take_dummy_peer().unwrap();
            let (reader, _writer) = peer.into_split();
            let mut reader = tokio::io::BufReader::new(reader);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 20)).unwrap();
            rt.block_on(super::remote::handle_remote_event(
                &mut app,
                &mut terminal,
                &mut remote,
                &mut super::remote::RemoteRunState::default(),
                crate::tui::backend::RemoteRead::Event(crate::protocol::ServerEvent::Transcript {
                    text: "dictated".into(),
                    mode,
                }),
            ))
            .unwrap();
            if mode == TranscriptMode::Send {
                let sent = rt.block_on(attachment_routing_read_request(&mut reader));
                assert_eq!(sent["type"], "message");
                assert_eq!(
                    sent["content"],
                    format!("draft 🦀 [transcription] dictated {HISTORY_TRANSCRIPT_PASTE}")
                );
                assert_eq!(
                    sent["images"],
                    serde_json::json!([["image/png", "fixture-image"]])
                );
                assert!(!app.pending_turn);
                assert!(app.current_message_id.is_some());
            } else {
                let mut expected = history_transcript_draft(None);
                expected.handle_local_dictation_completed("dictated".into(), mode);
                assert_eq!(app.input_draft_snapshot(), expected.input_draft_snapshot());
                let prepared = super::input::take_prepared_input(&mut app);
                let expected = super::input::take_prepared_input(&mut expected);
                assert_eq!(prepared.expanded, expected.expanded);
                assert_eq!(
                    prepared.images,
                    vec![("image/png".into(), "fixture-image".into())]
                );
                assert_eq!(prepared.pasted_contents, expected.pasted_contents);
            }
            assert!(app.prompt_history_search.is_none());
        }
    }
}

#[test]
fn history_search_empty_transcript_keeps_search_and_complete_draft() {
    use crate::protocol::TranscriptMode;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for query in ["", "saved", "zzzz-no-match"] {
        for mode in [
            TranscriptMode::Insert,
            TranscriptMode::Append,
            TranscriptMode::Replace,
            TranscriptMode::Send,
        ] {
            for remote_mode in [false, true] {
                let mut app = history_transcript_draft(Some(query));
                let preview = app.input_draft_snapshot();
                let original = app
                    .prompt_history_search
                    .as_ref()
                    .unwrap()
                    .original_draft
                    .clone();
                if remote_mode {
                    let mut remote = crate::tui::backend::RemoteConnection::dummy();
                    rt.block_on(super::remote::apply_remote_transcript_event(
                        &mut app,
                        &mut remote,
                        " \n ".into(),
                        mode,
                    ))
                    .unwrap();
                } else {
                    app.handle_local_dictation_completed(" \n ".into(), mode);
                }
                assert_eq!(app.prompt_history_search.as_ref().unwrap().query, query);
                assert_eq!(app.input_draft_snapshot(), preview);
                app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
                assert_eq!(app.input_draft_snapshot(), original);
                assert!(!app.pending_turn);
                assert!(app.current_message_id.is_none());
            }
        }
    }
}

#[test]
fn history_search_separate_voice_send_preserves_search_and_original_payloads() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    for query in ["", "saved", "zzzz-no-match"] {
        for remote_mode in [false, true] {
            let mut app = history_transcript_draft(Some(query));
            let preview = app.input_draft_snapshot();
            let original = app
                .prompt_history_search
                .as_ref()
                .unwrap()
                .original_draft
                .clone();
            if remote_mode {
                let mut remote = crate::tui::backend::RemoteConnection::dummy();
                let peer = remote.take_dummy_peer().unwrap();
                let (reader, _writer) = peer.into_split();
                let mut reader = tokio::io::BufReader::new(reader);
                rt.block_on(super::remote::submit_remote_voice_transcript(
                    &mut app,
                    &mut remote,
                    "voice only",
                ))
                .unwrap();
                let sent = rt.block_on(attachment_routing_read_request(&mut reader));
                assert_eq!(
                    sent["content"],
                    "<transcription>\nvoice only\n</transcription>"
                );
                assert!(sent.get("images").is_none());
            } else {
                super::remote::submit_voice_transcript(&mut app, "voice only");
                let blocks = &app.session.messages.last().unwrap().content;
                assert!(
                    matches!(blocks.as_slice(), [ContentBlock::Text { text, .. }]
                    if text == "<transcription>\nvoice only\n</transcription>")
                );
            }
            assert_eq!(app.prompt_history_search.as_ref().unwrap().query, query);
            assert_eq!(app.input_draft_snapshot(), preview);
            app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
            assert_eq!(app.input_draft_snapshot(), original);
        }
    }
}

#[test]
fn voice_transcript_remote_honors_armed_new_session() {
    for busy in [false, true] {
        let mut app = create_test_app();
        app.is_remote = true;
        app.is_processing = busy;
        app.set_input_for_test("keep my draft");
        app.cursor_pos = 4;
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            app.handle_remote_key(KeyCode::Char(' '), KeyModifiers::SUPER, &mut remote)
                .await
                .unwrap();
            super::remote::submit_remote_voice_transcript(&mut app, &mut remote, "fix the test")
                .await
                .unwrap();
        });
        assert!(!app.route_next_prompt_to_new_session);
        assert_eq!(
            app.pending_split_prompt.as_ref().unwrap().content,
            "<transcription>\nfix the test\n</transcription>"
        );
        assert_eq!(app.input(), "keep my draft");
        assert_eq!(app.cursor_pos(), 4);
        assert!(app.interleave_message.is_none());
        assert!(app.queued_messages.is_empty());
        assert!(!app.pending_turn);
        assert!(app.current_message_id.is_none());
    }
}

#[test]
fn external_transcript_remote_honors_armed_new_session() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.is_processing = true;
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.handle_remote_key(KeyCode::Char(' '), KeyModifiers::SUPER, &mut remote)
            .await
            .unwrap();
        super::remote::apply_remote_transcript_event(
            &mut app,
            &mut remote,
            "fix the test".into(),
            crate::protocol::TranscriptMode::Send,
        )
        .await
        .unwrap();
    });
    assert!(!app.route_next_prompt_to_new_session);
    assert_eq!(
        app.pending_split_prompt.as_ref().unwrap().content,
        "[transcription] fix the test"
    );
    assert!(app.interleave_message.is_none());
    assert!(app.queued_messages.is_empty());
}

#[test]
fn voice_transcript_local_send_wraps_tags_and_keeps_typed_draft() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    app.set_input_for_test("half typed thought");
    app.cursor_pos = 4;

    super::remote::submit_voice_transcript(&mut app, "fix the flaky test");

    let last = app
        .display_messages()
        .last()
        .expect("user message displayed");
    assert_eq!(last.role, "user");
    assert_eq!(
        last.content,
        "<transcription>\nfix the flaky test\n</transcription>"
    );
    assert!(app.pending_turn, "local send uses the normal submit path");
    assert_eq!(app.input(), "half typed thought", "typed draft is kept");
    assert_eq!(app.cursor_pos(), 4, "cursor is restored");
}

#[test]
fn voice_transcript_remote_send_wraps_tags_and_keeps_typed_draft() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.set_input_for_test("draft stays");
    let rt = tokio::runtime::Runtime::new().expect("runtime");

    rt.block_on(async {
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        super::remote::submit_remote_voice_transcript(&mut app, &mut remote, "rename the rows")
            .await
    })
    .expect("remote voice send succeeds");

    let last = app
        .display_messages()
        .last()
        .expect("user message displayed");
    assert_eq!(last.role, "user");
    assert_eq!(
        last.content,
        "<transcription>\nrename the rows\n</transcription>"
    );
    assert!(app.is_processing, "remote send enters processing");
    assert!(!app.pending_turn, "remote send never uses local pending_turn");
    assert_eq!(app.input(), "draft stays");
}

#[test]
fn voice_transcript_while_busy_steers_instead_of_waiting() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    app.is_processing = true;
    app.queue_mode = false;

    super::remote::submit_voice_transcript(&mut app, "also check the logs");

    assert_eq!(
        app.interleave_message.as_deref(),
        Some("<transcription>\nalso check the logs\n</transcription>"),
        "like Enter, a busy turn is steered right away"
    );
}

#[test]
fn voice_key_is_consumed_and_never_types_or_opens_other_actions() {
    let mut app = create_test_app();
    let key = crossterm::event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL);
    // Without a Nari key in the test sandbox this reports setup help rather
    // than recording, but the key itself must still be consumed.
    assert!(app.handle_voice_key_event(&key));
    assert!(app.input().is_empty());
    let plain = crossterm::event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
    assert!(!app.handle_voice_key_event(&plain), "plain space still types");
}

#[test]
fn voice_key_auto_repeat_is_not_a_second_toggle() {
    let mut app = create_test_app();
    let press = crossterm::event::KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL);
    let before = app.display_messages().len();
    assert!(app.handle_voice_key_event(&press));
    let after_first = app.display_messages().len();
    // A second press within the debounce window is the same physical hold.
    assert!(app.handle_voice_key_event(&press));
    assert_eq!(app.display_messages().len(), after_first);
    assert!(after_first >= before);
}

#[test]
fn voice_esc_passes_through_when_not_recording() {
    let mut app = create_test_app();
    let esc = crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert!(
        !app.handle_voice_key_event(&esc),
        "Esc keeps its normal meaning when voice input is idle"
    );
}

#[test]
fn voice_input_help_and_command_are_registered() {
    assert!(super::commands_dispatch::contains_registered_slash_command("/voice"));
    let mut app = create_test_app();
    app.set_input_for_test("/voice extra");
    app.submit_input();
    let last = app.display_messages().last().expect("usage shown");
    assert!(last.content.contains("Usage: /voice"), "{}", last.content);
}

#[test]
fn korean_jamo_voice_chord_is_normalized_before_voice_interception() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    // Every terminal read site (local, remote, disconnected, turn loops) normalizes first,
    // so a Korean-layout Ctrl+ㅠ reaches the voice and shortcut handlers as Ctrl+b.
    let key = jcode_tui_core::korean_input::normalize_key_event(KeyEvent::new(
        KeyCode::Char('ㅠ'),
        KeyModifiers::CONTROL,
    ));
    assert_eq!(key.code, KeyCode::Char('b'));
    assert_eq!(key.modifiers, KeyModifiers::CONTROL);

    let plain = jcode_tui_core::korean_input::normalize_key_event(KeyEvent::new(
        KeyCode::Char('ㅠ'),
        KeyModifiers::NONE,
    ));
    assert_eq!(plain.code, KeyCode::Char('ㅠ'), "plain Korean typing is untouched");
}

#[test]
fn voice_key_matches_legacy_null_ctrl_space() {
    let mut app = create_test_app();
    let null_key = crossterm::event::KeyEvent::new(KeyCode::Null, KeyModifiers::NONE);
    assert!(
        app.handle_voice_key_event(&null_key),
        "legacy NUL encoding of Ctrl+Space should trigger built-in voice input"
    );
}

#[test]
fn server_voice_activity_requests_redraw_and_allows_unfocused_repaint() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.set_client_focused(false);
    assert!(!app.unfocused_redraw_warranted());

    let redraw = app.handle_server_event(
        crate::protocol::ServerEvent::VoiceActivity {
            activity: crate::protocol::VoiceActivity::Recording {
                elapsed_ms: 100,
                levels: vec![0.2],
                live: "testing".to_string(),
            },
        },
        &mut remote,
    );
    assert!(redraw, "VoiceActivity must schedule a TUI redraw");
    assert!(
        app.unfocused_redraw_warranted(),
        "live companion voice waveform must be allowed to repaint"
    );

    let redraw_idle = app.handle_server_event(
        crate::protocol::ServerEvent::VoiceActivity {
            activity: crate::protocol::VoiceActivity::Idle,
        },
        &mut remote,
    );
    assert!(redraw_idle, "clearing VoiceActivity must schedule a redraw");
}

#[test]
fn unfocused_session_id_does_not_clobber_last_focused_session() {
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_HOME");
    let temp = tempfile::TempDir::new().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());

    let active_dir = temp.path().join("active_pids");
    std::fs::create_dir_all(&active_dir).expect("create active_pids");
    std::fs::write(active_dir.join("session_foreground_1"), "111").expect("active fg");
    std::fs::write(active_dir.join("session_background_2"), "222").expect("active bg");
    crate::client_focus::remember_last_focused_session("session_foreground_1").expect("fg focus");

    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    app.is_remote = true;
    app.set_client_focused(false);
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.handle_server_event(
        crate::protocol::ServerEvent::SessionId {
            session_id: "session_background_2".to_string(),
        },
        &mut remote,
    );

    assert_eq!(
        crate::client_focus::last_focused_session().expect("read last focused"),
        Some("session_foreground_1".to_string()),
        "unfocused client receiving SessionId must not overwrite last_focused_session"
    );
    assert_eq!(
        crate::client_focus::registered_client_session(std::process::id()),
        Some("session_background_2".to_string()),
        "unfocused client should still register its own PID session marker"
    );

    if let Some(prev) = prev {
        crate::env::set_var("JCODE_HOME", prev);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
}
