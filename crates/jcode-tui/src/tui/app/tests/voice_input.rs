// Built-in voice input (Ctrl+Space / /voice), matching Jcode Desktop.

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

#[test]
fn esc_discards_a_local_dictation_the_voice_key_started() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    let mut app = create_test_app();
    app.dictation_in_flight = true;
    app.dictation_request_id = Some("dictation_esc".into());
    app.voice_dictation_started = Some(std::time::Instant::now());

    let esc = KeyEvent {
        code: KeyCode::Esc,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    };
    assert!(app.handle_voice_key_event(&esc), "Esc is consumed");
    assert!(!app.dictation_in_flight);
    assert!(app.voice_dictation_started.is_none());
    assert!(
        !app.owns_dictation_event("dictation_esc", None),
        "a canceled dictation must not deliver its transcript"
    );
}

#[test]
fn releasing_the_voice_key_stops_local_dictation_but_keeps_the_transcript() {
    let mut app = create_test_app();
    app.dictation_in_flight = true;
    app.dictation_request_id = Some("dictation_release".into());
    app.voice_dictation_started = Some(std::time::Instant::now());

    app.stop_voice_dictation();

    assert!(app.dictation_in_flight, "release sends, so the result stays owned");
    assert!(
        app.voice_dictation_started.is_none(),
        "a second release must not stop anything"
    );
    assert!(app.owns_dictation_event("dictation_release", None));
}

/// The sandbox config leaves the voice key unbound, and the release path returns
/// early without a binding — so these cases have to bind Ctrl+Space themselves.
fn bind_voice_key(app: &mut crate::tui::app::App) {
    app.voice_input_key = crate::tui::keybind::OptionalBinding {
        binding: Some(crate::tui::keybind::KeyBinding {
            code: crossterm::event::KeyCode::Char(' '),
            modifiers: crossterm::event::KeyModifiers::CONTROL,
        }),
        label: Some("Ctrl+Space".to_string()),
    };
}

#[test]
fn a_space_typed_during_local_dictation_does_not_send_it() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    let mut app = create_test_app();
    bind_voice_key(&mut app);
    app.dictation_in_flight = true;
    app.dictation_request_id = Some("dictation_space".into());
    // Started by /voice or by a tap, so no voice-key hold is in progress even
    // though the recording has been running for a while.
    app.voice_dictation_started =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(5));

    let space = KeyEvent {
        code: KeyCode::Char(' '),
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Release,
        state: KeyEventState::NONE,
    };
    app.observe_voice_key_release(&space);

    assert!(
        app.dictation_in_flight,
        "typing a space must not send the recording"
    );
    assert!(app.voice_dictation_started.is_some());
}

#[test]
fn a_held_voice_key_release_still_stops_the_dictation_it_started() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    let mut app = create_test_app();
    bind_voice_key(&mut app);
    app.dictation_in_flight = true;
    app.dictation_request_id = Some("dictation_held".into());
    let now = std::time::Instant::now();
    app.voice_dictation_started = Some(now - std::time::Duration::from_secs(2));
    app.voice_dictation_hold = Some(now - std::time::Duration::from_millis(500));

    let release = KeyEvent {
        code: KeyCode::Char(' '),
        modifiers: KeyModifiers::CONTROL,
        kind: KeyEventKind::Release,
        state: KeyEventState::NONE,
    };
    app.observe_voice_key_release(&release);

    assert!(
        app.voice_dictation_started.is_none(),
        "the hold ended, so the transcript is sent"
    );
    assert!(app.dictation_in_flight, "a release sends, so the result stays owned");
}

#[test]
fn a_quick_voice_key_tap_keeps_recording() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    let mut app = create_test_app();
    bind_voice_key(&mut app);
    app.dictation_in_flight = true;
    app.dictation_request_id = Some("dictation_tap".into());
    let now = std::time::Instant::now();
    app.voice_dictation_started = Some(now - std::time::Duration::from_millis(100));
    app.voice_dictation_hold = Some(now - std::time::Duration::from_millis(100));

    let release = KeyEvent {
        code: KeyCode::Char(' '),
        modifiers: KeyModifiers::CONTROL,
        kind: KeyEventKind::Release,
        state: KeyEventState::NONE,
    };
    app.observe_voice_key_release(&release);

    assert!(
        app.voice_dictation_started.is_some(),
        "a tap under the hold threshold keeps the recording, as toggle mode"
    );
}
