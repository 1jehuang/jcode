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
fn test_prompt_history_skips_slash_shell_and_empty_inputs() {
    let mut app = create_test_app();

    app.record_prompt_history("/help");
    app.record_prompt_history("!ls -la");
    app.record_prompt_history("   ");
    app.record_prompt_history("");

    assert_eq!(
        app.persisted_prompt_history.as_deref().unwrap_or_default(),
        &[] as &[String]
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

#[test]
fn history_search_attachment_accept_does_not_send_original_draft_payloads() {
    let mut app = create_test_app();
    let saved = "saved prompt with literal [image 1] and [pasted 6 lines]";
    app.persisted_prompt_history = Some(vec![saved.into()]);
    app.input = "draft 🦀 [image 1] ".into();
    app.cursor_pos = app.input.len();
    super::input_images::attach_image(&mut app, "image/png".into(), "aGVsbG8=".into());
    super::input::handle_text_paste(&mut app, "one\ntwo\nthree\nfour\nfive\nsix".into());
    assert_eq!(app.pending_images.len(), 1);
    assert_eq!(app.pasted_contents.len(), 1);
    app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
        .unwrap();
    for key in "saved".chars() {
        app.handle_key(KeyCode::Char(key), KeyModifiers::empty())
            .unwrap();
    }
    app.handle_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();
    let prepared = super::input::take_prepared_input(&mut app);
    assert!(
        prepared.images.is_empty(),
        "recalled prompt must not inherit draft images"
    );
    assert!(
        prepared.pasted_contents.is_empty(),
        "recalled prompt must not inherit draft paste bindings"
    );
    assert_eq!(prepared.raw_input, saved);
    assert_eq!(prepared.routing_input(), saved);
}

#[test]
fn history_search_attachment_cancel_and_unmatched_enter_restore_complete_draft() {
    for (key, modifiers, query) in [
        (KeyCode::Esc, KeyModifiers::empty(), "saved"),
        (KeyCode::Char('g'), KeyModifiers::CONTROL, "saved"),
        (KeyCode::Char('c'), KeyModifiers::CONTROL, "saved"),
        (KeyCode::Char('d'), KeyModifiers::CONTROL, "saved"),
        (KeyCode::Enter, KeyModifiers::empty(), "zzzz-no-match"),
        (KeyCode::Enter, KeyModifiers::empty(), ""),
    ] {
        let mut app = create_test_app();
        app.persisted_prompt_history = Some(vec!["saved prompt".into()]);
        app.input = "draft 🦀 [image 1] ".into();
        app.cursor_pos = app.input.len();
        super::input_images::attach_image(&mut app, "image/png".into(), "aGVsbG8=".into());
        super::input::handle_text_paste(&mut app, "one\ntwo\nthree\nfour\nfive\nsix".into());
        app.cursor_pos = "draft 🦀".len();
        let original = app.input_draft_snapshot();
        app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
            .unwrap();
        for c in query.chars() {
            app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
                .unwrap();
        }
        app.handle_key(key, modifiers).unwrap();
        assert!(app.prompt_history_search.is_none());
        assert_eq!(
            app.input_draft_snapshot(),
            original,
            "cancel key {key:?}, query {query}"
        );
    }
}

#[test]
fn history_search_reload_preserves_original_attachment_draft() {
    with_temp_jcode_home(|| {
        for query in ["", "saved", "zzzz-no-match"] {
            let mut app = create_test_app();
            app.persisted_prompt_history = Some(vec!["saved prompt with literal [image 1]".into()]);
            app.input = "draft 🦀 [image 1] ".into();
            app.cursor_pos = app.input.len();
            super::input_images::attach_image(&mut app, "image/png".into(), "aGVsbG8=".into());
            super::input::handle_text_paste(&mut app, "one\ntwo\nthree\nfour\nfive\nsix".into());
            app.cursor_pos = "draft 🦀".len();
            let original = app.input_draft_snapshot();
            app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
                .unwrap();
            for ch in query.chars() {
                app.handle_key(KeyCode::Char(ch), KeyModifiers::NONE)
                    .unwrap();
            }
            assert!(app.pending_images.is_empty());
            assert!(app.pasted_contents.is_empty());
            app.save_input_for_reload("history-search-original-draft");
            assert!(app.prompt_history_search.is_some());
            app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
            assert_eq!(
                app.input_draft_snapshot(),
                original,
                "saving must preserve the search draft"
            );
            let restored = App::restore_input_for_reload("history-search-original-draft").unwrap();
            let mut next = create_test_app();
            next.apply_restored_reload_input(restored);
            assert_eq!(
                next.input_draft_snapshot(),
                original,
                "reload lost the original Ctrl+R draft or attachment bindings for query {query:?}"
            );
            let mut expected = create_test_app();
            expected.restore_input_draft(original.clone());
            let prepared = super::input::take_prepared_input(&mut next);
            let expected = super::input::take_prepared_input(&mut expected);
            assert_eq!(prepared.raw_input, expected.raw_input);
            assert_eq!(prepared.images, expected.images);
            assert_eq!(prepared.pasted_contents, expected.pasted_contents);
            assert_eq!(prepared.routing_input(), expected.routing_input());
        }
    });
}

#[test]
fn history_search_incoming_image_keeps_original_draft_and_payloads() {
    for query in ["", "saved", "zzzz-no-match"] {
        let mut app = create_test_app();
        app.persisted_prompt_history = Some(vec!["saved prompt with literal [image 1]".into()]);
        app.input = "draft 🦀 [image 1] ".into();
        app.cursor_pos = app.input.len();
        super::input_images::attach_image(&mut app, "image/png".into(), "aGVsbG8=".into());
        super::input::handle_text_paste(&mut app, "one\ntwo\nthree\nfour\nfive\nsix".into());
        app.cursor_pos = "draft 🦀".len();
        let original = app.input_draft_snapshot();
        let mut expected = create_test_app();
        expected.restore_input_draft(original.clone());
        super::input_images::attach_image(&mut expected, "image/png".into(), "bmV3LWltYWdl".into());
        app.handle_key(KeyCode::Char('r'), KeyModifiers::CONTROL)
            .unwrap();
        for ch in query.chars() {
            app.handle_key(KeyCode::Char(ch), KeyModifiers::NONE)
                .unwrap();
        }
        let preview = app.input_draft_snapshot();
        assert!(
            !app.handle_clipboard_paste_completed(crate::bus::ClipboardPasteCompleted {
                session_id: "another-session".into(),
                kind: crate::bus::ClipboardPasteKind::Smart,
                content: crate::bus::ClipboardPasteContent::Image {
                    media_type: "image/png".into(),
                    base64_data: "stale-image".into(),
                },
            })
        );
        assert!(app.prompt_history_search.is_some());
        assert_eq!(
            app.input_draft_snapshot(),
            preview,
            "stale delivery mutated search"
        );
        assert!(
            app.handle_clipboard_paste_completed(crate::bus::ClipboardPasteCompleted {
                session_id: app.session.id.clone(),
                kind: crate::bus::ClipboardPasteKind::Smart,
                content: crate::bus::ClipboardPasteContent::Image {
                    media_type: "image/png".into(),
                    base64_data: "bmV3LWltYWdl".into(),
                },
            })
        );
        if app.prompt_history_search.is_some() {
            app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        }
        assert_eq!(
            app.input_draft_snapshot(),
            expected.input_draft_snapshot(),
            "incoming image was lost or attached to the history preview for query {query:?}"
        );
        app.undo_input_change();
        assert_eq!(
            app.input_draft_snapshot(),
            original,
            "undo must retain the original draft"
        );
    }
}
