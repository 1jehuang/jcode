// Editable text selection in the prompt composer: double-click selects a word,
// triple-click a line, Shift+arrows extend, and the selection can be cut,
// copied, deleted, or typed over (like Claude Code's input box).

fn composer_cell_for(app: &App, width: u16, height: u16, column: usize) -> (u16, u16) {
    let _ = app;
    input_pane_screen_points(width, height)
        .into_iter()
        .find(|(_, _, p)| p.abs_line == 0 && p.column == column)
        .map(|(c, r, _)| (c, r))
        .expect("screen cell for composer column")
}

fn left_click(app: &mut App, cell: (u16, u16)) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse_event(MouseEvent {
            kind,
            column: cell.0,
            row: cell.1,
            modifiers: KeyModifiers::empty(),
        });
    }
}

fn rendered_composer_app(input: &str) -> (App, ratatui::Terminal<ratatui::backend::TestBackend>) {
    let mut app = create_test_app();
    app.input = input.to_string();
    app.cursor_pos = app.input.len();
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);
    (app, terminal)
}

#[test]
fn test_input_double_click_selects_word_and_ctrl_x_cuts_it() {
    let _render_lock = scroll_render_test_lock();
    let clipboard = CapturedClipboard::new();
    let (mut app, _terminal) = rendered_composer_app("hello big world");

    // Double-click on the 'i' of "big".
    let cell = composer_cell_for(&app, 80, 24, 7);
    left_click(&mut app, cell);
    left_click(&mut app, cell);

    assert_eq!(app.input_selection(), Some((6, 9)));
    assert_eq!(app.input_selection_text().as_deref(), Some("big"));

    app.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input, "hello  world");
    assert_eq!(app.cursor_pos, 6);
    assert_eq!(app.input_selection(), None);
    assert_eq!(clipboard.text().as_deref(), Some("big"));
}

#[test]
fn test_input_triple_click_selects_logical_line() {
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal) = rendered_composer_app("first line\nsecond line");

    let cell = composer_cell_for(&app, 80, 24, 2);
    left_click(&mut app, cell);
    left_click(&mut app, cell);
    left_click(&mut app, cell);

    assert_eq!(app.input_selection_text().as_deref(), Some("first line"));
}

#[test]
fn test_input_single_click_after_double_click_clears_selection() {
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal) = rendered_composer_app("hello big world");

    let cell = composer_cell_for(&app, 80, 24, 7);
    left_click(&mut app, cell);
    left_click(&mut app, cell);
    assert!(app.input_selection().is_some());

    // A click far enough away (a different cell) is a fresh single click.
    let other = composer_cell_for(&app, 80, 24, 1);
    left_click(&mut app, other);
    assert_eq!(app.input_selection(), None);
    assert_eq!(app.cursor_pos, 1);
}

#[test]
fn test_input_typing_replaces_selection_and_undo_restores() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);

    app.handle_key(KeyCode::Char('X'), KeyModifiers::SHIFT)
        .unwrap();
    assert_eq!(app.input, "hello X world");
    assert_eq!(app.cursor_pos, 7);
    assert_eq!(app.input_selection(), None);

    // One undo step restores the replaced text.
    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input, "hello big world");
}

#[test]
fn test_input_backspace_and_delete_remove_selection() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(9, 6);
    app.handle_key(KeyCode::Backspace, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "hello  world");
    assert_eq!(app.cursor_pos, 6);

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input, "hello big world");

    app.set_input_selection(0, 6);
    app.handle_key(KeyCode::Delete, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "big world");
}

#[test]
fn test_input_paste_replaces_selection() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);
    super::input::handle_text_paste(&mut app, "small".to_string());
    assert_eq!(app.input, "hello small world");
    assert_eq!(app.input_selection(), None);
}

#[test]
fn test_input_ctrl_c_with_selection_copies_without_clearing_or_quitting() {
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);

    app.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input, "hello big world");
    assert!(app.quit_pending.is_none());
    assert_eq!(clipboard.text().as_deref(), Some("big"));
    // The selection stays so it can still be cut or typed over.
    assert_eq!(app.input_selection(), Some((6, 9)));
}

#[test]
fn test_masked_api_key_selection_is_never_copied_or_cut() {
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    app.start_auto_api_key_login();
    app.input = "masked-selection-probe value".to_string();
    app.cursor_pos = app.input.len();

    app.set_input_selection(0, 22);
    app.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .unwrap();
    app.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL)
        .unwrap();

    // Other tests write to the same capture, so only this selection is checked.
    assert_ne!(clipboard.text().as_deref(), Some("masked-selection-probe"));
    assert_eq!(app.input, "masked-selection-probe value");
    assert_eq!(
        app.status_notice(),
        Some("Copy is off while the API key is hidden".to_string())
    );
}

#[test]
fn test_input_ctrl_c_without_selection_still_clears_input() {
    let mut app = create_test_app();
    app.input = "draft".to_string();
    app.cursor_pos = app.input.len();

    app.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .unwrap();

    assert!(app.input.is_empty());
    assert_eq!(
        app.status_notice(),
        Some("Input cleared. Press Ctrl+C again to quit".to_string())
    );
}

#[test]
fn test_input_ctrl_x_without_selection_still_cuts_whole_line() {
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    app.input = "whole line".to_string();
    app.cursor_pos = 3;
    app.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL)
        .unwrap();
    assert!(app.input.is_empty());
    assert_eq!(clipboard.text().as_deref(), Some("whole line"));
}

#[test]
fn test_input_shift_arrows_extend_selection() {
    let mut app = create_test_app();
    app.input = "hello world".to_string();
    app.cursor_pos = app.input.len();

    app.handle_key(KeyCode::Left, KeyModifiers::SHIFT).unwrap();
    app.handle_key(KeyCode::Left, KeyModifiers::SHIFT).unwrap();
    assert_eq!(app.input_selection_text().as_deref(), Some("ld"));

    app.handle_key(KeyCode::Home, KeyModifiers::SHIFT).unwrap();
    assert_eq!(app.input_selection_text().as_deref(), Some("hello world"));

    app.handle_key(KeyCode::Right, KeyModifiers::SHIFT).unwrap();
    assert_eq!(app.input_selection_text().as_deref(), Some("ello world"));

    // Shrinking back to the anchor leaves no selection.
    app.handle_key(KeyCode::End, KeyModifiers::SHIFT).unwrap();
    assert_eq!(app.input_selection(), None);
    assert_eq!(app.cursor_pos, app.input.len());
}

#[test]
fn test_input_plain_arrows_and_esc_clear_selection_without_editing() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();

    app.set_input_selection(6, 9);
    app.handle_key(KeyCode::Left, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input_selection(), None);
    assert_eq!(app.cursor_pos, 6, "Left collapses to the selection start");

    app.set_input_selection(6, 9);
    app.handle_key(KeyCode::Right, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input_selection(), None);
    assert_eq!(app.cursor_pos, 9, "Right collapses to the selection end");

    app.set_input_selection(6, 9);
    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();
    assert_eq!(app.input_selection(), None);
    assert_eq!(app.input, "hello big world", "Esc only drops the selection");
}

#[test]
fn test_input_drag_selection_becomes_editable() {
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal) = rendered_composer_app("select this draft");

    let start = composer_cell_for(&app, 80, 24, 7);
    let end = composer_cell_for(&app, 80, 24, 11);
    // Full mouse path: press, drag, release over the composer text.
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: start.0,
        row: start.1,
        modifiers: KeyModifiers::empty(),
    });
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: end.0,
        row: end.1,
        modifiers: KeyModifiers::empty(),
    });
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: end.0,
        row: end.1,
        modifiers: KeyModifiers::empty(),
    });
    assert_eq!(app.input_selection_text().as_deref(), Some("this"));

    app.handle_key(KeyCode::Backspace, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "select  draft");
}

#[test]
fn test_input_selection_is_highlighted_when_rendered() {
    let _render_lock = scroll_render_test_lock();
    let (mut app, mut terminal) = rendered_composer_app("hello big world");
    app.set_input_selection(6, 9);
    render_and_snap(&app, &mut terminal);

    let buffer = terminal.backend().buffer().clone();
    let area = buffer.area;
    let row = (0..area.height)
        .find(|&y| {
            let line: String = (0..area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            line.contains("hello big world")
        })
        .expect("composer row");
    let line: String = (0..area.width)
        .map(|x| buffer[(x, row)].symbol().to_string())
        .collect();
    let h_col = line.find("hello big world").unwrap() as u16;
    let b_col = h_col + 6;
    let plain_bg = buffer[(h_col, row)].bg;
    for x in b_col..b_col + 3 {
        assert_ne!(
            buffer[(x, row)].bg,
            plain_bg,
            "selected cell {x} must be highlighted"
        );
    }
    assert_eq!(
        buffer[(b_col + 3, row)].bg,
        plain_bg,
        "space after the word stays plain"
    );
    assert_eq!(
        buffer[(b_col - 1, row)].bg,
        plain_bg,
        "space before the word stays plain"
    );
}

#[test]
fn test_remote_input_selection_cut_and_copy() {
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);
    rt.block_on(app.handle_remote_key(KeyCode::Char('c'), KeyModifiers::CONTROL, &mut remote))
        .unwrap();
    assert!(app.quit_pending.is_none(), "Ctrl+C over a selection copies");
    assert_eq!(clipboard.text().as_deref(), Some("big"));

    rt.block_on(app.handle_remote_key(KeyCode::Char('x'), KeyModifiers::SUPER, &mut remote))
        .unwrap();
    assert_eq!(app.input, "hello  world");

    app.set_input_selection(0, 5);
    rt.block_on(app.handle_remote_key(KeyCode::Char('y'), KeyModifiers::empty(), &mut remote))
        .unwrap();
    assert_eq!(app.input, "y  world");
}

#[test]
fn test_picker_filter_selection_paste_space_is_inserted() {
    for command in ["/model", "/models", "/login"] {
        let mut app = create_test_app();
        app.input = format!("{command} foo");
        app.set_input_selection(command.len() + 1, app.input.len());
        super::input::handle_text_paste(&mut app, " ".to_string());
        assert_eq!(app.input, format!("{command}  "));
    }
}

#[test]
fn test_picker_filter_selection_paste_space_undo_restores_filter() {
    for command in ["/model", "/models", "/login"] {
        let mut app = create_test_app();
        app.input = format!("{command} foo");
        app.set_input_selection(command.len() + 1, app.input.len());
        super::input::handle_text_paste(&mut app, " ".to_string());
        app.undo_input_change();
        assert_eq!(app.input, format!("{command} foo"));
    }
}

#[test]
fn test_disconnected_selection_delete_removes_selected_text() {
    for key in [KeyCode::Backspace, KeyCode::Delete] {
        let mut app = create_test_app();
        app.input = "hello big world".to_string();
        app.set_input_selection(6, 9);
        super::remote::handle_disconnected_key(&mut app, key, KeyModifiers::empty()).unwrap();
        assert_eq!(app.input, "hello  world");
    }
}

#[test]
fn test_disconnected_shift_arrow_extends_selection() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.cursor_pos = 6;
    super::remote::handle_disconnected_key(&mut app, KeyCode::Right, KeyModifiers::SHIFT).unwrap();
    assert_eq!(app.input_selection(), Some((6, 7)));
}

#[test]
fn test_disconnected_selection_copy_preserves_draft() {
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);
    super::remote::handle_disconnected_key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(
        (
            app.input.as_str(),
            clipboard.text(),
            app.quit_pending.is_none()
        ),
        ("hello big world", Some("big".to_string()), true)
    );
}

#[test]
fn test_disconnected_selection_cut_copies_only_selected_text() {
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);
    super::remote::handle_disconnected_key(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(
        (app.input.as_str(), clipboard.text()),
        ("hello  world", Some("big".to_string()))
    );
}

fn clipboard_paste_result(
    app: &App,
    content: crate::bus::ClipboardPasteContent,
) -> crate::bus::ClipboardPasteCompleted {
    crate::bus::ClipboardPasteCompleted {
        session_id: app
            .active_client_session_id()
            .expect("session id")
            .to_string(),
        kind: crate::bus::ClipboardPasteKind::Smart,
        content,
    }
}

#[test]
fn test_input_image_paste_replaces_selection_with_one_undo_step() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);

    let result = clipboard_paste_result(
        &app,
        crate::bus::ClipboardPasteContent::Image {
            media_type: "image/png".to_string(),
            base64_data: "AAAA".to_string(),
        },
    );
    assert!(app.handle_clipboard_paste_completed(result));

    assert_eq!(app.input, "hello [image 1] world");
    assert_eq!(app.cursor_pos, "hello [image 1]".len());
    assert_eq!(app.input_selection(), None);

    // The next typed character must not delete anything.
    app.handle_key(KeyCode::Char('!'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "hello [image 1]! world");

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input, "hello big world", "one undo step per paste");
}

#[test]
fn test_input_matching_multiline_paste_replaces_selection_not_other_placeholder() {
    let mut app = create_test_app();
    let text = "one\ntwo\nthree\nfour\nfive".to_string();
    super::input::handle_text_paste(&mut app, text.clone());
    let placeholder = app.input.clone();
    assert!(placeholder.starts_with("[pasted 5 lines"), "{placeholder}");

    app.input.push_str(" keep big");
    let big = app.input.len() - 3;
    app.set_input_selection(big, app.input.len());

    super::input::handle_text_paste(&mut app, text.clone());

    assert_eq!(
        app.input,
        format!("{placeholder} keep {placeholder}"),
        "the paste replaces the selection; the earlier placeholder is untouched"
    );
    assert_eq!(app.input_selection(), None);
    assert_eq!(app.pasted_contents.len(), 2);

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input, format!("{placeholder} keep big"));
}

#[test]
fn test_input_transcript_update_drops_stale_selection() {
    let mut app = create_test_app();
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);

    super::remote::apply_transcript_event(
        &mut app,
        " dictated".to_string(),
        crate::protocol::TranscriptMode::Append,
    );
    assert_eq!(app.input, "hello big world dictated");
    assert_eq!(app.input_selection(), None);

    app.handle_key(KeyCode::Char('!'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "hello big world dictated!");

    app.set_input_selection(0, 5);
    super::remote::apply_transcript_event(
        &mut app,
        "replacement text".to_string(),
        crate::protocol::TranscriptMode::Replace,
    );
    assert_eq!(app.input_selection(), None);
    app.handle_key(KeyCode::Char('!'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "replacement text!");
}

#[test]
fn test_input_history_recall_drops_stale_selection() {
    let mut app = create_test_app();
    app.persisted_prompt_history = Some(vec!["an older prompt".to_string()]);
    app.input = "hello big world".to_string();
    app.set_input_selection(6, 9);

    // Call the recall directly: any code path that swaps the draft (not just
    // the Ctrl+Up key, whose catch-all already drops the selection) must not
    // leave a stale anchor pointing into the new text.
    assert!(super::input::handle_prompt_history_navigation(
        &mut app,
        KeyCode::Up,
        KeyModifiers::CONTROL,
    ));
    assert_eq!(app.input, "an older prompt");
    assert_eq!(app.input_selection(), None);

    app.handle_key(KeyCode::Char('!'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input, "an older prompt!");
}

/// The rendered info widget must not capture clicks in the composer.
#[test]
fn test_input_double_click_selects_word_with_info_widget_drawn() {
    let _render_lock = scroll_render_test_lock();
    let clipboard = CapturedClipboard::new();
    let mut app = create_test_app();
    app.onboarding_flow = None;
    app.onboarding_preview_mode = false;
    // Model/context live in the footer; the widget needs a real runtime fact.
    app.upstream_provider = Some("fixture-upstream".to_string());
    app.push_display_message(DisplayMessage::user("existing conversation"));
    app.input = "hello big world".to_string();
    app.cursor_pos = app.input.len();
    let (width, height) = (120, 36);
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let screen = render_and_snap(&app, &mut terminal);
    assert!(
        screen.lines().any(|line| line.trim_end().ends_with('╮')),
        "the info box must be drawn for this test to cover it:\n{screen}"
    );

    let cell = composer_cell_for(&app, width, height, 7);
    left_click(&mut app, cell);
    left_click(&mut app, cell);
    assert_eq!(app.input_selection_text().as_deref(), Some("big"));

    app.handle_key(KeyCode::Char('x'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input, "hello  world");
    assert_eq!(clipboard.text().as_deref(), Some("big"));
}

#[test]
fn input_drag_wide_cell_copy_and_edit_ranges_match_both_directions() {
    let _render_lock = scroll_render_test_lock();
    let clipboard = CapturedClipboard::new();
    for reverse in [false, true] {
        for replace in [false, true] {
            let (mut app, _terminal) = rendered_composer_app("a界b");
            let a = composer_cell_for(&app, 80, 24, if reverse { 2 } else { 0 });
            let b = composer_cell_for(&app, 80, 24, if reverse { 0 } else { 2 });
            for (kind, cell) in [
                (MouseEventKind::Down(MouseButton::Left), a),
                (MouseEventKind::Drag(MouseButton::Left), b),
                (MouseEventKind::Up(MouseButton::Left), b),
            ] {
                app.handle_mouse_event(MouseEvent {
                    kind,
                    column: cell.0,
                    row: cell.1,
                    modifiers: KeyModifiers::empty(),
                });
            }
            assert_eq!(clipboard.text().as_deref(), Some("a界"));
            assert_eq!(app.input_selection_text().as_deref(), Some("a界"));
            app.handle_key(
                if replace {
                    KeyCode::Char('x')
                } else {
                    KeyCode::Backspace
                },
                KeyModifiers::NONE,
            )
            .unwrap();
            assert_eq!(app.input, if replace { "xb" } else { "b" });
            app.undo_input_change();
            assert_eq!(app.input, "a界b");
        }
    }
}
